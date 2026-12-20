// zproc/switch.rs — Ganti akun (WriteOnly/Hot/Restart), verifikasi pasca-restart & model switch
use super::*;

// ---------- ganti akun (performSwitch) ----------

/// Tulis credentials.json dari snapshot akun target. Dipakai dua kali saat
/// switch dengan restart: sebelum ZCode ditutup (jaga-jaga app menimpa balik)
/// dan sekali lagi SETELAH ZCode pasti mati (tulisan final yang tak bisa
/// ditimpa siapa pun).
pub(super) fn write_switch_files(acc: &store::Account) {
    let jwt = crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if !jwt.is_empty() {
        crate::hosthook::tulis_active_token(&acc.name, &jwt);
    }
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    if let Some(parent) = cred_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = store::atomic_write(&cred_path, &acc.raw);
    bootstrap_app_state(cred_path.parent().unwrap_or(std::path::Path::new(".")));
}

/// Lengkapi file state aplikasi yang HILANG di PC/laptop baru supaya UI langsung
/// mengenali akun yang ditulis (temuan REA atas app.asar: chip akun kiri-bawah
/// menampilkan "Connect" bila restoreCachedSession gagal — salah satunya karena
/// providerFamilyDomain/connectionSelections belum ada dan migrasi bawaan
/// aplikasi tidak ada di versi lama). Hanya mengisi nilai yang tidak ada —
/// tidak pernah menimpa pilihan pengguna.
pub(super) fn bootstrap_app_state(v2_dir: &Path) {
    // 1) provider_config.json: providerOrder minimal berisi "zai"
    let pc_path = v2_dir.join("provider_config.json");
    let pc_needs_fix = (|| -> bool {
        match std::fs::read_to_string(&pc_path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => {
                    let has_zai = v
                        .get("config")
                        .and_then(|c| c.get("providerOrder"))
                        .and_then(|o| o.as_array())
                        .map(|a| a.iter().any(|x| x.as_str() == Some("zai")))
                        .unwrap_or(false);
                    !has_zai
                }
                Err(_) => false, // korup -> biarkan aplikasi yang pulihkan
            },
            Err(_) => true, // tidak ada -> buat
        }
    })();
    if pc_needs_fix {
        let doc = serde_json::json!({
            "schemaVersion": 1,
            "config": {
                "providerOrder": ["zai"],
                "providerConfigRules": { "providerRules": [] },
                "modelConfigRules": {
                    "providerModelRules": [],
                    "manualProviderModelRules": []
                }
            }
        });
        let _ = store::atomic_write(&pc_path, &serde_json::to_string_pretty(&doc).unwrap_or_default());
        log_info_quiet("provider_config.json dilengkapi (providerOrder zai) — state PC/laptop baru.");
    }

    // 2) setting.json: providerFamilyDomain + providerFamilyConnectionSelections
    let st_path = v2_dir.join("setting.json");
    let mut obj: Map<String, Value> = match std::fs::read_to_string(&st_path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        Err(_) => Map::new(),
    };
    let mut changed = false;
    if !obj.contains_key("providerFamilyDomain") {
        obj.insert(String::from("providerFamilyDomain"), Value::String(String::from("zai")));
        changed = true;
    }
    if !obj.contains_key("providerFamilyDomainMigrated") {
        obj.insert(String::from("providerFamilyDomainMigrated"), Value::Bool(true));
        changed = true;
    }
    if !obj.contains_key("providerFamilyConnectionSelections") {
        obj.insert(
            String::from("providerFamilyConnectionSelections"),
            serde_json::json!({ "zai": { "kind": "individual-coding-plan" } }),
        );
        changed = true;
    }
    if changed {
        let doc = Value::Object(obj);
        let _ = store::atomic_write(&st_path, &serde_json::to_string_pretty(&doc).unwrap_or_default());
        log_info_quiet("setting.json dilengkapi (providerFamilyDomain/ConnectionSelections) — state PC/laptop baru.");
    }
}

// ---------- verifikasi pasca-restart (temuan REA: app.asar mencatat hasil
// restore sesi OAuth di log aplikasi; kita bisa TAHU kenapa UI masih Connect) ----------

/// Rekam ukuran file log terbaru sebelum ZCode dinyalakan ulang; dipakai untuk
/// membaca HANYA baris baru milik sesi startup yang barusan.
fn snapshot_log_sizes() -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for f in crate::taillog::list_log_files() {
        if let Ok(st) = std::fs::metadata(&f) {
            out.push((f, st.len()));
        }
    }
    out
}

/// Baca tambahan file log sejak ukuran terekam; file yang BARU muncul setelah
/// snapshot (rotasi tanggal) dibaca dari nol.
fn read_log_growth(snapshot: &[(PathBuf, u64)]) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut lines = Vec::new();
    for f in crate::taillog::list_log_files() {
        let prev = snapshot
            .iter()
            .find(|(p, _)| p == &f)
            .map(|(_, s)| *s)
            .unwrap_or(0);
        let Ok(st) = std::fs::metadata(&f) else { continue };
        let size = st.len();
        let start = if size >= prev { prev } else { 0 };
        if size == start {
            continue;
        }
        let Ok(mut fh) = std::fs::File::open(f) else { continue };
        if fh.seek(SeekFrom::Start(start)).is_err() {
            continue;
        }
        let len = (size - start).min(4 * 1024 * 1024) as usize;
        let mut buf = vec![0u8; len];
        if fh.read(&mut buf).is_err() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        for line in crate::taillog::split_lines(&text) {
            if !line.trim().is_empty() {
                lines.push(line.to_string());
            }
        }
    }
    lines
}

