// cmds_basic/mod.rs — Perintah dasar akun (capture, hapus, switch, diag) & submodul
mod bundle;
mod list;

pub use bundle::*;
pub use list::*;
#[allow(unused_imports)]
use list::{access_token_exp_ms, meta_buckets, refresh_balances, segarkan_cache};

use crate::cfg;
use crate::crypt;
use crate::flows;
use crate::logging::{self, outln};
use crate::net::{self, ReqSpec};
use crate::store::{self, AppError, AResult};
use crate::taillog;
use crate::zproc;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

pub async fn cmd_capture(args: &[String]) -> AResult<()> {
    let arg_name = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
    let raw = std::fs::read_to_string(cfg::credentials_path()).map_err(|e| {
        AppError::new(format!(
            "Tidak bisa membaca {} — pastikan sudah login di ZCode. ({})",
            cfg::credentials_path(),
            e
        ))
    })?;
    let cred_obj = store::parse_credentials(&raw)?;
    let identity = store::account_identity(&cred_obj);
    let Some(identity) = identity else {
        return Err(AppError::new("Tidak menemukan user_info di credentials — apakah benar sudah login?"));
    };

    // akun yang sama sudah tersimpan?
    let names = store::list_account_names();
    let mut dup: Option<String> = None;
    for n in &names {
        let hit = (|| -> Option<bool> {
            let acc = store::load_account(n).ok()?;
            let id = store::account_identity(&acc.cred_obj)?;
            Some(id.fingerprint == identity.fingerprint)
        })();
        if hit == Some(true) {
            dup = Some(n.clone());
            break;
        }
    }
    if let Some(d) = &dup {
        if arg_name.is_empty() || &arg_name == d {
            outln(&format!(
                "[i] Akun ini ({}) sudah tersimpan sebagai \"{}\". Tidak ada yang perlu dilakukan.",
                store::display_name(Some(&identity), "?"),
                d
            ));
            return Ok(());
        }
    }

    // nama: dari argumen, atau otomatis dari email
    let mut name = arg_name.clone();
    if name.is_empty() {
        let email = identity.info.get("email").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let local = if email.contains('@') { email.split('@').next().unwrap_or("").to_string() } else { String::new() };
        name = if !local.is_empty() { local } else { format!("akun-{}", names.len() + 1) };
    }

    let meta = store::save_account(&name, &raw, None)?;
    outln(&format!("[OK] Akun tersimpan sebagai \"{}\"", name));
    outln(&format!(
        "     Pengguna    : {}",
        meta.get("displayName").and_then(|v| v.as_str()).unwrap_or("")
    ));
    outln(&format!(
        "     Fingerprint : {}",
        meta.get("fingerprint").and_then(|v| v.as_str()).unwrap_or("")
    ));
    Ok(())
}

pub async fn cmd_hapus(args: &[String]) -> AResult<()> {
    let yes = args.iter().any(|a| a == "--yes");
    let quiet = args.iter().any(|a| a == "--quiet");
    let raw = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
    let names = store::list_account_names();
    let active_name = store::detect_active_account().map(|(n, _)| n);
    if names.is_empty() {
        outln("Belum ada akun tersimpan.");
        return Ok(());
    }
    if raw.is_empty() {
        store::print_account_list(&names);
        outln("\nPemakaian: zr hapus <nomor|nama|email>");
        return Ok(());
    }

    let mut target: Option<String> = None;
    if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(num) = raw.parse::<usize>() {
            if num >= 1 && num <= names.len() {
                target = Some(names[num - 1].clone());
            }
        }
    }
    if target.is_none() {
        target = store::resolve_account_name(&raw, &names);
    }
    let Some(target) = target else {
        outln(&format!("[x] Akun \"{}\" tidak ditemukan.", raw));
        store::print_account_list(&names);
        logging::set_exit_code(1);
        return Ok(());
    };

    let acc = store::load_account(&target)?;
    let email = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), "-");
    if !yes {
        outln("Gunakan: zr hapus <nomor|nama|email> --yes untuk benar-benar menghapus.");
        return Ok(());
    }
    if active_name.as_deref() == Some(target.as_str()) {
        outln(&format!(
            "[x] Akun \"{}\" SEDANG dipakai ZCode. Pindah ke akun lain dulu lewat menu [1] sebelum menghapus.",
            target
        ));
        logging::set_exit_code(1);
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(store::account_dir(&target));
    store::invalidate_account_cache(&target);
    if !quiet {
        outln(&format!(
            "[OK] Akun \"{}\" ({}) dihapus. Sisa akun: {}",
            target,
            email,
            store::list_account_names().len()
        ));
    }
    Ok(())
}


