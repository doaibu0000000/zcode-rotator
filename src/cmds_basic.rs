// cmds_basic.rs — capture, hapus, list, switch, export, import, diag
// (port cmdCapture/cmdHapus/cmdList/cmdSwitch/cmdExport/cmdImport dari zcode-rotator.js)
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

/// Ambil + susun baris daftar akun (tarik kuota segar dari API, ±satu menit
/// untuk banyak akun). Baris TANPA '\n' di ujung — dipakai cmd_list untuk
/// cetak penuh dan menu [1] untuk tampilan per halaman (tanpa scroll).
pub async fn list_rows() -> AResult<Vec<String>> {
    let (names, fresh) = refresh_balances(false).await?;
    build_list_lines(&names, &fresh)
}

/// Baris TERSTRUKTUR untuk menu [1] Ganti akun dan menu [3] Hapus akun —
/// SELALU menarik kuota terbaru langsung dari server (bukan dari cache).
pub async fn list_struct_rows() -> AResult<Vec<ListRow>> {
    list_struct_rows_force_refresh().await
}

/// Paksa penyegaran kuota dari server dengan baris progres (dipakai saat masuk
/// menu [1]/[3] maupun tombol R).
pub async fn list_struct_rows_force_refresh() -> AResult<Vec<ListRow>> {
    *segarkan_cache().lock().unwrap() = None;
    let t0 = std::time::Instant::now();
    let (names, fresh) = refresh_balances(false).await?;
    let t_burst = t0.elapsed();
    let rows = build_list_struct(&names, &fresh)?;
    logging::log_info_quiet(&format!(
        "[segarkan] total {}ms (refresh {}ms + susun baris {}ms)",
        t0.elapsed().as_millis(),
        t_burst.as_millis(),
        (t0.elapsed() - t_burst).as_millis()
    ));
    Ok(rows)
}

// ---------- cache hasil segarkan + penguncian burst ----------
//
// Masuk-ulang daftar akun (zr list / tes otomatis) dalam waktu singkat
// TIDAK menembakkan burst request lagi: hasil segarkan terakhir dipakai
// ulang selama masih segar (SEGARKAN_REUSE_MS) dan isi akun di disk tidak
// berubah. Menu [1] dan [3] selalu memanggil list_struct_rows_force_refresh()
// agar pengguna selalu mendapat data terbaru langsung dari server.
const SEGARKAN_REUSE_MS: u128 = 30_000;

struct SegarkanCache {
    at: std::time::Instant,
    names: Vec<String>,
    fresh: std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
}

fn segarkan_cache() -> &'static std::sync::Mutex<Option<SegarkanCache>> {
    static C: std::sync::OnceLock<std::sync::Mutex<Option<SegarkanCache>>> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(None))
}

fn segarkan_lock() -> &'static tokio::sync::Mutex<()> {
    static L: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Segarkan kuota SEMUA akun dari server sekali jalan (endpoint yang sama
/// dengan aplikasi resmi); kembalikan nama terurut + hasil per akun.
/// `quiet` = jalan di latar (pre-warm menu): tanpa baris progres.
async fn refresh_balances(
    quiet: bool,
) -> AResult<(Vec<String>, std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>)> {
    let _seri = segarkan_lock().lock().await;
    // hasil < 30 dtk yang lalu masih segar — pakai ulang bila daftar akun di
    // disk tidak berubah (tambah/hapus akun memaksa burst baru)
    {
        let cache = segarkan_cache().lock().unwrap();
        if let Some(c) = cache.as_ref() {
            if c.at.elapsed().as_millis() < SEGARKAN_REUSE_MS && store::list_account_names() == c.names {
                let names = c.names.clone();
                let fresh = c.fresh.clone();
                drop(cache);
                logging::log_info_quiet("[segarkan] pakai ulang hasil <30 dtk (instan, tanpa burst)");
                return Ok((names, fresh));
            }
        }
    }
    let t_start = std::time::Instant::now();
    // coba isi lastBalance dari log yang sudah ada (baca ekor file log hari ini sekali)
    if taillog::last_balance().is_none() {
        taillog::seed_balance_from_logs();
    }
    let names = store::list_account_names();
    if names.is_empty() {
        return Ok((Vec::new(), std::collections::HashMap::new()));
    }
    let active = store::detect_active_account();
    logging::log_info_quiet(&format!(
        "[segarkan] pre-work {}ms",
        t_start.elapsed().as_millis()
    ));
    let b = taillog::balance_summary();
    // panen data kuota akun AKTIF dari log ke meta-nya. Log aplikasi TIDAK
    // membawa identitas akun: tepat setelah pergantian, baris balance
    // terbaru di log masih milik akun LAMA — jangan ditanam ke meta akun baru.
    if let (Some(bs), Some((active_name, _))) = (&b, &active) {
        let dari_sebelum_switch = store::last_switch_ms().map_or(false, |sw| bs.balance.at <= sw);
        if !dari_sebelum_switch && bs.age_min <= cfg::cfg().balance_max_age_min as i64 {
            let patch = (|| -> Option<Map<String, Value>> {
                let m: Map<String, Value> = serde_json::from_str(
                    &std::fs::read_to_string(store::account_dir(active_name).join("meta.json")).ok()?,
                )
                .ok()?;
                Some(taillog::meta_patch_balance(&m, &bs.balance))
            })();
            if let Some(patch) = patch {
                store::save_account_meta(active_name, &patch);
            }
        }
    }
    // Kuota SEMUA akun (termasuk aktif) ditarik segar dari API — endpoint yang
    // sama dengan aplikasi resmi. Akun aktif memakai hasil API bila berhasil;
    // data log aplikasi jadi cadangan, dan cache meta cadangan terakhir.
    // Pool dipanaskan dulu (DNS pre-resolve), lalu seluruh request kuota
    // ditembakkan serentak (HTTP/1.1 — lihat catatan pengukuran di net.rs).
    let t_phase = std::time::Instant::now();
    net::ensure_balance_dns_pinned();
    let st = spawn_balance_refresh(names.clone());
    let total = names.len();
    // baris progres disegarkan di tempat (VT) supaya masa tunggu terasa hidup;
    // stdout piped (skrip) tetap senyap seperti dulu; pre-warm latar senyap total
    let vt = if quiet {
        false
    } else {
        std::io::IsTerminal::is_terminal(&std::io::stdout()) && crate::winutil::enable_vt_stdout()
    };
    if !vt && !quiet {
        outln(&format!("    Menyegarkan kuota {} akun ...", total));
    }
    // polling rapat (40ms) supaya selesainya request TERAKHIR tidak menunggu
    // sisa jeda polling lama (150ms) — baris progres digambar ulang hanya saat
    // angkanya benar-benar berubah
    let mut tampil: usize = usize::MAX;
    while st.done.load(std::sync::atomic::Ordering::Relaxed) < total {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        if vt {
            let d = st.done.load(std::sync::atomic::Ordering::Relaxed);
            if d != tampil {
                tampil = d;
                logging::out_raw(&format!("\r  Menyegarkan kuota {}/{} akun ...", d, total));
            }
        }
    }
    if vt {
        // hapus baris progres supaya render berikutnya mulai bersih
        logging::out_raw("\r\x1b[2K");
    }
    logging::log_info_quiet(&format!(
        "[segarkan] {} akun selesai {}ms",
        total,
        t_phase.elapsed().as_millis()
    ));
    let fresh: std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)> =
        st.fresh.lock().unwrap().clone();
    // histogram status HTTP (hanya ke file log): 1 baris ringkas untuk
    // memantau kesehatan burst — kegagalan massal (0/5xx) langsung terlihat
    {
        let mut hist: std::collections::BTreeMap<u16, usize> = std::collections::BTreeMap::new();
        for (_, s) in fresh.values() {
            *hist.entry(*s).or_insert(0) += 1;
        }
        let bagian: Vec<String> = hist.iter().map(|(k, v)| format!("{}={}", k, v)).collect();
        logging::log_info_quiet(&format!("[segarkan] status: {}", bagian.join(" ")));
    }
    // meta baru saja diperbarui hasil segarkan API — ambil ulang urutan nama
    // supaya nomor yang tampil di layar INI (terurut sisa token terbanyak)
    // sama persis dengan yang dihitung "zr switch/hapus/klaim <nomor>"
    // ketika perintah itu dijalankan setelahnya
    let names = store::list_account_names();
    *segarkan_cache().lock().unwrap() = Some(SegarkanCache {
        at: std::time::Instant::now(),
        names: names.clone(),
        fresh: fresh.clone(),
    });
    Ok((names, fresh))
}