/// Nama tampilan akun dari user_id (uuid user_info) — untuk mencocokkan akun
/// yang benar-benar dimuat aplikasi dengan akun target switch.
fn account_name_by_user_id(user_id: &str, hint: Option<&store::Account>) -> Option<String> {
    if user_id.is_empty() {
        return None;
    }
    if let Some(acc) = hint {
        if let Some(id) = store::account_identity(&acc.cred_obj) {
            let uid = id
                .info
                .get("user_id")
                .or_else(|| id.info.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if uid == user_id {
                return Some(acc.name.clone());
            }
        }
    }
    for n in store::list_account_names() {
        if let Ok(acc) = store::load_account(&n) {
            if let Some(id) = store::account_identity(&acc.cred_obj) {
                let uid = id
                    .info
                    .get("user_id")
                    .or_else(|| id.info.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if uid == user_id {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn can_restore_cached_session_cleanly(acc: &store::Account) -> bool {
    if !is_zcode_running() || !ensure_target_credentials(acc) {
        return false;
    }
    let (ok, _) = crate::crypt::verify_snapshot_local(&acc.cred_obj);
    if !ok {
        return false;
    }
    let ap = crate::net::decrypt_field(&acc.cred_obj, "oauth:active_provider");
    if ap != "zai" {
        return false;
    }
    if store::account_identity(&acc.cred_obj).is_none() {
        return false;
    }
    if store::credentials_access_has_exp(&acc.raw) {
        return false;
    }
    !crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken").is_empty()
}

fn parse_oauth_log_verdict(acc: &store::Account, snapshot: &[(PathBuf, u64)]) -> Option<Result<String, String>> {
    let lines = read_log_growth(snapshot);
    let mut oauth_lines: Vec<&String> = lines.iter().filter(|l| l.contains("oauthService")).collect();
    if oauth_lines.is_empty() {
        return None;
    }
    oauth_lines.reverse(); // terbaru dulu
    let joined = oauth_lines
        .iter()
        .map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(rest) = joined.split("restoreCachedSession restored:").nth(1) {
        let id = rest
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .to_string();
        let loaded = account_name_by_user_id(&id, Some(acc));
        return Some(match loaded {
            Some(name) if name == acc.name => Ok(name),
            Some(name) => Err(format!(
                "ZCode memuat akun \"{}\", bukan \"{}\" — credentials.json tertimpa aplikasi. Ulangi switch.",
                name, acc.name
            )),
            None => Ok(id),
        });
    }
    if joined.contains("clearCorruptOAuthSession") || joined.contains("decrypt failed") {
        return Some(Err(String::from(
            "kredensial tidak bisa didekrip di PC ini (snapshot bukan buatan PC ini) — pindahkan lewat: Export di PC lama -> Import di PC ini",
        )));
    }
    if joined.contains("no active provider") {
        return Some(Err(String::from(
            "oauth:active_provider hilang dari credentials.json — ulangi switch akun ini",
        )));
    }
    if joined.contains("missing cached user profile") {
        return Some(Err(String::from(
            "profil pengguna (oauth:zai:user_info) tidak valid — tambahkan ulang akun (menu [2])",
        )));
    }
    if joined.contains("login JWT expired") {
        return Some(Err(String::from(
            "token sesi kedaluwarsa — login ulang akun ini (menu [2])",
        )));
    }
    if joined.contains("missing zcodejwttoken") {
        return Some(Err(String::from(
            "credentials.json kehilangan zcodejwttoken — ulangi switch akun ini",
        )));
    }
    if joined.contains("signed-out") {
        return Some(Err(String::from(
            "aplikasi menganggap sesi tidak ada — cek zr diag",
        )));
    }
    None
}

/// Setelah ZCode menyala, tunggu sebentar lalu cari jejak restore OAuth di
/// TAMBAHAN log aplikasi. Hasil: Ok(nama_akun) | Gagal(pesan) | Netral(pesan).
/// Pola log berasal dari app.asar 3.15.x ([oauthService] restoreCachedSession).
async fn verify_switch_startup(acc: &store::Account, snapshot: &[(PathBuf, u64)]) -> Result<String, String> {
    // Cek cepat (hingga 150ms): bila log sudah tertulis, pakai langsung.
    let fast_deadline = logging::now_ms() + 150;
    loop {
        if let Some(v) = parse_oauth_log_verdict(acc, snapshot) {
            return v;
        }
        if logging::now_ms() >= fast_deadline {
            break;
        }
        sleep_ms(30).await;
    }
    // Bila ZCode sudah berjalan dan seluruh prasyarat restoreCachedSession
    // pada credentials.json di disk terpenuhi penuh, tidak perlu menahan
    // terminal 5 detik menunggu cold-boot Electron menulis log: kembalikan
    // segera dan pantau log di latar belakang.
    if can_restore_cached_session_cleanly(acc) {
        let acc_bg = acc.clone();
        let snap_bg = snapshot.to_vec();
        tokio::spawn(async move {
            let bg_deadline = logging::now_ms() + 15_000;
            while logging::now_ms() < bg_deadline {
                if let Some(v) = parse_oauth_log_verdict(&acc_bg, &snap_bg) {
                    if let Err(reason) = v {
                        log_warn(&format!(
                            "Verifikasi latar: ZCode belum menerima sesi \"{}\": {}",
                            acc_bg.name, reason
                        ));
                    }
                    break;
                }
                sleep_ms(250).await;
            }
        });
        return Ok(acc.name.clone());
    }
    let deadline = logging::now_ms() + 15_000;
    loop {
        if let Some(v) = parse_oauth_log_verdict(acc, snapshot) {
            return v;
        }
        if logging::now_ms() >= deadline {
            return Err(String::from(
                "tidak ada jejak restore OAuth baru di log aplikasi — ZCode mungkin tidak berhasil ditutup/dinyalakan ulang, belum selesai boot, atau versi log berbeda. Bila UI masih Connect, jalankan: zr diag",
            ));
        }
        sleep_ms(120).await;
    }
}

pub(super) fn stamp_switch_state(target: &str, manual: bool) {
    let mut st = store::load_state();
    let obj = store::state_obj_mut(&mut st);
    obj.insert(String::from("currentAccount"), serde_json::Value::String(target.to_string()));
    obj.insert(String::from("lastSwitchAt"), serde_json::Value::String(logging::ts()));
    if manual {
        // masa jaga pilihan manual: daemon tidak boleh mengganti balik
        let hold = logging::now_ms() + (cfg::cfg().manual_hold_min * 60_000.0) as i64;
        let iso = chrono::DateTime::from_timestamp_millis(hold)
            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .unwrap_or_default();
        obj.insert(String::from("manualHoldUntil"), serde_json::Value::String(iso));
    }
    store::save_state(&st);
}

/// Apakah tool ini dijalankan dari terminal DI DALAM aplikasi ZCode?
/// Diketahui dari rantai proses: bila leluhur kita ada yang bernama
/// ZCode.exe, membunuh ZCode berarti ikut mematikan tool ini.
pub fn is_inside_zcode() -> bool {
    #[cfg(windows)]
    {
        use std::collections::HashMap;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut tree: HashMap<u32, (String, u32)> = HashMap::new();
        unsafe {
            let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                Ok(h) => h,
                Err(_) => return false,
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    tree.insert(entry.th32ProcessID, (name, entry.th32ParentProcessID));
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        let mut cur = std::process::id();
        for _ in 0..10 {
            let Some((name, parent)) = tree.get(&cur) else { break };
            if name.eq_ignore_ascii_case("ZCode.exe") {
                return true;
            }
            if *parent == 0 || *parent == cur {
                break;
            }
            cur = *parent;
        }
        false
    }
    #[cfg(target_os = "linux")]
    {
        let resolved = resolve_zcode_exe();
        let target_canon = std::fs::canonicalize(&resolved).ok();
        let mut cur = std::process::id();
        for _ in 0..16 {
            let Some((_, ppid)) = proc_stat_state_and_ppid(cur) else { break };
            if ppid <= 1 || ppid == cur {
                break;
            }
            if is_zcode_proc(ppid, target_canon.as_deref()) {
                return true;
            }
            cur = ppid;
        }
        false
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        false
    }
}

fn spawn_switch_restart_helper(target: &str) {
    let self_exe = cfg::exe_path();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new(&self_exe)
            .args(["__switch-restart", target])
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(&self_exe);
        c.args(["__switch-restart", target])
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                c.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        let _ = c.spawn();
    }
}

/// Perintah tersembunyi (dipanggil detached oleh perform_switch): tool berjalan
/// dari terminal di dalam ZCode, jadi membunuh ZCode dari proses tool akan ikut
/// mematikan tool + terminalnya. Helper ini lepas dari pohon proses itu:
/// tunggu induk keluar -> tutup ZCode -> tulis ulang credentials (app pasti
/// mati, tak bisa menimpa) -> nyalakan dengan akun baru.
pub async fn cmd_switch_restart(args: &[String]) {
    let Some(target) = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    sleep_ms(1200).await;
    set_restarting(true);
    let snap = snapshot_log_sizes();
    close_zcode_fully().await;
    if let Ok(acc) = store::load_account(&target) {
        write_switch_files(&acc);
    }
    let up = start_zcode_verified().await;
    set_restarting(false);
    if !up {
        log_error("Helper gagal menyalakan ulang ZCode -- buka manual. Credentials akun baru sudah aktif di file.");
        return;
    }
    if let Ok(acc) = store::load_account(&target) {
        match verify_switch_startup(&acc, &snap).await {
            Ok(loaded) if loaded == acc.name => {
                log_info_quiet(&format!("Verifikasi: ZCode memuat akun \"{}\" (log aplikasi).", acc.name))
            }
            Ok(other) => log_warn(&format!(
                "Verifikasi: ZCode memuat sesi user {} (bukan snapshot \"{}\") — credentials tertimpa aplikasi?",
                other, acc.name
            )),
            Err(reason) => log_warn(&format!("Verifikasi: ZCode belum menerima sesi \"{}\": {}", acc.name, reason)),
        }
    }
    // helper berjalan lepas dari console — penyegaran kuota tetap dijalankan
    // (senyap) supaya bar kuota tidak menampilkan akun lama
    segarkan_kuota_setelah_nyala(false).await;
}

/// Pastikan credentials.json benar-benar memuat sesi akun target. Aplikasi
/// yang sedang berjalan bisa menimpanya balik dengan sesi memorinya di
/// antara penulisan tool dan pembacaan restore — bila isinya bukan target,
/// tulis ulang dari snapshot.
fn ensure_target_credentials(acc: &store::Account) -> bool {
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    let live = std::fs::read_to_string(&cred_path).ok();
    let sama = live
        .as_deref()
        .and_then(|raw| store::parse_credentials(raw).ok())
        .and_then(|o| store::account_identity(&o))
        .zip(store::account_identity(&acc.cred_obj))
        .is_some_and(|(a, b)| a.fingerprint == b.fingerprint);
    if sama {
        return true;
    }
    if let Some(parent) = cred_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    store::atomic_write(&cred_path, &acc.raw).is_ok()
}

/// Seed panel kuota: data kuota AKTIF dalam bentuk peta model -> {remaining,
/// number, reset(ms)} (JSON) — ditarik langsung dari API billing memakai JWT +
/// deviceMid akun yang baru aktif. None bila gagal / tanpa plan.
async fn seed_panel_aktif() -> Option<String> {
    let (nama, _) = store::detect_active_account()?;
    let acc = store::load_account(&nama).ok()?;
    let jwt = crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return None;
    }
    let mid = crate::device::ensure_for_account(&nama, &acc.meta).device_mid;
    let (status, raw) = crate::net::fetch_account_balance_raw_with_mid_cached(&jwt, &mid, 90_000).await;
    if status != 200 {
        return None;
    }
    let seeds = hotsw::seeds_from_balance(&raw?);
    if seeds.is_empty() {
        return None;
    }
    serde_json::to_string(&seeds).ok()
}

async fn segarkan_kuota_ui_with_seed(port: u16, _manual: bool, seed_opt: Option<String>) {
    let sj = match seed_opt {
        Some(s) => Some(s),
        None => seed_panel_aktif().await,
    };
    if let Some(sj) = sj {
        match hotsw::seed_and_patch_quota(port, &sj).await {
            Some((cache, state)) if cache > 0 || state > 0 => {
                log_info_quiet(&format!(
                    "Panel kuota disegarkan di tempat: cache={} state={} data akun baru -- tanpa memuat ulang layar.",
                    cache, state
                ));
                return;
            }
            _ => {}
        }
    }
    let _ = hotsw::refresh_usage_widgets(port).await;
    let _dihapus = hotsw::clear_usage_entitlement_cache(port).await.unwrap_or(0);
}

async fn segarkan_kuota_ui(port: u16, manual: bool) {
    segarkan_kuota_ui_with_seed(port, manual, None).await;
}

/// Perintah tersembunyi `zr __js <file>`: jalankan JS arbitrer di renderer UI
/// ZCode via kanal debugging — alat recon/pengembangan (hasil dicetak mentah,
/// dan ditulis ke file ZR_DIAG_OUT bila diisi karena stdout GUI-subsystem
/// tidak selalu sampai ke pipe terminal).
pub async fn cmd_js_eval(path: &str) {
    let expr = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            logging::out_raw(&format!("[js] gagal baca {}: {}\n", path, e));
            return;
        }
    };
    let Some(port) = hotsw::discover_debug_port().await else {
        logging::out_raw(&String::from(
            "[js] kanal debugging ZCode tidak ditemukan (ZCode mati / dinyalakan bukan oleh tool).\n",
        ));
        return;
    };
    let hasil = match hotsw::cdp_eval(port, &expr).await {
        Some(v) => v,
        None => String::from("[js] evaluate gagal / tanpa nilai."),
    };
    logging::out_raw(&format!("{}\n", hasil));
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, &hasil);
        }
    }
}

/// Perintah tersembunyi `zr __model <target>`: uji pindah model via dropdown
/// UI (recon/pengembangan) — hasil ditulis ke ZR_DIAG_OUT bila diisi.
pub async fn cmd_model_switch(target: &str) {
    let Some(port) = hotsw::discover_debug_port().await else {
        logging::out_raw(&String::from(
            "[model] kanal debugging ZCode tidak ditemukan.\n",
        ));
        return;
    };
    let ok = hotsw::ui_switch_model(port, target).await;
    let label = hotsw::ui_selected_model(port).await.unwrap_or_default();
    let hasil = format!("[model] target={} ok={} label={}", target, ok, label);
    logging::out_raw(&format!("{}\n", hasil));
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, &hasil);
        }
    }
}

