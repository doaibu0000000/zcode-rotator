// sysproxy.rs — pembersih satu kali untuk fitur "PROXY SISTEM" yang DIHAPUS.
//
// Proxy Webshare kini KHUSUS menu [4] "Buat akun baru" — bukan global. Fitur
// lama yang memasang proxy ke seluruh Windows (registry WinINET + relay
// lokal) sudah dihapus total. Modul ini hanya menyisakan SATU tugas saat
// start: bila tool versi lama terakhir mati saat proxy sistem masih AKTIF
// (crash/tutup paksa), pulihkan setelan Internet Windows yang tersimpan lalu
// hapus berkas statusnya — tanpa ini relay lokal sudah tidak ada dan internet
// pengguna tampak terputus selamanya.

use crate::cfg;

const STATE_FILE: &str = "sys-proxy.json";

#[cfg(windows)]
#[derive(Clone, Default)]
struct SysState {
    enabled: bool,
    saved_enable: u32,
    saved_server: Option<String>,
    saved_override: Option<String>,
}

#[cfg(windows)]
fn load() -> SysState {
    std::fs::read_to_string(cfg::store_dir().join(STATE_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .map(|j| SysState {
            enabled: j.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
            saved_enable: j.get("savedEnable").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            saved_server: j.get("savedServer").and_then(|v| v.as_str()).map(|s| s.to_string()),
            saved_override: j.get("savedOverride").and_then(|v| v.as_str()).map(|s| s.to_string()),
        })
        .unwrap_or_default()
}

// ---------- registry WinINET (proxy per-user Windows) ----------

#[cfg(windows)]
fn inet_key(write: bool) -> Option<winreg::RegKey> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
    let flags = if write { KEY_READ | KEY_SET_VALUE } else { KEY_READ };
    winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            flags,
        )
        .ok()
}

// Beri tahu WinINET bahwa setelan proxy berubah — browser yang sedang jalan
// (Chrome/Edge) langsung membaca ulang tanpa restart. wininet.dll di-load
// runtime via LoadLibrary: toolchain mingw rustup tidak membawa import lib
// wininet, dan fitur WinInet crate windows tidak diaktifkan di Cargo.toml.
#[cfg(windows)]
fn notify_wininet() {
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;
    const INTERNET_OPTION_REFRESH: u32 = 37;
    type InternetSetOptionFn =
        unsafe extern "system" fn(*mut core::ffi::c_void, u32, *mut core::ffi::c_void, u32) -> i32;
    unsafe {
        let Ok(dll) = LoadLibraryA(s!("wininet.dll")) else {
            return; // registry tetap benar; browser terbuka tinggal dibuka ulang
        };
        let Some(_) = GetProcAddress(dll, s!("InternetSetOptionW")) else {
            return;
        };
        let set_option: InternetSetOptionFn = std::mem::transmute(GetProcAddress(dll, s!("InternetSetOptionW")));
        set_option(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut(),
            0,
        );
        set_option(std::ptr::null_mut(), INTERNET_OPTION_REFRESH, std::ptr::null_mut(), 0);
    }
}

/// Pulihkan keadaan registry sebelum versi lama menyentuhnya.
#[cfg(windows)]
fn reg_restore(s: &SysState) {
    if let Some(key) = inet_key(true) {
        let _ = key.set_value("ProxyEnable", &s.saved_enable);
        match &s.saved_server {
            Some(v) => {
                let _ = key.set_value("ProxyServer", v);
            }
            None => {
                let _ = key.delete_value("ProxyServer");
            }
        }
        match &s.saved_override {
            Some(v) => {
                let _ = key.set_value("ProxyOverride", v);
            }
            None => {
                let _ = key.delete_value("ProxyOverride");
            }
        }
        notify_wininet();
    }
}

/// Pulihkan sisa setelan proxy sistem dari versi lama, lalu hapus statusnya.
/// Dipanggil sekali di awal main() — senyap (kegagalan hanya dicatat ke log).
pub fn cleanup_stale() {
    let path = cfg::store_dir().join(STATE_FILE);
    if !path.exists() {
        return;
    }
    #[cfg(windows)]
    {
        let st = load();
        if st.enabled {
            reg_restore(&st);
        }
    }
    let _ = std::fs::remove_file(&path);
    crate::logging::log_line(
        "INFO",
        "sisa setelan proxy sistem dipulihkan (fitur dihapus — proxy Webshare kini khusus menu [4])",
        false,
    );
}
