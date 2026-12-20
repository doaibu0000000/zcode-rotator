// net/version.rs — Deteksi dinamis app_version ZCode (PE/Info.plist/app.asar) & semver
use super::*;

// Versi fallback aplikasi ZCode bila ZCode terpasang tidak terbaca (atau lebih
// tua). PENTING: server baru meng-provision tawaran Start Plan pada panggilan
// billing/balance pertama akun HANYA bila versi aplikasinya memenuhi ambang
// terbaru (terukur 2026-10-26: 3.15.3/3.16.0 -> kosong, 3.16.3 -> aktif;
// 2026-11-05: 3.16.3 -> kosong, 3.17.1 -> aktif; 2026-11-21: 3.17.1 -> kosong,
// 3.18.2 -> aktif). Saat runtime, `zcode_app_version()` otomatis membaca versi
// aplikasi ZCode yang terpasang di PC (PE version resource di Windows,
// Info.plist di macOS, atau root package.json di resources/app.asar lintas OS)
// dan mengambil versi yang lebih baru terhadap fallback ini — sehingga saat
// ZCode auto-update, tool ikut menyesuaikan otomatis tanpa perlu rebuild.
pub const ZCODE_APP_VERSION_FALLBACK: &str = "4.0.0";
pub(super) const ZCODE_BALANCE_BASE_URL: &str = "https://zcode.z.ai/api/v1/zcode-plan/billing/balance";

pub(super) fn parse_semver_triple(s: &str) -> Option<(u32, u32, u32)> {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if major == 0 {
        return None;
    }
    Some((major, minor, patch))
}

fn format_semver(v: (u32, u32, u32)) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

pub(super) fn pick_newer_semver(detected: Option<&str>, fallback: &str) -> String {
    let fb = parse_semver_triple(fallback).unwrap_or((4, 0, 0));
    match detected.and_then(parse_semver_triple) {
        Some(det) if det > fb => format_semver(det),
        _ => format_semver(fb),
    }
}

#[cfg(windows)]
pub(super) fn read_exe_product_version(path: &std::path::Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
        dw_product_version_ms: u32,
        dw_product_version_ls: u32,
        dw_file_flags_mask: u32,
        dw_file_flags: u32,
        dw_file_os: u32,
        dw_file_type: u32,
        dw_file_subtype: u32,
        dw_file_date_ms: u32,
        dw_file_date_ls: u32,
    }
    #[link(name = "version", kind = "raw-dylib")]
    extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut core::ffi::c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const core::ffi::c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *mut core::ffi::c_void,
            pu_len: *mut u32,
        ) -> i32;
    }
    if !path.is_file() {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let sub_block: [u16; 2] = [b'\\' as u16, 0];
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle);
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, buf.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr().cast(), sub_block.as_ptr(), &mut ptr, &mut len) == 0
            || ptr.is_null()
            || (len as usize) < std::mem::size_of::<VsFixedFileInfo>()
        {
            return None;
        }
        let info = std::ptr::read_unaligned(ptr.cast::<VsFixedFileInfo>());
        if info.dw_signature != 0xFEEF_04BD {
            return None;
        }
        let (ms, ls) = if info.dw_product_version_ms != 0 || info.dw_product_version_ls != 0 {
            (info.dw_product_version_ms, info.dw_product_version_ls)
        } else {
            (info.dw_file_version_ms, info.dw_file_version_ls)
        };
        let major = (ms >> 16) & 0xFFFF;
        let minor = ms & 0xFFFF;
        let patch = (ls >> 16) & 0xFFFF;
        if major == 0 {
            return None;
        }
        Some(format!("{}.{}.{}", major, minor, patch))
    }
}

#[allow(dead_code)]
pub(super) fn read_plist_short_version(plist_text: &str) -> Option<String> {
    let key = "<key>CFBundleShortVersionString</key>";
    let pos = plist_text.find(key)?;
    let rest = &plist_text[pos + key.len()..];
    let start_tag = "<string>";
    let s0 = rest.find(start_tag)? + start_tag.len();
    let s1 = rest[s0..].find("</string>")?;
    parse_semver_triple(&rest[s0..s0 + s1]).map(format_semver)
}