/// GANTI MODEL MANUAL (menu [2] setelah ganti akun): pindahkan model chat
/// ZCode yang sedang hidup ke `target` ("GLM-5.4" / "GLM-5.3-Flash") lewat
/// dropdown model UI — jalur resmi aplikasi (store + RPC session/setModel
/// dijalankan ZCode sendiri, pilihan tersimpan sebagai model terakhir
/// workspace), jadi percakapan dan layar lain tidak terganggu.
pub async fn switch_model_manual(target: &str) {
    outln(&format!("    [i] Memilih model {} di ZCode ...", target));
    let Some(port) = hotsw::discover_debug_port().await else {
        outln("    [!] Kanal debugging ZCode tidak ditemukan — ZCode mati atau");
        outln("        dinyalakan bukan oleh tool ini; model belum diganti.");
        return;
    };
    if hotsw::ui_switch_model(port, target).await {
        let label = hotsw::ui_selected_model(port).await.unwrap_or_else(|| target.to_string());
        outln(&format!("    [OK] Model aktif sekarang: {}", label));
    } else {
        let label = hotsw::ui_selected_model(port).await.unwrap_or_default();
        outln(&format!(
            "    [!] Belum berhasil memilih {} (model tetap: {}).",
            target,
            if label.is_empty() { "-" } else { &label }
        ));
        outln("        Pastikan ada percakapan terbuka di ZCode, lalu ulangi.");
    }
}