/// Pre-warm menu: panaskan koneksi TLS/DNS ke server ZCode + muat seluruh
/// metadata akun & dekripsi JWT ke RAM di latar begitu menu utama terbuka,
/// TANPA menghabiskan kuota rate-limit server sebelum pengguna memilih [1]/[3].
/// Saat pengguna menekan [1] atau [3], penyegaran live ke server langsung
/// melesat tanpa hambatan I/O disk, dekripsi AES, maupun cold handshake TLS.
pub async fn prewarm_balances() {
    net::warm_balance_pool();
    tokio::task::spawn_blocking(|| {
        if taillog::last_balance().is_none() {
            taillog::seed_balance_from_logs();
        }
        let names = store::list_account_names();
        for n in names {
            if let Ok(acc) = store::load_account(&n) {
                let _ = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                let _ = crate::device::ensure_for_account(&n, &acc.meta);
            }
        }
    });
}

/// Satu task kuota per akun: panggil API billing dengan deviceMid akunnya
/// sendiri (panggilan inilah yang membuat server menyediakan tawaran Start
/// Plan untuk device tersebut), tulis hasilnya ke meta, lalu laporkan.
pub async fn fetch_and_patch_balance(n: String) -> (String, Option<Vec<taillog::BucketPct>>, u16) {
    fetch_and_patch_balance_striped(n, 0, std::sync::Arc::new(Vec::new())).await
}

async fn fetch_and_patch_balance_striped(
    n: String,
    idx: usize,
    proxies: std::sync::Arc<Vec<String>>,
) -> (String, Option<Vec<taillog::BucketPct>>, u16) {
    let Ok(acc) = store::load_account(&n) else { return (n, None, 0u16) };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    let dev = crate::device::ensure_for_account(&n, &acc.meta);
    let (status, bal) = net::fetch_account_balance_with_mid_striped(&jwt, &dev.device_mid, idx, &proxies).await;
    if status != 200 {
        return (n, None, status);
    }
    let patch = match &bal {
        Some(b) => acc
            .meta
            .as_object()
            .map(|m| taillog::meta_patch_balance(m, b)),
        None => {
            let mut p = Map::new();
            p.insert(String::from("lastPercent"), Value::Null);
            p.insert(String::from("lastBuckets"), json!([]));
            p.insert(String::from("lastBalanceAt"), Value::String(logging::ts()));
            p.insert(String::from("lastModels"), json!([]));
            Some(p)
        }
    };
    if let Some(patch) = patch {
        store::save_account_meta(&n, &patch);
    }
    (n, bal.map(|bb| bb.buckets), status)
}

/// Keadaan segarkan bersama: hasil per akun + penghitung selesai untuk baris
/// progres. fresh diisi task di latar, dibaca pemanggil sewaktu-waktu.
pub struct RefreshState {
    pub fresh: std::sync::Mutex<std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>>,
    pub done: std::sync::atomic::AtomicUsize,
}

