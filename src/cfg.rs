// cfg.rs — konfigurasi & path (port loadConfig/DEFAULT_CONFIG dari zcode-rotator.js)
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct Config {
    pub zcode_exe: String,
    pub credentials_path: String,
    pub zcode_log_dirs: Vec<String>,
    pub check_interval_sec: f64,
    pub switch_threshold_percent: f64,
    pub balance_max_age_min: f64,
    pub min_switch_interval_sec: f64,
    pub manual_hold_min: f64,
    pub restart_on_switch: bool,
    pub restart_delay_sec: f64,
    pub keep_zcode_open: bool,
    pub keep_alive_check_sec: f64,
    pub graceful_close_max_sec: f64,
    pub heartbeat_every_min: f64,
    pub account_password: String,
    pub fail_patterns: Vec<String>,
    pub model_event_pattern: String,
    pub browser_exe: String,
    pub auto_recovery: bool, // pemulihan sesi otomatis di daemon (tanpa browser)
    pub hot_switch: bool,    // ganti akun tanpa tutup-buka (segarkan layar via CDP)
    pub hot_switch_port: u16, // 0 = otomatis lewat file DevToolsActivePort
}

#[cfg(unix)]
fn unix_passwd_entry() -> Option<(String, String)> {
    use std::ffi::CStr;
    unsafe {
        let pw = libc::getpwuid(libc::geteuid());
        if pw.is_null() {
            return None;
        }
        let user = if !(*pw).pw_name.is_null() {
            CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
        } else {
            String::new()
        };
        let dir = if !(*pw).pw_dir.is_null() {
            CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned()
        } else {
            String::new()
        };
        Some((user, dir))
    }
}

pub fn home() -> String {
    #[cfg(windows)]
    {
        // os.homedir() di Windows -> USERPROFILE
        std::env::var("USERPROFILE")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("HOME").ok().filter(|s| !s.is_empty()))
            .unwrap_or_default()
    }
    #[cfg(unix)]
    {
        // os.homedir() di Linux/macOS -> HOME, cadangan passwd pw_dir
        if let Ok(h) = std::env::var("HOME") {
            if !h.is_empty() {
                return h;
            }
        }
        unix_passwd_entry()
            .map(|(_, d)| d)
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
    }
    #[cfg(all(not(windows), not(unix)))]
    {
        std::env::var("HOME").unwrap_or_default()
    }
}