/// Perintah tersembunyi `zr __kuota-segar`: jalankan SELURUH alur penyegaran
/// panel kuota SEKARANG terhadap ZCode yang sedang hidup (picu hook + timpa
/// cache dengan data API akun aktif + pasang pengamat pembuka panel) — tanpa
/// reload layar. Hasil juga ditulis ke file ZR_DIAG_OUT bila diisi.
pub async fn cmd_kuota_segar() {
    let Some(port) = hotsw::discover_debug_port().await else {
        let msg = String::from("[segar] kanal debugging ZCode tidak ditemukan (ZCode mati / dinyalakan bukan oleh tool).\n");
        logging::out_raw(&msg);
        if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
            if !p.trim().is_empty() {
                let _ = std::fs::write(&p, &msg);
            }
        }
        return;
    };
    let t0 = hotsw::usage_cache_newest_at(port).await.unwrap_or(0);
    segarkan_kuota_ui(port, false).await;
    let t1 = hotsw::usage_cache_newest_at(port).await.unwrap_or(0);
    let mut msg = format!(
        "[segar] selesai: cachedAt {} -> {} ({})\n",
        t0,
        t1,
        if t1 > t0 { "cache diperbarui" } else { "cache tidak berubah" }
    );
    if let Some(sj) = seed_panel_aktif().await {
        msg.push_str(&format!("[segar] data seed akun aktif: {}\n", sj));
    }
    logging::out_raw(&msg);
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, &msg);
        }
    }
}