/// Tembakkan SEKALI seluruh request kuota untuk `names` secara paralel di
/// latar; tiap jawaban langsung masuk RefreshState dan meta akunnya
/// diperbarui. Tidak menunggu apa pun — pemanggil yang menunggu lewat `done`.
pub fn spawn_balance_refresh(names: Vec<String>) -> std::sync::Arc<RefreshState> {
    let st = std::sync::Arc::new(RefreshState {
        fresh: std::sync::Mutex::new(std::collections::HashMap::new()),
        done: std::sync::atomic::AtomicUsize::new(0),
    });
    let st2 = st.clone();
    tokio::spawn(async move {
        use futures_util::StreamExt;
        let proxies = std::sync::Arc::new(
            crate::cmds_proxy::load_pool()
                .into_iter()
                .filter(|p| !p.contains("38.154.185.97"))
                .collect::<Vec<String>>(),
        );
        let mut set = futures_util::stream::FuturesUnordered::new();
        for (idx, n) in names.into_iter().enumerate() {
            let p = proxies.clone();
            set.push(tokio::spawn(fetch_and_patch_balance_striped(n, idx, p)));
        }
        while let Some(joined) = set.next().await {
            if let Ok(msg) = joined {
                st2.fresh.lock().unwrap().insert(msg.0, (msg.1, msg.2));
            }
            st2.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    st
}

/// Rakit baris daftar bernomor dari urutan nama + hasil segarkan yang
/// diberikan — tanpa jaringan, tanpa efek samping. Dipakai `zr list` maupun
/// menu, sehingga tampilan dan penomoran selalu identik.
/// Satu baris daftar akun dalam bentuk TERSTRUKTUR — dipakai bersama oleh
/// `zr list` (teks bracket) dan menu daftar akun (tabel profesional).
pub struct ListRow {
    pub idx: usize,
    pub name: String,
    pub email: String,
    pub buckets: Option<Vec<taillog::BucketPct>>,
    pub note: String,
    pub aktif: bool,
}

pub fn build_list_struct(
    names: &[String],
    fresh: &std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
) -> AResult<Vec<ListRow>> {
    if taillog::last_balance().is_none() {
        taillog::seed_balance_from_logs();
    }
    let active = store::detect_active_account();
    let b = taillog::balance_summary();
    let mut rows: Vec<ListRow> = Vec::new();
    for (i, n) in names.iter().enumerate() {
        let mut email = String::from("-");
        let mut buckets: Option<Vec<taillog::BucketPct>> = None;
        let is_active = active.as_ref().map_or(false, |(a, _)| a == n);
        let _ = (|| -> Option<()> {
            let acc = store::load_account(n).ok()?;
            email = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), "-");
            let meta = &acc.meta;
            let api_fresh = fresh.get(n).and_then(|(b, _)| b.clone());
            if is_active {
                if let Some(bk) = api_fresh {
                    // hasil API segar menang untuk akun aktif (endpoint resmi)
                    buckets = Some(bk);
                } else if let Some(bs) = &b {
                    // cadangan: data log aplikasi (paling segar yang tersedia).
                    // HANYA bila dihasilkan SETELAH pergantian terakhir — data
                    // log lebih tua dari switch itu milik akun sebelumnya.
                    let stlh_switch = store::last_switch_ms().map_or(true, |sw| bs.balance.at > sw);
                    if stlh_switch {
                        buckets = Some(bs.balance.buckets.clone());
                    }
                }
                if buckets.is_none() {
                    buckets = meta_buckets(meta);
                }
            } else if let Some((fb, st)) = fresh.get(n) {
                if let Some(bk) = fb {
                    buckets = Some(bk.clone());
                } else if *st != 200 {
                    // API gagal -> data terakhir yang tersimpan
                    buckets = meta_buckets(meta);
                }
                // status 200 tanpa plan: memang belum ada plan — jangan pakai cache
            } else {
                buckets = meta_buckets(meta);
            }
            Some(())
        })();
        // keterangan sebab kuota kosong, supaya tidak lagi jadi teka-teki.
        // TEKS PENDEK: di tabel menu catatan dicetak menggantikan kolom kuota
        // sehingga harus muat dalam lebar console (~60 kolom) tanpa patah baris.
        let note = match fresh.get(n) {
            Some((b, 200)) if b.is_none() && buckets.is_none() => {
                String::from("  <- belum ada plan")
            }
            Some((_, 401)) | Some((_, 403)) => String::from("  <- token ditolak server"),
            Some((_, 0)) if buckets.is_none() => String::from("  <- server tidak menjawab"),
            None if buckets.is_none() => {
                if let Ok(acc) = store::load_account(n) {
                    if let Some(s) = acc.meta.get("lastNote").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        format!("  <- {}", s.trim_start_matches("<-").trim())
                    } else if acc.meta.get("lastPercent").is_some_and(|v| v.is_null()) {
                        String::from("  <- belum ada plan")
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        };
        rows.push(ListRow { idx: i + 1, name: n.clone(), email, buckets, note, aktif: is_active });
    }

    Ok(rows)
}

/// `zr list` — baris teks bracket (format lama, tetap dipakai CLI).
pub fn build_list_lines(
    names: &[String],
    fresh: &std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
) -> AResult<Vec<String>> {
    let rows = build_list_struct(names, fresh)?;
    // bracket kuota: tiap bucket dalam kurungnya sendiri, kolom sejajar antar baris
    let rows_buckets: Vec<Option<Vec<taillog::BucketPct>>> = rows.iter().map(|r| r.buckets.clone()).collect();
    let (row_brackets, col_w) = taillog::layout_bucket_brackets(&rows_buckets);
    // email ditepati sampai lebar email terpanjang + 2 spasi; nomor satu digit
    // diberi spasi tambahan DI LUAR kurung supaya tulisannya sejajar dengan
    // baris nomor dua digit
    let w = rows.iter().map(|r| r.email.chars().count()).max().unwrap_or(10).max(10) + 2;
    let iw = rows.len().to_string().len();
    // seluruh baris daftar dirakit dulu lalu dicetak SEKALI (satu tulisan
    // atomik ke console) — mengecilkan jendela artefak rendering conhost
    let mut keluaran: Vec<String> = Vec::new();
    for r in &rows {
        let rb = &row_brackets[r.idx - 1];
        let extra = match rb {
            Some(v) => {
                let parts: Vec<String> = v
                    .iter()
                    .enumerate()
                    .map(|(j, b)| format!("{:<w$}", b, w = col_w[j]))
                    .collect();
                format!("  {}", parts.join(" "))
            }
            None => String::new(),
        };
        keluaran.push(format!(
            "    [{}]{} {}{}{}",
            r.idx,
            " ".repeat(iw - r.idx.to_string().len()),
            store::pad_end(&r.email, w),
            extra,
            r.note
        ));
    }
    Ok(keluaran)
}

/// `zr list` — cetak daftar penuh sekali jalan (dipakai dari terminal;
/// menu [1] memakai list_rows() + tampilan per halaman agar tidak perlu
/// me-scroll jendela — scroll cepat memicu bug render conhost).
pub async fn cmd_list() -> AResult<()> {
    let rows = list_rows().await?;
    if rows.is_empty() {
        outln("    Belum ada akun tersimpan.");
        return Ok(());
    }
    let mut keluaran = String::new();
    for l in &rows {
        keluaran.push_str(l);
        keluaran.push('\n');
    }
    logging::out_raw(&keluaran);
    Ok(())
}

/// Versi realtime (tampil instan dari cache, diperbarui di tempat, pantau
/// langsung sampai tombol ditekan). Dipertahankan sebagai alternatif —
/// menu memakai cmd_list versi tunggu-selesai seperti di versi 12.
#[allow(dead_code)]
pub async fn cmd_list_realtime() -> AResult<()> {
    // coba isi lastBalance dari log yang sudah ada (baca ekor file log hari ini sekali)
    if taillog::last_balance().is_none() {
        taillog::seed_balance_from_logs();
    }
    let names = store::list_account_names();
    if names.is_empty() {
        outln("    Belum ada akun tersimpan.");
        return Ok(());
    }
    let active = store::detect_active_account();
    let b = taillog::balance_summary();
    // panen data kuota akun AKTIF dari log ke meta-nya. Log aplikasi TIDAK
    // membawa identitas akun: tepat setelah pergantian, baris balance
    // terbaru di log masih milik akun LAMA — jangan ditanam ke meta akun baru.
    if let (Some(bs), Some((active_name, _))) = (&b, &active) {
        let dari_sebelum_switch = store::last_switch_ms().map_or(false, |sw| bs.balance.at <= sw);
        if !dari_sebelum_switch && bs.age_min <= cfg::cfg().balance_max_age_min as i64 {
            let patch = (|| -> Option<Map<String, Value>> {
                let m: Map<String, Value> = serde_json::from_str(
                    &std::fs::read_to_string(store::account_dir(active_name).join("meta.json")).ok()?,
                )
                .ok()?;
                Some(taillog::meta_patch_balance(&m, &bs.balance))
            })();
            if let Some(patch) = patch {
                store::save_account_meta(active_name, &patch);
            }
        }
    }

    // ===== REALTIME =====
    // Dulu: tunggu SEMUA request kuota selesai (35 akun × timeout 8 dtk) sebelum
    // satu baris pun tampil — itulah yang membuat menu terasa lambat. Kini:
    // tabel tampil SEKETIKA dari cache, lalu kuota tiap akun diperbarui langsung
    // di tempat begitu jawaban server masing-masing datang.
    use futures_util::StreamExt;
    use std::io::IsTerminal;
    let interactive = std::io::stdout().is_terminal();
    let vt = interactive && crate::winutil::enable_vt_stdout();
    let active_name = active.as_ref().map(|(a, _)| a.clone());
    // cadangan kuota akun aktif dari log aplikasi
    let active_log_buckets = b.as_ref().map(|bs| bs.balance.buckets.clone());

    let total = names.len();
    let fresh = std::collections::HashMap::new();
    let mut rows: Vec<RtRow> = names
        .iter()
        .enumerate()
        .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
        .collect();
    let mut canvas = ListCanvas::empty();
    if interactive && vt {
        // tampilan instan hanya masuk akal bila VT aktif (bisa ditimpa di
        // tempat) — console tanpa VT mencetak sekali di akhir saja, kalau tidak
        // blok-blok akan menumpuk menjadi tulisan berulang-ulang
        print_list_block(&mut canvas, &rows, &ListStatus::Refreshing(0, total), vt, interactive);
    }

    let mut fresh: std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)> =
        std::collections::HashMap::new();
    let mut set = futures_util::stream::FuturesUnordered::new();
    for n in &names {
        let n = n.clone();
        set.push(tokio::spawn(async move {
            let Ok(acc) = store::load_account(&n) else { return (n, None, 0u16) };
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            // balance dengan deviceMid akun ini sendiri (bukan mid fallback PC):
            // inilah panggilan billing yang membuat server menyediakan tawaran
            // Start Plan untuk device akun tersebut
            let dev = crate::device::ensure_for_account(&n, &acc.meta);
            let (status, bal) = net::fetch_account_balance_with_mid(&jwt, &dev.device_mid).await;
            if status != 200 {
                return (n, None, status);
            }
            let patch = match &bal {
                Some(b) => (|| -> Option<Map<String, Value>> {
                    let m: Map<String, Value> = serde_json::from_str(
                        &std::fs::read_to_string(store::account_dir(&n).join("meta.json")).ok()?,
                    )
                    .ok()?;
                    Some(taillog::meta_patch_balance(&m, b))
                })(),
                None => {
                    let mut p = Map::new();
                    p.insert(String::from("lastPercent"), Value::Null);
                    p.insert(String::from("lastBuckets"), json!([]));
                    p.insert(String::from("lastBalanceAt"), Value::String(logging::ts()));
                    p.insert(String::from("lastModels"), json!([]));
                    Some(p)
                }
            };
            if let Some(patch) = patch {
                store::save_account_meta(&n, &patch);
            }
            let buckets = bal.map(|bb| bb.buckets);
            (n, buckets, status)
        }));
    }
    let mut done = 0usize;
    let mut last_render = logging::now_ms();
    while done < total {
        match tokio::time::timeout(std::time::Duration::from_millis(250), set.next()).await {
            Ok(Some(Ok((n, models, st)))) => {
                done += 1;
                fresh.insert(n, (models, st));
                rows = names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
                    .collect();
                if vt && logging::now_ms() - last_render >= 300 {
                    print_list_block(&mut canvas, &rows, &ListStatus::Refreshing(done, total), vt, interactive);
                    last_render = logging::now_ms();
                }
            }
            Ok(Some(Err(_))) => done += 1, // task panic — tanpa data, lanjut
            Ok(None) => break,             // semua selesai
            Err(_) => {
                // tombol ditekan saat menyegarkan: lewati sisa segarkan —
                // mode pantau berikutnya yang akan menghentikan alur
                if crate::winutil::console_key_pressed() {
                    break;
                }
            }
        }
    }
    rows = names
        .iter()
        .enumerate()
        .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
        .collect();
    if interactive {
        print_list_block(&mut canvas, &rows, &ListStatus::Final, vt, interactive);
    } else {
        // stdout di-pipe (skrip): perilaku lama — cetak sekali tanpa status
        print_list_block(&mut canvas, &rows, &ListStatus::Final, false, false);
        return Ok(());
    }

    // ===== PANTAU LANGSUNG =====
    // Setelah segaris penuh tersegarkan, terus pantau: tiap siklus pendek kuota
    // & status token ditarik ulang dan tabel diperbarui di tempat — perubahan
    // (kuota turun/naik, token ditolak, akun pulih) tampil realtime tanpa
    // keluar-masuk menu. Tombol apa pun menghentikan pantauan.
    const WATCH_INTERVAL_MS: i64 = 5000;
    // saring dulu: event mouse/fokus/resize tidak boleh dianggap "tombol"
    crate::winutil::console_input_keys_only();
    loop {
        let wait_until = logging::now_ms() + WATCH_INTERVAL_MS;
        let mut stop = false;
        while logging::now_ms() < wait_until {
            if crate::winutil::console_key_pressed() {
                stop = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        if stop {
            crate::winutil::flush_console_input();
            break;
        }
        let mut set2 = futures_util::stream::FuturesUnordered::new();
        for n in &names {
            let n = n.clone();
            set2.push(tokio::spawn(async move {
                let Ok(acc) = store::load_account(&n) else { return (n, None, 0u16) };
                let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                let dev = crate::device::ensure_for_account(&n, &acc.meta);
                let (status, bal) = net::fetch_account_balance_with_mid(&jwt, &dev.device_mid).await;
                if status != 200 {
                    return (n, None, status);
                }
                let patch = match &bal {
                    Some(b) => (|| -> Option<Map<String, Value>> {
                        let m: Map<String, Value> = serde_json::from_str(
                            &std::fs::read_to_string(store::account_dir(&n).join("meta.json")).ok()?,
                        )
                        .ok()?;
                        Some(taillog::meta_patch_balance(&m, b))
                    })(),
                    None => {
                        let mut p = Map::new();
                        p.insert(String::from("lastPercent"), Value::Null);
                    p.insert(String::from("lastBuckets"), json!([]));
                        p.insert(String::from("lastBalanceAt"), Value::String(logging::ts()));
                        p.insert(String::from("lastModels"), json!([]));
                        Some(p)
                    }
                };
                if let Some(patch) = patch {
                    store::save_account_meta(&n, &patch);
                }
                let buckets = bal.map(|bb| bb.buckets);
                (n, buckets, status)
            }));
        }
        let mut done2 = 0usize;
        while done2 < total {
            if crate::winutil::console_key_pressed() {
                stop = true;
                break;
            }
            match tokio::time::timeout(std::time::Duration::from_millis(250), set2.next()).await {
                Ok(Some(Ok((n, models, st)))) => {
                    done2 += 1;
                    fresh.insert(n, (models, st));
                    rows = names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
                        .collect();
                    if logging::now_ms() - last_render >= 300 {
                        let t = chrono::Local::now().format("%H:%M:%S").to_string();
                        print_list_block(&mut canvas, &rows, &ListStatus::Watching(t), vt, interactive);
                        last_render = logging::now_ms();
                    }
                }
                Ok(Some(Err(_))) => done2 += 1,
                Ok(None) => break,
                Err(_) => {}
            }
        }
        rows = names
            .iter()
            .enumerate()
            .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
            .collect();
        if stop {
            crate::winutil::flush_console_input();
            print_list_block(&mut canvas, &rows, &ListStatus::Final, vt, interactive);
            break;
        }
        let t = chrono::Local::now().format("%H:%M:%S").to_string();
        print_list_block(&mut canvas, &rows, &ListStatus::Watching(t), vt, interactive);
        last_render = logging::now_ms();
    }
    Ok(())
}

/// Status garis atas blok daftar.
enum ListStatus {
    /// sedang menunggu jawaban server (x dari y akun)
    Refreshing(usize, usize),
    /// segaris penuh selesai
    Final,
    /// mode pantau langsung — jam terakhir pembaruan
    Watching(String),
}

/// Baris milik tampilan realtime (mode pantau) — bentuknya sama dengan
/// `ListRow` tetapi tanpa penanda aktif (penanda ditangani pemanggil).
struct RtRow {
    idx: usize,
    email: String,
    buckets: Option<Vec<taillog::BucketPct>>,
    note: String,
}

/// Susun satu baris tampilan daftar: email, kuota (hasil API menang, cache
/// log/meta cadangan), dan keterangan sebab — logika sama persis dengan
/// tampilan lama, hanya dipisah agar bisa dipanggil ulang untuk pembaruan
/// realtime.
fn build_list_row(
    n: &str,
    idx: usize,
    active_name: Option<&str>,
    active_log_buckets: Option<Vec<taillog::BucketPct>>,
    fresh: &std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
) -> RtRow {
    let mut email = String::from("-");
    let mut buckets: Option<Vec<taillog::BucketPct>> = None;
    let _ = (|| -> Option<()> {
        let acc = store::load_account(n).ok()?;
        email = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), "-");
        let meta = &acc.meta;
        let is_active = active_name == Some(n);
        let api_fresh = fresh.get(n).and_then(|(b, _)| b.clone());
        if is_active {
            if let Some(bk) = api_fresh {
                // hasil API segar menang untuk akun aktif (endpoint resmi)
                buckets = Some(bk);
            } else if let Some(lb) = &active_log_buckets {
                // cadangan: data log aplikasi (paling segar yang tersedia)
                buckets = Some(lb.clone());
            } else {
                buckets = meta_buckets(meta);
            }
        } else if let Some((fb, st)) = fresh.get(n) {
            if let Some(bk) = fb {
                buckets = Some(bk.clone());
            } else if *st != 200 {
                // API gagal -> data terakhir yang tersimpan
                buckets = meta_buckets(meta);
            }
            // status 200 tanpa plan: memang belum ada plan — jangan pakai cache
        } else {
            buckets = meta_buckets(meta);
        }
        Some(())
    })();
    // keterangan sebab kuota kosong, supaya tidak lagi jadi teka-teki
    let note = match fresh.get(n) {
        Some((b, 200)) if b.is_none() && buckets.is_none() => {
            String::from("  <- belum ada plan (klaim dulu: zr klaim)")
        }
        Some((_, 401)) | Some((_, 403)) => {
            let bisa_pulih = store::load_account(n)
                .ok()
                .and_then(|a| store::load_chat_session_token(&a.meta))
                .is_some();
            if bisa_pulih {
                String::from("  <- token ditolak server (bisa dipulihkan otomatis: zr refresh)")
            } else {
                String::from("  <- token ditolak server")
            }
        }
        Some((_, 0)) if buckets.is_none() => String::from("  <- server tidak menjawab"),
        _ => String::new(),
    };
    RtRow { idx, email, buckets, note }
}

/// Render blok tabel daftar (realtime in-place maupun fallback polos).
fn render_list_block(rows: &[RtRow], status: &ListStatus, with_hint: bool) -> String {
    let rows_buckets: Vec<Option<Vec<taillog::BucketPct>>> = rows.iter().map(|r| r.buckets.clone()).collect();
    let (row_brackets, col_w) = taillog::layout_bucket_brackets(&rows_buckets);
    // email ditepati sampai lebar email terpanjang + 2 spasi; nomor satu digit
    // diberi spasi tambahan DI LUAR kurung supaya tulisannya sejajar dengan
    // baris nomor dua digit
    let w = rows.iter().map(|r| r.email.chars().count()).max().unwrap_or(10).max(10) + 2;
    let iw = rows.len().to_string().len();
    let mut out = String::new();
    match status {
        ListStatus::Refreshing(done, total) => {
            out.push_str(&format!("    kuota: menyegarkan dari server … {}/{}\n", done, total))
        }
        ListStatus::Final => out.push_str(&format!("    {} akun — kuota segar dari server\n", rows.len())),
        ListStatus::Watching(t) => out.push_str(&format!(
            "    PANTAU LANGSUNG — terakhir diperbarui {} — perubahan kuota/token tampil otomatis; tekan tombol apa pun untuk berhenti\n",
            t
        )),
    }
    for (r, rb) in rows.iter().zip(&row_brackets) {
        let extra = match rb {
            Some(v) => {
                let parts: Vec<String> = v
                    .iter()
                    .enumerate()
                    .map(|(i, b)| format!("{:<w$}", b, w = col_w[i]))
                    .collect();
                format!("  {}", parts.join(" "))
            }
            None => String::new(),
        };
        out.push_str(&format!(
            "    [{}]{} {}{}{}\n",
            r.idx,
            " ".repeat(iw - r.idx.to_string().len()),
            store::pad_end(&r.email, w),
            extra,
            r.note
        ));
    }
    if with_hint {
        // tampil sejak render pertama — terlihat seperti proses yang berjalan
        out.push_str("    [Enter] kembali ke menu ...\n");
    }
    out
}

/// Kanvas blok daftar: baris logis terakhir yang dirender. Pembaruan
/// berikutnya dibandingkan dengannya — hanya baris yang berubah yang ditulis
/// ulang, sehingga tidak ada clear-all + repaint (sumber kedip).
struct ListCanvas {
    lines: Vec<String>,
}

impl ListCanvas {
    fn empty() -> Self {
        ListCanvas { lines: Vec::new() }
    }
}

/// Cetak/mutakhirkan blok tabel TANPA KEDIP:
/// - gambar pertama: tulis blok (tanpa newline terakhir — kursor berakhir di
///   akhir baris terakhir, jadi inilah posisi awal diff berikutnya);
/// - pembaruan: bandingkan baris demi baris, tulis ulang HANYA baris yang
///   berubah (kursor berpindah presisi, `\x1b[2K` per baris) — bila tidak ada
///   yang berubah, tidak ada output sama sekali;
/// - tinggi berubah (resize console): repaint penuh sekali blok.
/// Invariant posisi kursor setelah setiap panggilan: di akhir baris terakhir.
fn print_list_block(canvas: &mut ListCanvas, rows: &[RtRow], status: &ListStatus, vt: bool, with_hint: bool) {
    let block = render_list_block(rows, status, with_hint);
    let new_lines: Vec<String> = block.lines().map(|s| s.to_string()).collect();
    if !vt {
        // tanpa VT (stdout di-pipe / console tua): cetak blok penuh apa adanya
        if !canvas.lines.is_empty() {
            logging::out_raw("\n");
        }
        logging::out_raw(&block);
        canvas.lines = new_lines;
        return;
    }
    let n = new_lines.len();
    if canvas.lines.is_empty() {
        logging::out_raw(block.trim_end_matches('\n'));
        canvas.lines = new_lines;
        return;
    }
    if n != canvas.lines.len() {
        // tinggi berubah: repaint penuh satu blok (jarang — resize console)
        logging::out_raw(&format!("\r\x1b[{}A\x1b[J", canvas.lines.len() - 1));
        logging::out_raw(block.trim_end_matches('\n'));
        canvas.lines = new_lines;
        return;
    }
    // diff baris — tanpa clear layar, tanpa blank flash
    let mut seq = String::new();
    let mut last: Option<usize> = None;
    for (i, (old, new)) in canvas.lines.iter().zip(new_lines.iter()).enumerate() {
        if old == new {
            continue;
        }
        let from = last.unwrap_or(n - 1);
        if i <= from {
            seq.push('\r');
            if from - i > 0 {
                seq.push_str(&format!("\x1b[{}A", from - i));
            }
        } else {
            if i - from > 0 {
                seq.push_str(&format!("\x1b[{}B", i - from));
            }
            seq.push('\r');
        }
        seq.push_str("\x1b[2K");
        seq.push_str(new);
        last = Some(i);
    }
    if let Some(i) = last {
        if i < n - 1 {
            seq.push_str(&format!("\x1b[{}B", n - 1 - i));
        }
    }
    if !seq.is_empty() {
        logging::out_raw(&seq);
    }
    canvas.lines = new_lines;
}

fn meta_buckets(meta: &Value) -> Option<Vec<taillog::BucketPct>> {
    taillog::meta_buckets_from(meta)
}

/// Kedaluwarsa (epoch ms) oauth:zai:access_token milik snapshot, bila JWT-nya
/// membawa klaim exp. Token tanpa exp dianggap tak berbatas -> None.
fn access_token_exp_ms(cred_obj: &Map<String, Value>) -> Option<i64> {
    let tok = net::decrypt_field(cred_obj, "oauth:zai:access_token");
    let p = crypt::jwt_payload(&tok)?;
    let exp = p.get("exp")?.as_f64()?;
    Some((exp * 1000.0) as i64)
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
// Export / Import — pindah akun ke PC atau laptop baru
// ---------------------------------------------------------------------------

const BUNDLE_FORMAT: &str = "zcode-rotator-portable";
pub const AKUN_CRED_MARKER: &str = "--- ZCODE-ROTATOR-CREDENTIALS-V1 ---";

/// Tentukan nama file berikutnya di `dir`: `akun.txt`, lalu `akun1.txt`,
/// `akun2.txt`, dst. bila file dengan nama yang sama sudah ada.
pub fn next_akun_txt_path(dir: &std::path::Path) -> PathBuf {
    let first = dir.join("akun.txt");
    if !first.exists() {
        return first;
    }
    let mut n = 1usize;
    loop {
        let cand = dir.join(format!("akun{}.txt", n));
        if !cand.exists() {
            return cand;
        }
        n += 1;
    }
}

/// Format isi `akun.txt`: tabel `Username` & `Password` rapi rata kolom di bagian
/// atas, diikuti blok kredensial portabel lengkap agar bisa langsung di-import
/// tanpa membuka browser lagi.
pub fn format_akun_txt(rows: &[(String, String)], bundle_json: &str) -> String {
    let col_w = rows
        .iter()
        .map(|(u, _)| u.chars().count())
        .max()
        .unwrap_or(28)
        .max(28)
        + 8;
    let mut out = String::new();
    out.push_str(&format!("{:<width$}{}\r\n", "Username", "Password", width = col_w));
    for (u, p) in rows {
        out.push_str(&format!("{:<width$}{}\r\n", u, p, width = col_w));
    }
    out.push_str("\r\n");
    out.push_str(AKUN_CRED_MARKER);
    out.push_str("\r\n");
    out.push_str(bundle_json);
    out.push_str("\r\n");
    out
}

/// Ambil potongan JSON bundle dari file `akun.txt` (setelah marker) atau file `.json` biasa.
pub fn extract_bundle_json_from_text(raw: &str) -> Option<&str> {
    if let Some(pos) = raw.find(AKUN_CRED_MARKER) {
        let after = raw[pos + AKUN_CRED_MARKER.len()..].trim();
        if !after.is_empty() {
            return Some(after);
        }
    }
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        Some(trimmed)
    } else {
        None
    }
}

/// Export daftar akun tertentu (`names`) lengkap dengan seluruh kredensial
/// terdekripsi portabel + tabel Username & Password ke `dir/akun.txt` (`akun1.txt`, ...).
/// Return `(path_terbentuk, jumlah_tersimpan, jumlah_dilewati)`.
pub fn export_accounts_to_txt_in_dir(
    names: &[String],
    dir: &std::path::Path,
) -> AResult<(PathBuf, usize, usize)> {
    if names.is_empty() {
        return Err(AppError::new("Tidak ada akun pada kategori ini untuk disimpan."));
    }
    let mut accounts: Vec<Value> = Vec::new();
    let mut table_rows: Vec<(String, String)> = Vec::new();
    let mut skipped = 0usize;

    for n in names {
        let Ok(acc) = store::load_account(n) else {
            skipped += 1;
            continue;
        };
        let (ok, _) = crypt::verify_snapshot_local(&acc.cred_obj);
        if !ok {
            skipped += 1;
            continue;
        }
        let mut enc_keys: Vec<Value> = Vec::new();
        let mut plain = Map::new();
        for (k, v) in &acc.cred_obj {
            if let Value::String(s) = v {
                if crypt::is_encrypted_cred(s) {
                    enc_keys.push(Value::String(k.clone()));
                    plain.insert(k.clone(), Value::String(crypt::decrypt_value(s).unwrap_or_default()));
                    continue;
                }
            }
            plain.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&acc.cred_obj);
        let email = id
            .as_ref()
            .and_then(|i| i.info.get("email"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| acc.meta.get("email").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
            .or_else(|| {
                acc.meta
                    .get("tmailMailbox")
                    .and_then(|t| t.get("email"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(&acc.name)
            .to_string();
        let zai_pw = acc
            .meta
            .get("zaiPassword")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let display_pw = zai_pw
            .clone()
            .or_else(|| {
                acc.meta
                    .get("tmailMailbox")
                    .and_then(|t| t.get("password"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| String::from("-"));

        table_rows.push((email.clone(), display_pw));

        let chat_sess_plain = store::load_chat_session_token(&acc.meta);
        let mut entry = Map::new();
        entry.insert(String::from("name"), Value::String(acc.name.clone()));
        entry.insert(
            String::from("displayName"),
            Value::String(
                acc.meta
                    .get("displayName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| store::display_name(id.as_ref(), &acc.name)),
            ),
        );
        entry.insert(String::from("email"), Value::String(email));
        if let Some(ca) = acc.meta.get("capturedAt").and_then(|v| v.as_str()) {
            entry.insert(String::from("capturedAt"), Value::String(ca.to_string()));
        }
        if let Some(pw) = zai_pw {
            entry.insert(String::from("zaiPassword"), Value::String(pw));
        }
        if let Some(tm) = acc.meta.get("tmailMailbox") {
            entry.insert(String::from("tmailMailbox"), tm.clone());
        }
        if let Some(dp) = acc.meta.get("deviceProfile") {
            entry.insert(String::from("deviceProfile"), dp.clone());
        }
        if let Some(cb) = acc.meta.get("createdBy") {
            entry.insert(String::from("createdBy"), cb.clone());
        }
        if let Some(lb) = acc.meta.get("lastBalance") {
            entry.insert(String::from("lastBalance"), lb.clone());
        }
        if let Some(lba) = acc.meta.get("lastBalanceAt") {
            entry.insert(String::from("lastBalanceAt"), lba.clone());
        }
        if let Some(tok) = chat_sess_plain {
            entry.insert(String::from("chatSessionTokenPlain"), Value::String(tok));
        }
        entry.insert(String::from("encKeys"), Value::Array(enc_keys));
        entry.insert(String::from("credentials"), Value::Object(plain));
        accounts.push(Value::Object(entry));
    }

    if accounts.is_empty() {
        return Err(AppError::new(
            "Tidak ada akun yang bisa disimpan (snapshot bukan buatan PC ini).",
        ));
    }

    let bundle = json!({
        "format": BUNDLE_FORMAT,
        "version": 2,
        "protected": false,
        "createdAt": logging::ts(),
        "sourceMachine": {
            "username": cfg::username(),
            "homedir": cfg::home(),
            "platform": net::platform_str()
        },
        "accounts": accounts
    });
    let bundle_json = serde_json::to_string(&bundle)?;
    let content = format_akun_txt(&table_rows, &bundle_json);
    let _ = std::fs::create_dir_all(dir);
    let outfile = next_akun_txt_path(dir);
    store::atomic_write(&outfile, &content)?;
    Ok((outfile, accounts.len(), skipped))
}

pub struct ImportSummary {
    pub added: usize,
    pub overwritten: usize,
    pub dup: usize,
    pub imported_names: Vec<String>,
}

/// Import akun dari file `akun.txt` (hybrid Username/Password + kredensial)
/// maupun bundle `.json` portabel standar — langsung mengenkripsi ulang
/// kredensial untuk PC ini tanpa perlu membuka browser.
pub fn import_accounts_from_file(file: &std::path::Path) -> AResult<ImportSummary> {
    if !file.exists() {
        return Err(AppError::new(format!("File tidak ditemukan: {}", file.display())));
    }
    let raw = std::fs::read_to_string(file)?;
    let json_str = extract_bundle_json_from_text(&raw).ok_or_else(|| {
        AppError::new(
            "File tidak berisi data kredensial ZCode Rotator (pastikan memilih file hasil tombol Simpan).",
        )
    })?;
    let doc: Value = serde_json::from_str(json_str)
        .map_err(|_| AppError::new("Format kredensial di dalam file tidak valid atau rusak."))?;
    if doc.get("format").and_then(|v| v.as_str()) != Some(BUNDLE_FORMAT) {
        return Err(AppError::new(
            "Ini bukan file kredensial ZCode Rotator (format tidak dikenali).",
        ));
    }
    let mut inner = doc.clone();
    if doc.get("protected").and_then(|v| v.as_bool()) == Some(true) {
        let payload = doc.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let kdf = doc.get("kdf");
        let p = logging::prompt("Password file export: ");
        let pass_in = (!p.is_empty()).then_some(p);
        let text = crypt::bundle_open(payload, kdf, pass_in.as_deref()).map_err(|e| {
            AppError::new(if pass_in.is_none() {
                String::from("Import dibatalkan — file terproteksi password.")
            } else {
                e
            })
        })?;
        inner = serde_json::from_str(&text).map_err(|e| AppError::new(e.to_string()))?;
    }
    let incoming = inner
        .get("accounts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if incoming.is_empty() {
        return Err(AppError::new("File tidak berisi akun apa pun."));
    }

    let existing = store::list_account_names();
    let mut existing_fps: std::collections::HashSet<String> = std::collections::HashSet::new();
    for n in &existing {
        if let Ok(acc) = store::load_account(n) {
            if let Some(id) = store::account_identity(&acc.cred_obj) {
                existing_fps.insert(id.fingerprint);
            }
        }
    }

    let mut added = 0usize;
    let mut overwritten = 0usize;
    let mut dup = 0usize;
    let mut imported_names: Vec<String> = Vec::new();

    for a in &incoming {
        let Some(creds) = a.get("credentials").and_then(|v| v.as_object()) else { continue };
        let Some(name) = a.get("name").and_then(|v| v.as_str()) else { continue };
        let enc_keys: Vec<String> = a
            .get("encKeys")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_else(|| creds.keys().cloned().collect());
        let mut local_enc = Map::new();
        for (k, v) in creds {
            if enc_keys.contains(k) {
                if let Value::String(s) = v {
                    local_enc.insert(k.clone(), Value::String(crypt::encrypt_value(s)));
                    continue;
                }
            }
            local_enc.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&local_enc);
        if let Some(id) = &id {
            if existing_fps.contains(&id.fingerprint) {
                dup += 1;
                outln(&format!(
                    "[i] \"{}\" ({}) sudah ada di daftar — dilewati.",
                    name,
                    store::display_name(Some(id), "?")
                ));
                continue;
            }
        }
        let mut extra = Map::new();
        if let Some(ca) = a.get("capturedAt").and_then(|v| v.as_str()) {
            extra.insert(String::from("capturedAt"), Value::String(ca.to_string()));
        }
        if let Some(em) = a.get("email").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            extra.insert(String::from("email"), Value::String(em.to_string()));
        }
        if let Some(pw) = a.get("zaiPassword").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            extra.insert(String::from("zaiPassword"), Value::String(pw.to_string()));
        }
        if let Some(tm) = a.get("tmailMailbox") {
            extra.insert(String::from("tmailMailbox"), tm.clone());
        }
        if let Some(dp) = a.get("deviceProfile") {
            extra.insert(String::from("deviceProfile"), dp.clone());
        }
        if let Some(cb) = a.get("createdBy") {
            extra.insert(String::from("createdBy"), cb.clone());
        }
        if let Some(lb) = a.get("lastBalance") {
            extra.insert(String::from("lastBalance"), lb.clone());
        }
        if let Some(lba) = a.get("lastBalanceAt") {
            extra.insert(String::from("lastBalanceAt"), lba.clone());
        }
        if let Some(tok_plain) = a
            .get("chatSessionTokenPlain")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Some(enc_tok) = store::encrypt_chat_session_token(tok_plain) {
                extra.insert(String::from(store::CHAT_TOKEN_META_KEY), enc_tok);
            }
        }
        extra.insert(String::from("importedAt"), Value::String(logging::ts()));
        extra.insert(String::from("source"), Value::String(String::from("import")));

        let meta = store::save_account(
            name,
            &serde_json::to_string_pretty(&Value::Object(local_enc))?,
            Some(extra),
        )?;
        let meta_name = meta.get("name").and_then(|v| v.as_str()).unwrap_or(name).to_string();
        if let Some(id) = &id {
            existing_fps.insert(id.fingerprint.clone());
        }
        imported_names.push(meta_name.clone());
        if existing.contains(&meta_name) {
            overwritten += 1;
        } else {
            added += 1;
        }
        let disp = a
            .get("email")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| meta.get("displayName").and_then(|v| v.as_str()))
            .unwrap_or(&meta_name);
        outln(&format!("[OK] Akun di-import & siap dipakai: {}", disp));
    }

    if imported_names.is_empty() && dup == 0 {
        return Err(AppError::new("Tidak ada akun yang bisa di-import dari file ini."));
    }
    Ok(ImportSummary {
        added,
        overwritten,
        dup,
        imported_names,
    })
}

fn default_bundle_path() -> PathBuf {
    let stamp = &logging::ts().replace([':', '.'], "-")[..16];
    cfg::app_dir().join(format!("zcode-rotator-akun-{}.json", stamp))
}

pub fn cmd_export(rest: &[String]) -> AResult<()> {
    let mut outfile: Option<String> = None;
    let mut pass: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--password" {
            pass = rest.get(i + 1).cloned();
            i += 1;
        } else if !rest[i].starts_with("--") {
            outfile = Some(rest[i].clone());
        }
        i += 1;
    }
    let names = store::list_account_names();
    if names.is_empty() {
        return Err(AppError::new("Belum ada akun tersimpan — tidak ada yang bisa di-export."));
    }

    let mut accounts: Vec<Value> = Vec::new();
    let mut skipped = 0usize;
    for n in &names {
        let Ok(acc) = store::load_account(n) else {
            skipped += 1;
            continue;
        };
        let (ok, _) = crypt::verify_snapshot_local(&acc.cred_obj);
        if !ok {
            skipped += 1;
            outln(&format!(
                "[!] Lewati \"{}\" — snapshot ini dibuat di PC lain (tidak bisa didekrip di sini).",
                n
            ));
            continue;
        }
        let mut enc_keys: Vec<Value> = Vec::new();
        let mut plain = Map::new();
        for (k, v) in &acc.cred_obj {
            if let Value::String(s) = v {
                if crypt::is_encrypted_cred(s) {
                    enc_keys.push(Value::String(k.clone()));
                    plain.insert(k.clone(), Value::String(crypt::decrypt_value(s).unwrap_or_default()));
                    continue;
                }
            }
            plain.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&acc.cred_obj);
        accounts.push(json!({
            "name": acc.name,
            "displayName": acc.meta.get("displayName").and_then(|v| v.as_str()).map(|s| s.to_string())
                .unwrap_or_else(|| store::display_name(id.as_ref(), &acc.name)),
            "email": id.as_ref().and_then(|i| i.info.get("email")).and_then(|v| v.as_str()).map(|s| s.to_string()),
            "capturedAt": acc.meta.get("capturedAt").and_then(|v| v.as_str()).map(|s| s.to_string()),
            "encKeys": enc_keys,
            "credentials": Value::Object(plain)
        }));
    }
    if accounts.is_empty() {
        return Err(AppError::new("Tidak ada akun yang bisa di-export (semua snapshot bukan buatan PC ini)."));
    }

    let username = cfg::username();
    let bundle = json!({
        "format": BUNDLE_FORMAT,
        "version": 1,
        "createdAt": logging::ts(),
        "sourceMachine": {
            "username": username,
            "homedir": cfg::home(),
            "platform": net::platform_str()
        },
        "accounts": accounts
    });
    let sealed = crypt::bundle_seal(
        &serde_json::to_string_pretty(&bundle)?,
        pass.as_deref().filter(|p| !p.is_empty()),
    );
    let out_doc = if sealed.protected {
        json!({
            "format": BUNDLE_FORMAT,
            "version": 1,
            "protected": true,
            "kdf": sealed.kdf,
            "data": sealed.payload
        })
    } else {
        let mut o = bundle.as_object().cloned().unwrap_or_default();
        o.insert(String::from("protected"), Value::Bool(false));
        Value::Object(o)
    };
    let outfile = outfile.map(PathBuf::from).unwrap_or_else(default_bundle_path);
    store::atomic_write(&outfile, &serde_json::to_string_pretty(&out_doc)?)?;

    outln(&format!("[OK] {} akun di-export ke:", accounts.len()));
    outln(&format!("     {}", outfile.display()));
    if skipped > 0 {
        outln(&format!("     ({} akun dilewati — snapshot-nya bukan buatan PC ini)", skipped));
    }
    if sealed.protected {
        outln("[OK] File diproteksi password — import nanti wajib memasukkan password yang sama.");
    } else {
        outln("[!] PERHATIAN: file ini berisi token akun TANPA proteksi password. Siapa pun");
        outln("     yang memegang file ini bisa memakai akun Anda. Jangan disebar, dan hapus");
        outln("     setelah berhasil di-import. Untuk proteksi: zr export --password <password>");
    }
    outln("");
    outln("[i] Di PC/laptop baru: salin folder tool ini + file di atas ke PC baru");
    outln("    (ZCode harus sudah ter-install di sana), lalu jalankan: zr import <file>");
    outln("    ZCode langsung login dengan akun Anda — tanpa captcha, tanpa login ulang.");
    Ok(())
}

pub async fn cmd_import(rest: &[String]) -> AResult<()> {
    let mut file_arg: Option<String> = None;
    let mut pass: Option<String> = None;
    let mut switch_arg: Option<Value> = None; // string nama atau Bool(true)
    let mut no_restart = false;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "--password" {
            pass = rest.get(i + 1).cloned();
            i += 1;
        } else if a == "--switch" {
            match rest.get(i + 1) {
                Some(nxt) if !nxt.starts_with("--") => {
                    switch_arg = Some(Value::String(nxt.clone()));
                    i += 1;
                }
                _ => switch_arg = Some(Value::Bool(true)), // aktifkan akun pertama hasil import
            }
        } else if a == "--no-restart" {
            no_restart = true;
        } else if !a.starts_with("--") {
            file_arg = Some(a.clone());
        }
        i += 1;
    }

    // file tidak ditulis? cari bundle terbaru di folder tool ini
    let mut file: Option<PathBuf> = file_arg.clone().map(PathBuf::from);
    if file.is_none() {
        let mut cands: Vec<String> = std::fs::read_dir(cfg::app_dir())
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let n = e.file_name().to_string_lossy().to_string();
                        if n.starts_with("zcode-rotator-akun-") && n.ends_with(".json") {
                            Some(n)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        cands.sort();
        cands.reverse();
        if let Some(c) = cands.first() {
            file = Some(cfg::app_dir().join(c));
        }
    }
    let Some(file) = file else {
        return Err(AppError::new(
            "File bundle tidak ditemukan di folder ini. Jalankan Export dulu di PC lama, salin file-nya ke sini, lalu: zr import <file>",
        ));
    };
    if !file.exists() {
        return Err(AppError::new(format!("File tidak ditemukan: {}", file.display())));
    }

    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&file)?).map_err(|e| AppError::new(e.to_string()))?;
    if doc.get("format").and_then(|v| v.as_str()) != Some(BUNDLE_FORMAT) {
        return Err(AppError::new("Ini bukan file export ZCode Rotator (format tidak dikenali)."));
    }
    let mut inner = doc.clone();
    if doc.get("protected").and_then(|v| v.as_bool()) == Some(true) {
        let payload = doc.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let kdf = doc.get("kdf");
        let pass_in = pass.clone().or_else(|| {
            let p = logging::prompt("    Password file: ");
            (!p.is_empty()).then_some(p)
        });
        let text = crypt::bundle_open(payload, kdf, pass_in.as_deref()).map_err(|e| {
            AppError::new(if pass_in.is_none() {
                String::from("File terproteksi password — ulangi dengan --password <password>, atau lewat: zr import <file>.")
            } else {
                e
            })
        })?;
        inner = serde_json::from_str(&text).map_err(|e| AppError::new(e.to_string()))?;
    }
    let incoming = inner.get("accounts").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if incoming.is_empty() {
        return Err(AppError::new("Bundle tidak berisi akun."));
    }

    let existing = store::list_account_names();
    let mut existing_fps: std::collections::HashSet<String> = std::collections::HashSet::new();
    for n in &existing {
        if let Ok(acc) = store::load_account(n) {
            if let Some(id) = store::account_identity(&acc.cred_obj) {
                existing_fps.insert(id.fingerprint);
            }
        }
    }

    let mut added = 0usize;
    let mut overwritten = 0usize;
    let mut dup = 0usize;
    let mut imported_names: Vec<String> = Vec::new();
    for a in &incoming {
        let Some(creds) = a.get("credentials").and_then(|v| v.as_object()) else { continue };
        let Some(name) = a.get("name").and_then(|v| v.as_str()) else { continue };
        let enc_keys: Vec<String> = a
            .get("encKeys")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_else(|| creds.keys().cloned().collect());
        let mut local_enc = Map::new();
        for (k, v) in creds {
            if enc_keys.contains(k) {
                if let Value::String(s) = v {
                    local_enc.insert(k.clone(), Value::String(crypt::encrypt_value(s)));
                    continue;
                }
            }
            local_enc.insert(k.clone(), v.clone());
        }
        let id = store::account_identity(&local_enc);
        if let Some(id) = &id {
            if existing_fps.contains(&id.fingerprint) {
                dup += 1;
                outln(&format!(
                    "[i] \"{}\" ({}) sudah ada di PC ini — dilewati.",
                    name,
                    store::display_name(Some(id), "?")
                ));
                continue;
            }
        }
        let mut extra = Map::new();
        if let Some(ca) = a.get("capturedAt").and_then(|v| v.as_str()) {
            extra.insert(String::from("capturedAt"), Value::String(ca.to_string()));
        }
        extra.insert(String::from("importedAt"), Value::String(logging::ts()));
        extra.insert(String::from("source"), Value::String(String::from("import")));
        let meta = store::save_account(name, &serde_json::to_string_pretty(&Value::Object(local_enc))?, Some(extra))?;
        let meta_name = meta.get("name").and_then(|v| v.as_str()).unwrap_or(name).to_string();
        if let Some(id) = &id {
            existing_fps.insert(id.fingerprint.clone());
        }
        imported_names.push(meta_name.clone());
        if existing.contains(&meta_name) {
            overwritten += 1;
        } else {
            added += 1;
        }
        outln(&format!(
            "[OK] Akun di-import: \"{}\" ({})",
            meta_name,
            meta.get("displayName").and_then(|v| v.as_str()).unwrap_or("")
        ));
    }
    if imported_names.is_empty() && dup == 0 {
        return Err(AppError::new("Tidak ada akun yang bisa di-import dari bundle ini."));
    }

    let mut summary = format!("[OK] Import selesai: {} akun baru", added);
    if overwritten > 0 {
        summary.push_str(&format!(", {} diperbarui", overwritten));
    }
    if dup > 0 {
        summary.push_str(&format!(", {} sudah ada sebelumnya", dup));
    }
    summary.push('.');
    outln(&summary);

    // aktifkan: --switch <nama> / --switch (akun pertama); PC kosong -> otomatis aktifkan
    let mut target: Option<String> = None;
    match &switch_arg {
        Some(Value::String(s)) => target = Some(s.clone()),
        Some(Value::Bool(true)) => target = imported_names.first().cloned(),
        _ => {
            if existing.is_empty() && !imported_names.is_empty() {
                target = imported_names.first().cloned();
            }
        }
    }

    if let Some(target) = target {
        if !imported_names.contains(&target) {
            return Err(AppError::new(format!(
                "Akun \"{}\" tidak ada dalam bundle ini. Pilihan: {}",
                target,
                imported_names.join(", ")
            )));
        }
        outln(&format!(
            "[i] Mengaktifkan \"{}\"{} ...",
            target,
            if no_restart { "" } else { " + tutup-buka ZCode" }
        ));
        let mode = if no_restart { zproc::SwitchMode::Hot } else { zproc::SwitchMode::Restart };
        let aktif = zproc::perform_switch(&target, mode, true).await?;
        if aktif {
            outln(&format!("[OK] ZCode sekarang memakai akun \"{}\".", target));
        } else {
            outln(&format!(
                "[OK] Credentials akun \"{}\" sudah aktif di file -- ZCode akan memakainya saat dibuka.",
                target
            ));
        }
    } else if !imported_names.is_empty() {
        outln(&format!(
            "[i] Aktifkan lewat menu [1] atau: zr switch {}",
            imported_names[0]
        ));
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