/// Nama user OS (identik dengan os.userInfo().username di Node.js / ZCode):
/// dipakai untuk derivasi kunci kripto enc:v1: dan metadata bundle export.
pub fn username() -> String {
    #[cfg(windows)]
    {
        std::env::var("USERNAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("unknown"))
    }
    #[cfg(unix)]
    {
        if let Some((u, _)) = unix_passwd_entry() {
            if !u.is_empty() {
                return u;
            }
        }
        for k in ["USER", "LOGNAME"] {
            if let Ok(v) = std::env::var(k) {
                if !v.is_empty() {
                    return v;
                }
            }
        }
        String::from("unknown")
    }
    #[cfg(all(not(windows), not(unix)))]
    {
        std::env::var("USER").unwrap_or_else(|_| String::from("unknown"))
    }
}

/// Folder data yang DIBACA aplikasi ZCode (temuan REA atas app.asar:
/// resolveUserHomeDir = ZCODE_DESKTOP_HOME_DIR -> HOME -> USERPROFILE).
/// Kunci kripto credential tetap diturunkan dari os.homedir() — hanya LOKASI
/// folder data yang mengikuti rantai ini. Tanpa paritas ini, tool bisa menulis
/// credentials.json ke tempat yang tidak pernah dibaca aplikasi di PC/laptop
/// lain (gejala: UI tetap menampilkan Connect).
pub fn zcode_data_home() -> String {
    for k in ["ZCODE_DESKTOP_HOME_DIR", "HOME", "USERPROFILE"] {
        if let Ok(v) = std::env::var(k) {
            let v = v.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    home()
}

/// Apakah lokasi data aplikasi berbeda dari home kripto (env dipengaruhi)?
pub fn data_home_diverges() -> bool {
    zcode_data_home() != home()
}

#[cfg(windows)]
pub fn local_appdata() -> String {
    std::env::var("LOCALAPPDATA")
        .unwrap_or_else(|_| Path::new(&home()).join("AppData").join("Local").to_string_lossy().to_string())
}

pub fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| {
        PathBuf::from(if cfg!(windows) { "zr.exe" } else { "zr" })
    })
}

// APP_DIR = folder tool (dulu folder zcode-rotator.js; kini folder zr / zr.exe)
pub fn app_dir() -> PathBuf {
    exe_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

pub fn default_config() -> Config {
    let dh = zcode_data_home();
    let dh_path = Path::new(&dh);
    #[cfg(windows)]
    let default_exe = Path::new(&local_appdata())
        .join("Programs")
        .join("ZCode")
        .join("ZCode.exe")
        .to_string_lossy()
        .to_string();
    #[cfg(not(windows))]
    let default_exe = crate::zproc::default_zcode_exe_path();
    Config {
        zcode_exe: default_exe,
        credentials_path: dh_path
            .join(".zcode")
            .join("v2")
            .join("credentials.json")
            .to_string_lossy()
            .to_string(),
        zcode_log_dirs: vec![
            dh_path.join(".zcode").join("v2").join("logs").to_string_lossy().to_string(),
            dh_path.join(".zcode").join("cli").join("log").to_string_lossy().to_string(),
        ],
        check_interval_sec: 30.0,
        switch_threshold_percent: 20.0, // ganti akun bila sisa kuota < 20%
        balance_max_age_min: 15.0,      // data kuota lebih tua dari ini dianggap basi
        min_switch_interval_sec: 90.0,  // jeda minimal antar pergantian (anti drama)
        manual_hold_min: 10.0,          // pilihan manual [1]/switch dijaga sebentar dari auto-ganti daemon
        restart_on_switch: true,
        restart_delay_sec: 0.3,  // jeda singkat setelah proses yakin mati, sebelum buka ulang
        keep_zcode_open: false,  // jangan buka ZCode otomatis; ZCode dibuka manual oleh pengguna
        keep_alive_check_sec: 3.0, // frekuensi cek "ZCode masih hidup?" (aktif jika keepZcodeOpen: true)
        graceful_close_max_sec: 1.0, // tunggu tutup rapi maksimal sesuai ini, lalu paksa
        heartbeat_every_min: 10.0,
        // Password TETAP untuk akun yang dibuat otomatis (mailbox tmail + akun z.ai)
        account_password: String::from("Subang22*Subang22*"),
        fail_patterns: vec![
            String::from("\"status\":\"failed\""),
            String::from("emittedError\":true"),
            String::from("429"),
            String::from("quota"),
            String::from("insufficient"),
            String::from("exhausted"),
            String::from("limit reached"),
            String::from("rate limit"),
            String::from("rate_limit"),
            String::from("coding plan is required"),
            String::from("unusual activity"),
        ],
        model_event_pattern: String::from("model\\.(request|sdk|network|response|stream)"),
        browser_exe: String::new(),
        auto_recovery: true, // daemon memulihkan akun bermasalah tanpa browser
        hot_switch: true,    // ZCode dinyalakan dengan kanal debugging untuk ganti akun langsung
        hot_switch_port: 0,  // 0 = port dipilih Chromium sendiri (DevToolsActivePort)
    }
}

fn as_f64(v: Option<&Value>, d: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(d),
        _ => d,
    }
}
fn as_bool(v: Option<&Value>, d: bool) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        _ => d,
    }
}
fn as_string(v: Option<&Value>, d: &str) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        _ => d.to_string(),
    }
}
fn as_strings(v: Option<&Value>, d: Vec<String>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
        _ => d,
    }
}

/// Baca config.json sebagai teks, TAHAN-BOM: file yang ditulis ulang oleh
/// PowerShell/editor bisa membawa BOM (UTF-8 EF BB BF atau UTF-16) yang membuat
/// serde_json gagal parse diam-diam — seluruh setelan lalu jatuh ke default
/// tanpa jejak (pernah membuat "Rotasi Nonaktif" walau config berisi true).
pub fn read_config_text() -> Option<String> {
    let raw = std::fs::read(config_path()).ok()?;
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        // UTF-8 BOM — buang 3 byte pembuka
        Some(String::from_utf8_lossy(&raw[3..]).into_owned())
    } else if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        // UTF-16 LE
        let units: Vec<u16> = raw[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    } else if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
        // UTF-16 BE
        let units: Vec<u16> = raw[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    } else {
        Some(String::from_utf8_lossy(&raw).into_owned())
    }
}

pub fn load_config() -> Config {
    let mut c = default_config();
    if let Some(text) = read_config_text() {
        if let Ok(user) = serde_json::from_str::<Value>(&text) {
            let g = |k: &str| user.get(k);
            c.zcode_exe = as_string(g("zcodeExe"), &c.zcode_exe);
            c.credentials_path = as_string(g("credentialsPath"), &c.credentials_path);
            c.zcode_log_dirs = as_strings(g("zcodeLogDirs"), c.zcode_log_dirs);
            c.check_interval_sec = as_f64(g("checkIntervalSec"), c.check_interval_sec);
            c.switch_threshold_percent = as_f64(g("switchThresholdPercent"), c.switch_threshold_percent);
            c.balance_max_age_min = as_f64(g("balanceMaxAgeMin"), c.balance_max_age_min);
            c.min_switch_interval_sec = as_f64(g("minSwitchIntervalSec"), c.min_switch_interval_sec);
            c.manual_hold_min = as_f64(g("manualHoldMin"), c.manual_hold_min);
            c.restart_on_switch = as_bool(g("restartOnSwitch"), c.restart_on_switch);
            c.restart_delay_sec = as_f64(g("restartDelaySec"), c.restart_delay_sec);
            c.keep_zcode_open = as_bool(g("keepZcodeOpen"), c.keep_zcode_open);
            c.keep_alive_check_sec = as_f64(g("keepAliveCheckSec"), c.keep_alive_check_sec);
            c.graceful_close_max_sec = as_f64(g("gracefulCloseMaxSec"), c.graceful_close_max_sec);
            c.heartbeat_every_min = as_f64(g("heartbeatEveryMin"), c.heartbeat_every_min);
            c.account_password = as_string(g("accountPassword"), &c.account_password);
            c.fail_patterns = as_strings(g("failPatterns"), c.fail_patterns);
            c.model_event_pattern = as_string(g("modelEventPattern"), &c.model_event_pattern);
            // browserExe bisa tidak ada di config -> string kosong (falsy di JS)
            if let Some(Value::String(s)) = g("browserExe") {
                c.browser_exe = s.clone();
            }
            c.auto_recovery = as_bool(g("autoRecovery"), c.auto_recovery);
            c.hot_switch = as_bool(g("hotSwitch"), c.hot_switch);
            c.hot_switch_port = g("hotSwitchPort")
                .and_then(|v| v.as_u64())
                .map(|v| v.min(65535) as u16)
                .unwrap_or(c.hot_switch_port);
        }
    }
    c
}