pub async fn cmd_switch(args: &[String]) -> AResult<()> {
    let no_restart = args.iter().any(|a| a == "--no-restart");
    let raw_name = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
    let names = store::list_account_names();
    if names.is_empty() {
        outln("    Belum ada akun tersimpan. Tambah dulu lewat menu [2]");
        return Ok(());
    }

    if raw_name.is_empty() {
        // tampilan live, sama persis dengan `zr list` (API per-bucket)
        cmd_list().await?;
        return Ok(());
    }

    let target: Option<String>;
    if !raw_name.is_empty() && raw_name.chars().all(|c| c.is_ascii_digit()) {
        let num: usize = raw_name.parse().unwrap_or(0);
        if num >= 1 && num <= names.len() {
            target = Some(names[num - 1].clone());
        } else {
            outln(&format!("[x] Nomor {} tidak ada di daftar.", num));
            store::print_account_list(&names);
            logging::set_exit_code(1);
            return Ok(());
        }
    } else {
        target = store::resolve_account_name(&raw_name, &names);
        if target.is_none() {
            outln(&format!(
                "[x] Akun \"{}\" tidak ditemukan (boleh nama snapshot, email, atau nomor).",
                raw_name
            ));
            store::print_account_list(&names);
            logging::set_exit_code(1);
            return Ok(());
        }
    }
    let target = target.unwrap();

    // OPSI 1 (tutup-buka ZCode): terbitkan ULANG token akun target lewat sesi
    // chat tersimpan di meta (flow OAuth via API — tanpa browser, tanpa
    // captcha) supaya yang dipasang ke ZCode adalah token BARU dari server,
    // bukan token lama sejak akun ditangkap. Snapshot akun ikut diperbarui.
    // Akun tanpa sesi chat (mis. hasil import dari PC lain) dilewati dengan
    // pesan — pergantian tetap jalan dengan token yang tersimpan.
    if !no_restart {
        let bisa_refresh = store::load_account(&target)
            .ok()
            .and_then(|a| store::load_chat_session_token(&a.meta))
            .is_some();
        if bisa_refresh {
            outln(&format!("    Memuat ulang token akun \"{}\" ...", target));
            let (refresh_res, _) = tokio::join!(
                flows::refresh_account_session_ext(&target, true),
                zproc::prepare_restart_switch(&target)
            );
            match refresh_res {
                Ok(flows::RefreshOutcome::Refreshed) => {
                    outln("    [OK] Token baru diterbitkan server -- snapshot akun diperbarui.");
                }
                Ok(flows::RefreshOutcome::Healthy) => {} // mode paksa tidak melewati jalur ini
                Err(e) => {
                    outln(&format!("    [!] Penerbitan token baru gagal: {}", e));
                    outln("        Pergantian dilanjutkan dengan token yang tersimpan.");
                }
            }
        } else {
            outln("    [i] Akun ini tidak punya sesi chat tersimpan -- token tidak bisa");
            outln("        diterbitkan ulang otomatis; memakai token yang tersimpan.");
        }
    }

    if let Ok(acc) = store::load_account(&target) {
        if let Some(dl) = store::session_days_left(&acc.meta) {
            if dl <= 0 {
                outln(&format!(
                    "[!] Session akun ini sudah lebih dari {} hari -- kemungkinan kedaluwarsa. Bila ZCode meminta login ulang: hapus akun ini lewat menu [3], lalu tambahkan ulang lewat menu [2].",
                    store::SESSION_MAX_DAYS
                ));
            }
        }
        // Akun buatan menu [4]/auto-tmail hanya menyimpan oauth:zai:access_token
        // berumur ~30 menit tanpa refresh token. Setelah lewat, ZCode menolak
        // sesi dan menampilkan tombol Connect meski credentials sudah ditulis.
        if let Some(exp) = access_token_exp_ms(&acc.cred_obj) {
            let left_ms = exp - logging::now_ms();
            if left_ms <= 0 {
                outln(
                    "[!] Token akses akun ini SUDAH KEDALUWARSA -- ZCode kemungkinan besar minta login ulang (Connect) setelah pergantian. Capture ulang akunnya lewat login di ZCode + menu Tambah Akun.",
                );
            } else if left_ms <= 300_000 {
                outln(&format!(
                    "[!] Token akses akun ini tinggal {} detik -- ZCode bisa minta login ulang (Connect) segera setelah pergantian.",
                    left_ms / 1000
                ));
            }
        }
        // Cek token ke server (API yang sama dengan aplikasi): token yang sudah
        // dibatalkan server membuat ZCode minta login ulang (Connect) meski file
        // credentials tertulis sempurna — beri tahu SEBELUM menimpa file live.
        // Status dibedakan agar tidak salah tuduh: 401/403 = token memang
        // ditolak server; selain itu = gangguan jaringan/server, token belum
        // tentu bermasalah.
        let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
        if !jwt.is_empty() {
            let status_opt = if let Some((st, _)) = net::recent_jwt_balance_raw(&jwt, 600_000) {
                Some(st)
            } else if no_restart && meta_buckets(&acc.meta).is_some() {
                // Jalur cepat tanpa-restart: kuota sudah tercatat di meta, jangan
                // tahan pergantian akun dengan panggilan HTTP sinkron.
                None
            } else {
                Some(net::fetch_account_balance_ex_cached(&jwt, 300_000).await.0)
            };
            if let Some(status) = status_opt {
                match status {
                    200 => {}
                    401 | 403 => {
                        outln(
                            "[!] Server MENOLAK token akun ini (HTTP 401) -- token sudah dibatalkan/kedaluwarsa sehingga ZCode akan minta login ulang (Connect) setelah pergantian. Bila terjadi: login ulang akun ini lewat menu [2].",
                        );
                    }
                    0 => {
                        // jaringan/timeout: token belum tentu bermasalah — senyap,
                        // pergantian tetap dilanjutkan (permintaan pengguna)
                    }
                    lain => {
                        outln(&format!(
                            "[!] Cek token ke server gagal (HTTP {}) -- bukan berarti token salah. Pergantian tetap dilanjutkan. Bila ZCode minta login ulang (Connect): login ulang akun ini lewat menu [2].",
                            lain
                        ));
                    }
                }
            }
        }
    }

    let mode = if no_restart { zproc::SwitchMode::Hot } else { zproc::SwitchMode::Restart };
    let aktif = zproc::perform_switch(&target, mode, true).await?;
    // buang cache kuota dari akun lama — persis perilaku daemon setelah switch
    // (zproc): tanpa ini daftar yang digambar ulang sesaat setelah switch
    // menampilkan persentase akun SEBELUMNYA sebagai milik akun baru.
    taillog::set_last_balance(None);
    if !no_restart && !aktif {
        outln("[i] ZCode tidak berhasil disentuh -- credentials akun baru sudah aktif di file.");
    }
    Ok(())
}