/// Setelah ZCode dinyalakan (tutup-buka / cold start): beri jeda boot
/// menetap, lalu buang cache kuota + muat ulang UI supaya bar kuota
/// menampilkan akun baru sejak awal — tanpa ini boot men-paint snapshot
/// localStorage akun LAMA sebelum fetch baru selesai.
async fn segarkan_kuota_setelah_nyala(manual: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(6000);
    tokio::time::sleep(Duration::from_millis(600)).await;
    while tokio::time::Instant::now() < deadline {
        if let Some(port) = hotsw::discover_debug_port().await {
            segarkan_kuota_ui(port, manual).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn spawn_segarkan_kuota_setelah_nyala(manual: bool) {
    tokio::spawn(async move {
        segarkan_kuota_setelah_nyala(manual).await;
    });
}

/// Jalur ganti-langsung (temuan REA atas app.asar 3.15.3): credentials.json
/// dibaca host dari disk pada setiap panggilan, jadi begitu file ditulis semua
/// permintaan baru memakai akun baru. Identitas di layar diperbarui dengan
/// menyuntikkan profil baru ke state React renderer, lalu — supaya bar kuota
/// ("Today's balance") langsung mengikuti akun baru — cache entitlement
/// renderer dibuang dan layar dimuat ulang (percakapan dibuka kembali
/// otomatis oleh aplikasi). Bila aplikasi sedang mati, cukup nyalakan: akun
/// baru langsung terbaca saat boot (kuota tetap disegarkan setelahnya).
async fn hot_activate(acc: &store::Account, manual: bool) -> store::AResult<bool> {
    if !is_zcode_running() {
        if !cfg::cfg().keep_zcode_open {
            log_info_quiet("ZCode sedang tidak berjalan -- credentials akun baru sudah ditulis (tidak membuka ZCode otomatis).");
            return Ok(false);
        }
        let snap = if manual { Some(snapshot_log_sizes()) } else { None };
        log_info_quiet("ZCode tidak sedang berjalan -- menyalakan dengan akun baru ...");
        let up = start_and_wait_zcode().await;
        if up {
            log_info_quiet("ZCode menyala dengan akun baru.");
            if let Some(snap) = snap {
                report_switch_verdict(acc, snap).await;
            }
            segarkan_kuota_setelah_nyala(manual).await;
        } else {
            log_error("ZCode gagal menyala otomatis -- silakan buka manual. Credentials akun baru sudah aktif.");
        }
        return Ok(up);
    }
    let snap = if manual { Some(snapshot_log_sizes()) } else { None };
    let Some(port) = hotsw::discover_debug_port().await else {
        ensure_target_credentials(acc);
        // ZCode hidup tanpa kanal debugging (dinyalakan manual / oleh build lama):
        // sekali ini tool tutup-buka otomatis supaya akun benar-benar aktif di
        // layar. Setelah ini ZCode selalu dinyalakan tool dengan kanal debugging,
        // jadi pilihan [2] berikutnya berjalan tanpa tutup-buka. Daemon latar
        // belakang tidak ikut — penggunanya sengaja memilih tanpa-restart.
        if manual && cfg::cfg().hot_switch {
            outln("[i] Credentials akun baru sudah ditulis -- permintaan model & kuota berikutnya otomatis memakai akun ini.");
            outln("[i] ZCode sedang berjalan tanpa kanal ganti-langsung (dinyalakan bukan oleh tool).");
            outln("[i] Sekali ini ZCode ditutup-buka otomatis -- setelah itu pilihan [2] langsung aktif tanpa tutup-buka.");
            if is_inside_zcode() {
                spawn_switch_restart_helper(&acc.name);
                log_info_quiet("Terminal di dalam ZCode -- helper terpisah akan menutup-buka ZCode dengan akun baru.");
                return Ok(true);
            }
            set_restarting(true);
            close_zcode_fully().await;
            write_switch_files(&acc);
            let up = start_zcode_verified().await;
            set_restarting(false);
            if up {
                if let Some(s) = snap {
                    report_switch_verdict(acc, s).await;
                }
                segarkan_kuota_setelah_nyala(manual).await;
            } else {
                log_error("ZCode gagal menyala otomatis -- buka manual. Credentials akun baru sudah aktif di file.");
            }
            return Ok(up);
        }
        outln("[i] Credentials akun baru sudah ditulis -- permintaan model & kuota berikutnya otomatis memakai akun ini.");
        outln("[i] Layar ZCode belum bisa disegarkan otomatis: ZCode sedang berjalan tanpa kanal ganti-langsung (dinyalakan bukan oleh tool).");
        outln("[i] Pakai sekali pilihan [1] (tutup-buka) -- setelah itu pilihan [2] langsung aktif tanpa tutup-buka.");
        return Ok(false);
    };

    // ---- A) suntik profil baru + tambal chip TANPA memuat ulang (percakapan utuh) ----
    let debug_hot = std::env::var("ZR_DEBUG_HOT").as_deref() == Ok("1");
    let new_info = crate::net::decrypt_field(&acc.cred_obj, "oauth:zai:user_info");
    if debug_hot {
        eprintln!("[hot] user_info len={} port={}", new_info.len(), port);
    }
    if !new_info.is_empty() {
        // Nama tampilan pendek untuk chip — bentuk yang dipakai aplikasi
        // ("ushna" untuk username "ushna.jamal"; "cinndra454" tanpa titik).
        let display: String = (|| {
            let Ok(v) = serde_json::from_str::<Value>(&new_info) else {
                return String::new();
            };
            for k in ["displayName", "display_name", "name", "nickname"] {
                if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                    let s = s.trim();
                    if !s.is_empty() {
                        return s.to_string();
                    }
                }
            }
            if let Some(s) = v.get("username").and_then(|x| x.as_str()) {
                let s = s.trim();
                if !s.is_empty() {
                    return s.split('.').next().unwrap_or(s).to_string();
                }
            }
            if let Some(s) = v.get("email").and_then(|x| x.as_str()) {
                if let Some(local) = s.split('@').next() {
                    if !local.is_empty() {
                        return local.split('.').next().unwrap_or(local).to_string();
                    }
                }
            }
            String::new()
        })();
        let baru_username: String = (|| {
            let Ok(v) = serde_json::from_str::<Value>(&new_info) else { return String::new() };
            if let Some(s) = v.get("username").and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
            if let Some(s) = v.get("email").and_then(|x| x.as_str()) {
                if let Some(local) = s.split('@').next() {
                    if !local.is_empty() {
                        return local.to_string();
                    }
                }
            }
            String::new()
        })();

        // Jalur cepat (~15ms): suntik profil & tambal chip UI seketika tanpa
        // menunggu panggilan HTTP seed_panel_aktif(); penyegaran widget kuota
        // dijalankan di latar belakang (tokio::spawn) baik untuk manual maupun
        // rotasi otomatis.
        let fast_res = hotsw::fast_apply_account_ui(port, &new_info, &baru_username, &display).await;
        if let Some(fast) = fast_res {
            if debug_hot {
                eprintln!(
                    "[hot] fast: already={} hits={} patched={} lama={:?} kini={:?}",
                    fast.already_active, fast.hits, fast.patched, fast.label_lama, fast.label_kini
                );
            }
            if fast.already_active {
                log_info_quiet("Akun sudah aktif di layar -- tidak ada yang perlu diubah.");
                if manual {
                    outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
                }
                tokio::spawn(async move {
                    segarkan_kuota_ui(port, manual).await;
                });
                return Ok(true);
            }
            let chip_ok = !display.is_empty()
                && fast
                    .label_kini
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case(&display));
            let changed_ok = match (&fast.label_kini, &fast.label_lama) {
                (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
                (Some(a), None) => !a.is_empty(),
                _ => false,
            };
            if chip_ok || (fast.hits > 0 && changed_ok) {
                if fast.patched > 0 {
                    log_info_quiet("Tampilan akun ditambal di tempat -- widget kuota disegarkan di tempat ...");
                } else {
                    log_info_quiet("Profil akun disuntik ke UI -- widget kuota disegarkan di tempat ...");
                }
                if manual {
                    outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
                }
                tokio::spawn(async move {
                    segarkan_kuota_ui(port, manual).await;
                });
                return Ok(true);
            }
        }

        // Fallback bertahap bila UI sedang transien saat evaluasi cepat pertama
        let label_lama = hotsw::ui_login_trigger_label(port).await;
        if !display.is_empty() && label_lama.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(&display)) {
            log_info_quiet("Akun sudah aktif di layar -- tidak ada yang perlu diubah.");
            if manual {
                outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
            }
            segarkan_kuota_ui(port, manual).await;
            return Ok(true);
        }
        if !display.is_empty() {
            if let Some(lama) = label_lama.clone().filter(|l| !l.eq_ignore_ascii_case(&display)) {
                let patched = hotsw::patch_account_chip(port, &lama, &display).await.unwrap_or(0);
                let label_kini = hotsw::ui_login_trigger_label(port).await;
                if debug_hot {
                    eprintln!("[hot] tambal chip fallback: n={} label={:?}", patched, label_kini);
                }
                if label_kini.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(&display)) {
                    log_info_quiet("Tampilan akun ditambal di tempat -- widget kuota disegarkan di tempat ...");
                    if manual {
                        outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
                    }
                    segarkan_kuota_ui(port, manual).await;
                    return Ok(true);
                }
            }
        }
    }

    // id percakapan yang terbuka sekarang — hanya dibutuhkan bila jatuh ke
    // cadangan terakhir (reload layar)
    let before_ids = hotsw::ui_open_session_ids(port).await.unwrap_or_default();

    // ---- C) cadangan terakhir: segarkan seluruh layar; percakapan dibuka
    // kembali otomatis ----
    // percakapan yang terbuka: aplikasi membukanya kembali otomatis setelah
    // layar disegarkan (pane v4 dipulihkan dari layout tersimpan) — id-nya
    // sudah dicatat di atas (before_ids) untuk verifikasi pasca-reload.
    // Hingga 3 upaya: tulis -> bersihkan cache kuota + reload -> verifikasi.
    // Aplikasi bisa menimpa credentials.json dengan sesi lamanya di antara
    // tulis dan baca-restore; tulisan diulang dan layar disegarkan lagi bila
    // verifikasi menyimpang. (Jalur ini hanya untuk kondisi langka di mana
    // suntikan profil DAN tambalan chip sama-sama gagal.)
    let mut verdict: Result<String, String> = Err(String::from("layar tidak berhasil disegarkan lewat kanal debugging"));
    let mut reloaded_any = false;
    for _ in 0..3u32 {
        ensure_target_credentials(acc);
        hotsw::clear_usage_entitlement_cache(port).await;
        if !hotsw::reload_app_ui(port).await {
            break;
        }
        reloaded_any = true;
        match &snap {
            None => {
                verdict = Ok(String::new());
                break;
            }
            Some(s) => {
                let v = verify_switch_startup(acc, s).await;
                let cocok = v.as_ref().is_ok_and(|l| l == &acc.name);
                verdict = v;
                if cocok {
                    break;
                }
            }
        }
    }
    if reloaded_any {
        log_info_quiet("Layar ZCode disegarkan -- akun baru aktif tanpa tutup-buka ...");
        if manual {
            print_switch_verdict(acc, verdict);
            outln("[i] Layar disegarkan -- hanya kali ini, jalur tanpa muat ulang dipakai lagi berikutnya.");
        }
        if !before_ids.is_empty() {
            if hotsw::wait_session_pane_restored(port, &before_ids, 15_000).await {
                outln("[i] Percakapan yang terbuka dibuka kembali otomatis.");
            } else {
                outln("[i] Percakapan sebelumnya belum terbuka otomatis -- buka lagi dari daftar percakapan.");
            }
        }
        return Ok(true);
    }
    outln("[i] Credentials akun baru sudah ditulis -- permintaan model & kuota berikutnya otomatis memakai akun ini.");
    outln("[i] Layar tidak berhasil disegarkan otomatis -- buka ulang ZCode bila nama akun di layar ingin ikut berganti.");
    Ok(false)
}