/// Cari entri `files["package.json"]` di level akar (depth == 2) dari header JSON
/// arsip Electron `.asar` tanpa mem-parse seluruh pohon 8+ MB ke DOM.
pub(super) fn extract_root_package_json_entry(header_json: &[u8]) -> Option<(u64, u64)> {
    let len = header_json.len();
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < len {
        let b = header_json[i];
        if b == b'"' {
            let str_start = i + 1;
            i += 1;
            let mut esc = false;
            while i < len {
                let c = header_json[i];
                if esc {
                    esc = false;
                } else if c == b'\\' {
                    esc = true;
                } else if c == b'"' {
                    break;
                }
                i += 1;
            }
            if i >= len {
                break;
            }
            let str_end = i;
            i += 1;
            if depth == 2 && &header_json[str_start..str_end] == b"package.json" {
                let mut j = i;
                while j < len && header_json[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && header_json[j] == b':' {
                    j += 1;
                    while j < len && header_json[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && header_json[j] == b'{' {
                        let obj_start = j;
                        let mut sub_depth = 0usize;
                        let mut in_s = false;
                        let mut sub_esc = false;
                        let mut obj_end = None;
                        while j < len {
                            let c = header_json[j];
                            if in_s {
                                if sub_esc {
                                    sub_esc = false;
                                } else if c == b'\\' {
                                    sub_esc = true;
                                } else if c == b'"' {
                                    in_s = false;
                                }
                            } else if c == b'"' {
                                in_s = true;
                            } else if c == b'{' {
                                sub_depth += 1;
                            } else if c == b'}' {
                                sub_depth -= 1;
                                if sub_depth == 0 {
                                    obj_end = Some(j);
                                    break;
                                }
                            }
                            j += 1;
                        }
                        if let Some(end) = obj_end {
                            if let Ok(val) = serde_json::from_slice::<Value>(&header_json[obj_start..=end]) {
                                let size = val.get("size").and_then(|v| v.as_u64());
                                let offset = val.get("offset").and_then(|v| {
                                    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                                });
                                if let (Some(off), Some(sz)) = (offset, size) {
                                    return Some((off, sz));
                                }
                            }
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
            continue;
        }
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

pub(super) fn read_asar_package_version(asar_path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(asar_path).ok()?;
    let mut hdr = [0u8; 16];
    f.read_exact(&mut hdr).ok()?;
    let payload_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
    let json_len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    if json_len == 0 || json_len > 64 * 1024 * 1024 {
        return None;
    }
    let data_base = 8u64.checked_add(payload_size)?;
    let mut json_buf = vec![0u8; json_len];
    f.read_exact(&mut json_buf).ok()?;
    let (offset, size) = extract_root_package_json_entry(&json_buf)?;
    if size == 0 || size > 256 * 1024 {
        return None;
    }
    f.seek(SeekFrom::Start(data_base.checked_add(offset)?)).ok()?;
    let mut pkg_buf = vec![0u8; size as usize];
    f.read_exact(&mut pkg_buf).ok()?;
    let pkg: Value = serde_json::from_slice(&pkg_buf).ok()?;
    pkg.get("version")
        .and_then(|v| v.as_str())
        .and_then(parse_semver_triple)
        .map(format_semver)
}

pub(super) fn find_app_asar_candidates(exe: &std::path::Path) -> Vec<std::path::PathBuf> {
    let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let mut cands = Vec::new();
    if let Some(induk) = canonical.parent() {
        cands.push(induk.join("resources").join("app.asar"));
        if let Some(kakek) = induk.parent() {
            cands.push(kakek.join("Resources").join("app.asar"));
            cands.push(kakek.join("lib").join("zcode").join("resources").join("app.asar"));
            cands.push(kakek.join("share").join("zcode").join("resources").join("app.asar"));
        }
    }
    cands
}

pub(super) fn detect_installed_zcode_version(exe_path: &str) -> Option<(String, &'static str)> {
    let exe = std::path::Path::new(exe_path);
    #[cfg(windows)]
    if let Some(v) = read_exe_product_version(exe) {
        return Some((v, "ZCode.exe"));
    }
    #[cfg(target_os = "macos")]
    {
        let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
        if let Some(plist) = canonical.parent().and_then(|p| p.parent()).map(|p| p.join("Info.plist")) {
            if let Ok(txt) = std::fs::read_to_string(&plist) {
                if let Some(v) = read_plist_short_version(&txt) {
                    return Some((v, "Info.plist"));
                }
            }
        }
    }
    for asar in find_app_asar_candidates(exe) {
        if asar.is_file() {
            if let Some(v) = read_asar_package_version(&asar) {
                return Some((v, "app.asar"));
            }
        }
    }
    None
}

struct CachedAppVersion {
    checked_at: std::time::Instant,
    exe_path: String,
    exe_mtime: Option<std::time::SystemTime>,
    version: String,
    installed: Option<String>,
}

fn app_version_cache() -> &'static Mutex<Option<CachedAppVersion>> {
    static C: OnceLock<Mutex<Option<CachedAppVersion>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

fn resolve_app_version_entry() -> (String, Option<String>) {
    let now = std::time::Instant::now();
    let mut cache = app_version_cache().lock().unwrap();
    if let Some(c) = cache.as_ref() {
        if now.duration_since(c.checked_at) < Duration::from_secs(30) {
            return (c.version.clone(), c.installed.clone());
        }
    }
    let exe_path = crate::zproc::resolve_zcode_exe();
    let exe_mtime = std::fs::metadata(&exe_path).and_then(|m| m.modified()).ok();
    let prev_version = if let Some(c) = cache.as_mut() {
        if c.exe_path == exe_path && c.exe_mtime == exe_mtime {
            c.checked_at = now;
            return (c.version.clone(), c.installed.clone());
        }
        Some(c.version.clone())
    } else {
        None
    };
    let detected = detect_installed_zcode_version(&exe_path);
    let installed = detected.as_ref().map(|(v, _)| v.clone());
    let chosen = pick_newer_semver(
        installed.as_deref(),
        ZCODE_APP_VERSION_FALLBACK,
    );
    *cache = Some(CachedAppVersion {
        checked_at: now,
        exe_path,
        exe_mtime,
        version: chosen.clone(),
        installed: installed.clone(),
    });
    drop(cache);
    match (prev_version, detected) {
        (Some(prev), Some((det, src))) if prev != chosen => {
            logging::log_info_quiet(&format!(
                "app_version ZCode diperbarui otomatis: {} -> {} (dari {}, terpasang {})",
                prev, chosen, src, det
            ));
        }
        (None, Some((det, src))) => {
            logging::log_info_quiet(&format!(
                "app_version ZCode: {} (terdeteksi {} dari {})",
                chosen, det, src
            ));
        }
        (None, None) => {
            logging::log_info_quiet(&format!(
                "app_version ZCode: {} (fallback — instalasi ZCode tidak terbaca)",
                chosen
            ));
        }
        _ => {}
    }
    (chosen, installed)
}

/// Versi aplikasi ZCode yang terpasang di PC saat ini (tanpa clamp fallback).
pub fn installed_zcode_version() -> Option<String> {
    if let Ok(env_v) = std::env::var("ZCODE_APP_VERSION") {
        if let Some(v) = parse_semver_triple(&env_v) {
            return Some(format_semver(v));
        }
    }
    resolve_app_version_entry().1
}

/// Versi aplikasi ZCode yang dipakai pada header & query API (`billing/balance`,
/// `billing/preview`, `client/configs`).
/// Urutan prioritas:
///   1. Env `ZCODE_APP_VERSION` (bila diset manual untuk uji/override).
///   2. Deteksi otomatis dari aplikasi ZCode terpasang (di-cache 30 dtk dan
///      dipantau via mtime file agar auto-update ZCode langsung terdeteksi).
///   3. Nilai tertinggi antara versi terdeteksi dan `ZCODE_APP_VERSION_FALLBACK`.
pub fn zcode_app_version() -> String {
    if let Ok(env_v) = std::env::var("ZCODE_APP_VERSION") {
        if let Some(v) = parse_semver_triple(&env_v) {
            return format_semver(v);
        }
    }
    resolve_app_version_entry().0
}

pub fn zcode_balance_url() -> String {
    format!("{}?app_version={}", ZCODE_BALANCE_BASE_URL, zcode_app_version())
}