// ---------------------------------------------------------------------------
// diag — port diag-token.js (kedua token per akun + tes endpoint model)
// ---------------------------------------------------------------------------

pub async fn cmd_diag(args: &[String]) {
    let dir = cfg::accounts_dir();
    let names: Vec<String> = if args.is_empty() {
        store::list_account_names()
    } else {
        args.to_vec()
    };
    let ver = "3.15.2";
    let base = [
        ("User-Agent".to_string(), format!("ZCode/{}", ver)),
        ("HTTP-Referer".to_string(), "https://zcode.z.ai".to_string()),
        ("X-Title".to_string(), "Z Code@electron".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    for n in names {
        let Ok(raw) = std::fs::read_to_string(dir.join(&n).join("credentials.json")) else { continue };
        let Ok(cred) = store::parse_credentials(&raw) else { continue };
        let zjwt = net::decrypt_field(&cred, "zcodejwttoken");
        let biz = net::decrypt_field(&cred, "oauth:zai:access_token");
        outln(&format!("==== {}", n));
        outln(&format!("  zcode JWT  : {}", json_str(&jwt_info(&zjwt))));
        if biz.starts_with("eyJ") {
            outln(&format!("  biz token  : {}", json_str(&jwt_info(&biz))));
        } else {
            let head: String = biz.chars().take(12).collect();
            outln(&format!("  biz token  : (bukan JWT, {}...)", head));
        }
        outln(&format!(
            "  refresh    : {}",
            if cred.contains_key("oauth:zai:refresh_token") { "ADA" } else { "TIDAK ADA" }
        ));
        for url in ["https://api.z.ai/api/anthropic/v1/models", "https://api.z.ai/api/paas/v4/models"] {
            let mut spec = ReqSpec::get(url)
                .header("Authorization", format!("Bearer {}", biz))
                .timeout(20000);
            for (k, v) in &base {
                spec = spec.header(k.clone(), v.clone());
            }
            let short = url.replace("https://api.z.ai", "");
            match net::smart_fetch(spec).await {
                Ok(r) => {
                    let flat: String = r.text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
                    outln(&format!(
                        "  GET {} -> {} {}",
                        short,
                        r.status,
                        &flat.chars().take(160).collect::<String>()
                    ));
                }
                Err(e) => outln(&format!("  GET {} -> ERR {}", url, e.msg)),
            }
        }
    }
}

fn json_str(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn jwt_info(t: &str) -> Value {
    match crypt::jwt_payload(t) {
        Some(p) => {
            let exp = p.get("exp").and_then(|v| v.as_i64());
            let email = p
                .get("email")
                .and_then(|v| v.as_str())
                .or_else(|| p.get("user").and_then(|u| u.get("email")).and_then(|v| v.as_str()))
                .unwrap_or("-");
            let (exp_s, left_s) = match exp {
                Some(e) => (
                    chrono::DateTime::from_timestamp_millis(e * 1000)
                        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                        .unwrap_or_else(|| String::from("(tanpa exp)")),
                    format!("{} menit", ((e * 1000 - logging::now_ms()) as f64 / 60000.0).round() as i64),
                ),
                None => (String::from("(tanpa exp)"), String::from("-")),
            };
            let iat = p
                .get("iat")
                .and_then(|v| v.as_i64())
                .map(|e| {
                    chrono::DateTime::from_timestamp_millis(e * 1000)
                        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                        .unwrap_or_else(|| String::from("-"))
                })
                .unwrap_or_else(|| String::from("-"));
            json!({ "exp": exp_s, "left": left_s, "iat": iat, "email": email })
        }
        None => json!({ "exp": "BUKAN-JWT", "left": "-", "iat": "-", "email": "-" }),
    }
}

#[cfg(test)]
mod segarkan_tests {
    use super::*;

    /// Dua segarkan beruntun dalam satu proses: yang kedua harus instan dari
    /// cache (<300ms) dengan hasil identik — bukti jalur pakai-ulang bekerja.
    /// Butuh jaringan + akun tersimpan: jalankan manual dengan
    /// `cargo test --release segarkan -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "butuh jaringan + akun tersimpan di PC ini"]
    async fn segarkan_kedua_dalam_30dtk_instan_dari_cache() {
        assert!(!store::list_account_names().is_empty(), "butuh akun tersimpan");
        let t0 = std::time::Instant::now();
        let (n1, f1) = refresh_balances(false).await.unwrap();
        let d1 = t0.elapsed();
        let t1 = std::time::Instant::now();
        let (n2, f2) = refresh_balances(false).await.unwrap();
        let d2 = t1.elapsed();
        println!("pertama {:?} -> kedua {:?}", d1, d2);
        assert_eq!(n1, n2, "urutan nama harus identik");
        assert_eq!(f1.len(), f2.len(), "jumlah hasil per akun harus identik");
        assert!(
            d2 < std::time::Duration::from_millis(300),
            "segarkan kedua harus instan dari cache, tapi {:?}",
            d2
        );
        assert!(d1 > d2, "burst penuh harus lebih lambat dari cache");
    }

    /// Pre-warm menyala lalu pengguna langsung masuk daftar: dua pemanggil
    /// bersamaan harus berakhir menjadi SATU burst (lock menyatukan keduanya),
    /// keduanya menerima hasil yang sama.
    #[tokio::test]
    #[ignore = "butuh jaringan + akun tersimpan di PC ini"]
    async fn segarkan_bersamaan_menjadi_satu_burst() {
        assert!(!store::list_account_names().is_empty(), "butuh akun tersimpan");
        let t0 = std::time::Instant::now();
        let (a, b) = tokio::join!(refresh_balances(true), refresh_balances(false));
        let dur = t0.elapsed();
        let (n1, f1) = a.unwrap();
        let (n2, f2) = b.unwrap();
        println!("dua segarkan bersamaan selesai {:?} ({} hasil)", dur, f1.len());
        assert_eq!(n1, n2);
        assert_eq!(f1.len(), f2.len());
        // satu burst ~1,2-2,5 dtk untuk >100 akun; dua burst beruntun akan
        // mengambil >2,5 dtk — batasi longgar supaya tahan jaringan lambat
        assert!(
            dur < std::time::Duration::from_millis(4000),
            "terasa seperti dua burst terpisah: {:?}",
            dur
        );
    }

    #[test]
    fn next_akun_txt_path_menambah_nomor_berurutan() {
        let dir = std::env::temp_dir().join(format!("zr-akun-txt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p0 = next_akun_txt_path(&dir);
        assert_eq!(p0.file_name().unwrap().to_str().unwrap(), "akun.txt");
        std::fs::write(&p0, "0").unwrap();

        let p1 = next_akun_txt_path(&dir);
        assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "akun1.txt");
        std::fs::write(&p1, "1").unwrap();

        let p2 = next_akun_txt_path(&dir);
        assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "akun2.txt");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_dan_ekstrak_akun_txt_presisi() {
        let rows = vec![
            (String::from("amit.ghosh@mevday.com"), String::from("Subang22*Subang22*")),
            (String::from("bellaka285@mevday.com"), String::from("haflanfei*923425")),
        ];
        let bundle = r#"{"format":"zcode-rotator-portable","version":2,"accounts":[]}"#;
        let txt = format_akun_txt(&rows, bundle);
        let lines: Vec<&str> = txt.lines().collect();
        assert!(lines[0].starts_with("Username") && lines[0].contains("Password"));
        assert!(lines[1].starts_with("amit.ghosh@mevday.com") && lines[1].ends_with("Subang22*Subang22*"));
        assert!(lines[2].starts_with("bellaka285@mevday.com") && lines[2].ends_with("haflanfei*923425"));
        // Kolom Password harus sejajar lurus di semua baris
        let col_hdr = lines[0].find("Password").unwrap();
        let col_r1 = lines[1].find("Subang22*Subang22*").unwrap();
        let col_r2 = lines[2].find("haflanfei*923425").unwrap();
        assert_eq!(col_hdr, col_r1);
        assert_eq!(col_hdr, col_r2);
        // Ekstraksi kredensial dari akun.txt maupun JSON murni harus sama persis
        assert_eq!(extract_bundle_json_from_text(&txt), Some(bundle));
        assert_eq!(extract_bundle_json_from_text(bundle), Some(bundle));
    }
}