/// Mode penyelesaian switch setelah credentials.json ditulis.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SwitchMode {
    /// tulis file saja — pemanggil mengatur prosesnya sendiri
    WriteOnly,
    /// aktifkan di aplikasi yang sedang berjalan TANPA tutup-buka
    /// (segarkan layar via kanal debugging; aplikasi mati -> cukup dinyalakan)
    Hot,
    /// jalur klasik: tutup ZCode -> tulis ulang -> nyalakan
    Restart,
}

struct PreClosedRestart {
    target: String,
    backup: Option<PathBuf>,
    log_snapshot: Vec<(PathBuf, u64)>,
}

static PRE_CLOSED_RESTART: Mutex<Option<PreClosedRestart>> = Mutex::new(None);

async fn sync_and_backup_live_before_switch(target: &str) -> store::AResult<Option<PathBuf>> {
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    if !cred_path.exists() {
        return Ok(None);
    }
    // Sinkronkan snapshot akun AKTIF dengan credentials.json live hanya bila
    // isinya berbeda dari snapshot ("fingerprint" = token diputar aplikasi).
    // Bila "exact", file live identik dengan snapshot sehingga tidak perlu
    // cek jaringan maupun tulis ulang ke disk.
    if let Some((active_name, match_kind)) = store::detect_active_account() {
        if active_name != target && match_kind != "exact" {
            if let Ok(live_raw) = std::fs::read_to_string(&cred_path) {
                let valid_live = store::parse_credentials(&live_raw)
                    .ok()
                    .and_then(|o| store::account_identity(&o))
                    .is_some();
                let mut live_healthy = valid_live && !store::credentials_access_has_exp(&live_raw);
                if live_healthy {
                    if let Ok(live_obj) = store::parse_credentials(&live_raw) {
                        let live_jwt = crate::net::decrypt_field(&live_obj, "zcodejwttoken");
                        if !live_jwt.is_empty() {
                            if let Some((st, _)) = crate::net::recent_jwt_balance_raw(&live_jwt, 600_000) {
                                if st == 401 || st == 403 {
                                    live_healthy = false;
                                    log_warn(&format!(
                                        "credentials.json live DITOLAK server (HTTP {}) — snapshot \"{}\" TIDAK disegarkan darinya (jaga snapshot sehat).",
                                        st, active_name
                                    ));
                                }
                            }
                        }
                    }
                }
                if live_healthy {
                    match store::sync_snapshot_with_live(&active_name, &live_raw) {
                        Ok(_) => log_info_quiet(&format!(
                            "Snapshot \"{}\" disegarkan dari credentials.json (token diputar aplikasi).",
                            active_name
                        )),
                        Err(e) => log_warn(&format!("Gagal menyegarkan snapshot \"{}\": {}", active_name, e.msg)),
                    }
                }
            }
        }
    }
    Ok(Some(store::backup_live()?))
}