pub fn cfg() -> &'static Config {
    static CFG: OnceLock<Config> = OnceLock::new();
    CFG.get_or_init(load_config)
}

// store global LAMA (~\.zcode-rotator) — masih dipakai salinan versi lama
// (hasil ekstrak zip) dan sebagai lokasi registri daemon lintas-folder
pub fn legacy_store_dir() -> PathBuf {
    Path::new(&home()).join(".zcode-rotator")
}

// store milik SALINAN INI: folder data\ di samping zr.exe. Dulu global
// (~\.zcode-rotator) sehingga semua salinan — asli maupun hasil ekstrak zip —
// membaca/menulis state, akun, log, dan lock yang sama: perilakunya menyatu.
// Kini tiap folder punya datanya sendiri.
pub fn store_dir() -> PathBuf {
    app_dir().join("data")
}

/// Migrasi SEKALI: salin isi store global lama (~\.zcode-rotator) ke folder
/// data milik salinan ini. File runtime (daemon.pid, login.lock) tidak ikut —
/// daemon/lock milik salinan lain tidak boleh diwarisi. Penanda .migrated
/// ditulis hanya setelah salinan tuntas; gagal parsial diulang di run
/// berikutnya (idempoten — data lama tidak pernah dihapus).
pub fn migrate_store_once() {
    let baru = store_dir();
    if baru.join(".migrated").exists() {
        return;
    }
    let lama = legacy_store_dir();
    if lama.is_dir() {
        const LEWATI: [&str; 3] = ["daemon.pid", "login.lock", ".migrated"];
        if salin_rekursif(&lama, &baru, &LEWATI) {
            let _ = std::fs::create_dir_all(&baru);
            let _ = std::fs::write(baru.join(".migrated"), b"ok");
        }
    } else {
        let _ = std::fs::create_dir_all(&baru);
        let _ = std::fs::write(baru.join(".migrated"), b"ok");
    }
}

/// Salin pohon folder (file biasa + subfolder), lewati nama di `skip`.
/// Return true hanya bila SEMUA file tersalin; gagal parsial = false.
fn salin_rekursif(dari: &Path, ke: &Path, skip: &[&str]) -> bool {
    if std::fs::create_dir_all(ke).is_err() {
        return false;
    }
    let Ok(entri) = std::fs::read_dir(dari) else {
        return false;
    };
    let mut semua_ok = true;
    for e in entri.flatten() {
        let nama = e.file_name();
        let nama = nama.to_string_lossy();
        if skip.iter().any(|s| *s == nama.as_ref()) {
            continue;
        }
        let tujuan = ke.join(e.file_name());
        if e.path().is_dir() {
            if !salin_rekursif(&e.path(), &tujuan, skip) {
                semua_ok = false;
            }
        } else if std::fs::copy(e.path(), &tujuan).is_err() {
            semua_ok = false;
        }
    }
    semua_ok
}
pub fn accounts_dir() -> PathBuf {
    store_dir().join("accounts")
}
pub fn backups_dir() -> PathBuf {
    store_dir().join("backups")
}
pub fn logs_dir() -> PathBuf {
    store_dir().join("logs")
}
pub fn state_path() -> PathBuf {
    store_dir().join("state.json")
}
pub fn pid_path() -> PathBuf {
    store_dir().join("daemon.pid")
}
pub fn login_lock_path() -> PathBuf {
    store_dir().join("login.lock")
}
pub fn credentials_path() -> String {
    cfg().credentials_path.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_tanpa_pemisah_salah_os() {
        let c = default_config();
        assert!(!home().is_empty(), "home() harus terisi");
        assert!(!username().is_empty(), "username() harus terisi");
        assert!(c.credentials_path.ends_with("credentials.json"));
        #[cfg(not(windows))]
        {
            assert!(!c.credentials_path.contains('\\'), "path Linux tidak boleh memuat backslash");
            assert!(c.zcode_log_dirs.iter().all(|d| !d.contains('\\')));
        }
    }
}