/// Persiapan paralel saat Opsi 1 (tutup-buka ZCode) sedang menerbitkan token
/// baru ke server: sinkronkan/backup kredensial live lalu tutup ZCode secara
/// bersamaan sehingga ketika token baru siap, ZCode sudah selesai ditutup dan
/// tinggal dinyalakan kembali.
pub async fn prepare_restart_switch(target: &str) {
    if !is_zcode_running() || is_inside_zcode() {
        return;
    }
    let backup = sync_and_backup_live_before_switch(target).await.ok().flatten();
    let log_snapshot = snapshot_log_sizes();
    set_restarting(true);
    close_zcode_fully().await;
    *PRE_CLOSED_RESTART.lock().unwrap() = Some(PreClosedRestart {
        target: target.to_string(),
        backup,
        log_snapshot,
    });
}

pub async fn perform_switch(target: &str, mode: SwitchMode, manual: bool) -> store::AResult<bool> {
    let pre_closed = PRE_CLOSED_RESTART
        .lock()
        .unwrap()
        .take()
        .filter(|p| p.target == target && mode == SwitchMode::Restart);
    let acc = match store::load_account(target) {
        Ok(a) => a,
        Err(e) => {
            if pre_closed.is_some() {
                set_restarting(false);
            }
            return Err(e);
        }
    };
    // Validasi nyata sebelum menimpa: SEMUA nilai enkripsi snapshot harus bisa
    // dibaca dengan kunci PC ini.
    let (ok, _bad) = crate::crypt::verify_snapshot_local(&acc.cred_obj);
    if !ok {
        if pre_closed.is_some() {
            set_restarting(false);
        }
        return Err(store::AppError::new(format!(
            "Snapshot \"{}\" dibuat di PC/user lain (tidak bisa didekrip di sini). Pindahkan lewat Export di PC lama -> Import di PC ini.",
            target
        )));
    }
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    let backup = if let Some(ref pre) = pre_closed {
        pre.backup.clone()
    } else if cred_path.exists() {
        if mode == SwitchMode::Hot && !manual {
            // Jalur rotasi otomatis 0ms: jangan blokir penulisan credentials.json
            // dengan panggilan jaringan ke akun lama; cukup backup lokal seketika.
            store::backup_live().ok()
        } else {
            sync_and_backup_live_before_switch(target).await?
        }
    } else {
        log_info_quiet("credentials.json belum ada (PC/laptop baru) -- dibuat baru dari snapshot akun.");
        None
    };
    // tulisan pertama (ZCode mungkin masih hidup; ditulis ulang lagi setelah mati)
    write_switch_files(&acc);
    stamp_switch_state(target, manual);
    log_info_quiet(&format!(
        "Akun aktif diganti -> \"{}\"{}",
        target,
        match &backup {
            Some(b) => format!(" (backup: {})", b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
            None => String::from(" (file baru)"),
        }
    ));

    if mode == SwitchMode::WriteOnly {
        return Ok(false);
    }

    // Jalur ganti-langsung: aktif di aplikasi berjalan tanpa tutup-buka.
    if mode == SwitchMode::Hot {
        return hot_activate(&acc, manual).await;
    }

    // Terminal berada DI DALAM ZCode: bunuh ZCode dari sini = bunuh diri +
    // terminal induk. Delegasikan ke helper terpisah yang sudah lepas dari
    // pohon proses ZCode.
    if is_zcode_running() && is_inside_zcode() {
        spawn_switch_restart_helper(target);
        log_info_quiet("Terminal di dalam ZCode -- helper terpisah akan menutup-buka ZCode dengan akun baru.");
        return Ok(true);
    }

    if let Some(pre) = pre_closed {
        if is_zcode_running() {
            close_zcode_fully().await;
        }
        write_switch_files(&acc);
        let up = start_zcode_verified().await;
        set_restarting(false);
        if up {
            if manual {
                report_switch_verdict(&acc, pre.log_snapshot).await;
            }
            spawn_segarkan_kuota_setelah_nyala(manual);
        }
        return Ok(up);
    }

    let log_snapshot = if manual { Some(snapshot_log_sizes()) } else { None };

    if is_zcode_running() {
        set_restarting(true);
        // TUTUP DULU, baru tulis: bila credentials ditulis saat app masih
        // hidup, app bisa menimpanya balik saat/karena berjalan dan akun baru
        // tidak pernah terbaca saat menyalak.
        close_zcode_fully().await;
        write_switch_files(&acc);
        start_zcode_verified().await;
        set_restarting(false);
        if let Some(snap) = log_snapshot {
            report_switch_verdict(&acc, snap).await;
        }
        // buang cache kuota renderer (localStorage akun lama) di latar supaya
        // tidak menahan kembalinya terminal menu
        spawn_segarkan_kuota_setelah_nyala(manual);
        return Ok(true);
    }
    // aplikasi sedang mati -> langsung nyalakan dengan akun baru
    log_info_quiet("ZCode tidak sedang berjalan -- menyalakan dengan akun baru ...");
    let up = start_and_wait_zcode().await;
    if up {
        log_info_quiet("ZCode menyala dengan akun baru.");
    } else {
        log_error("ZCode gagal menyala otomatis -- silakan buka manual. Credentials akun baru sudah aktif di file.");
    }
    if up {
        if manual {
            report_switch_verdict(&acc, log_snapshot.unwrap_or_default()).await;
        }
        spawn_segarkan_kuota_setelah_nyala(manual);
    }
    Ok(up)
}

/// Cetak hasil verifikasi restore sesi ke console + log; pesan pada kondisi
/// gagal langsung menyebut penyebab dan solusinya (tidak ada lagi tombol
/// "Connect" tanpa penjelasan).
fn print_switch_verdict(acc: &store::Account, verdict: Result<String, String>) {
    if cfg::data_home_diverges() {
        outln(&format!(
            "[i] Lokasi data aplikasi mengikuti env ({}) — berbeda dari home OS; file ditulis ke sana sesuai perilaku aplikasi.",
            cfg::zcode_data_home()
        ));
    }
    match verdict {
        Ok(loaded) if loaded == acc.name => {
            outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
        }
        Ok(other_id) => {
            outln(&format!(
                "[OK] ZCode memuat sesi zai (user {}). Bila UI masih Connect, jalankan: zr diag",
                other_id
            ));
        }
        Err(reason) => {
            outln(&format!("[!] ZCode belum menerima sesi akun \"{}\" — UI bisa menampilkan Connect.", acc.name));
            outln(&format!("    Penyebab: {}", reason));
        }
    }
}

async fn report_switch_verdict(acc: &store::Account, snapshot: Vec<(PathBuf, u64)>) {
    print_switch_verdict(acc, verify_switch_startup(acc, &snapshot).await);
}

