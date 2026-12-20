// net.rs — lapisan HTTP: smartFetch ala JS (proxy opsional), apiPost/apiGet,
// header balance ZCode (persis aplikasi), openBrowser.
//
// Mesin HTTP: zr-net (hyper 1.x, pooling besar, DNS cache, dekompresi
// streaming). Perilaku dipertahankan persis versi reqwest:
//  - UA default "zcode-rotator" bila spec tidak membawa User-Agent,
//  - redirect: no_redirect = tidak mengikuti, selain itu maksimal 20 hop,
//  - timeout spec = timeout TOTAL (kirim + baca body penuh),
//  - teks respons lossy-UTF8 (tidak pernah error karena encoding),
//  - klien di-cache per (proxy, no_redirect, pin DNS),
//  - pin DNS hanya untuk klien tanpa proxy (proxy menyelesaikan nama sendiri),
//  - tanpa retry agresif (maks 1) supaya alur auth tidak terjadi dua kali.
use crate::cfg;
use crate::crypt;
use crate::logging;
use crate::store::AppError;
use crate::taillog::{balance_from_object, Balance};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use zr_net::config::{ClientConfig, HedgeConfig, HostConfig};
use zr_net::http::HeaderMap;
use zr_net::HttpClient;

/// Re-export tipe Method (http::Method) — pemakai lama memakai
/// `reqwest::Method` yang identik dengan tipe ini.
pub use zr_net::http::Method;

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
const ZCODE_BALANCE_BASE_URL: &str = "https://zcode.z.ai/api/v1/zcode-plan/billing/balance";

fn parse_semver_triple(s: &str) -> Option<(u32, u32, u32)> {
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

fn pick_newer_semver(detected: Option<&str>, fallback: &str) -> String {
    let fb = parse_semver_triple(fallback).unwrap_or((4, 0, 0));
    match detected.and_then(parse_semver_triple) {
        Some(det) if det > fb => format_semver(det),
        _ => format_semver(fb),
    }
}

#[cfg(windows)]
fn read_exe_product_version(path: &std::path::Path) -> Option<String> {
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
fn read_plist_short_version(plist_text: &str) -> Option<String> {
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
fn extract_root_package_json_entry(header_json: &[u8]) -> Option<(u64, u64)> {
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

fn read_asar_package_version(asar_path: &std::path::Path) -> Option<String> {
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

fn find_app_asar_candidates(exe: &std::path::Path) -> Vec<std::path::PathBuf> {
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

fn detect_installed_zcode_version(exe_path: &str) -> Option<(String, &'static str)> {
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

pub fn normalize_proxy(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() || s.starts_with('#') {
        return String::new();
    }
    let lower = s.to_lowercase();
    let has_scheme = if let Some(idx) = lower.find("://") {
        idx > 0 && lower[..idx].chars().all(|c| c.is_ascii_alphabetic())
    } else {
        false
    };
    if has_scheme {
        s.to_string()
    } else {
        format!("http://{}", s)
    }
}

pub fn mask_proxy(p: &str) -> String {
    match url::Url::parse(p) {
        Ok(u) => {
            let auth = if !u.username().is_empty() { format!("{}:***@", u.username()) } else { String::new() };
            let port = u.port().unwrap_or(if u.scheme() == "https" { 443 } else { 80 });
            format!("{}//{}{}:{}", u.scheme(), auth, u.host_str().unwrap_or(""), port)
        }
        Err(_) => p.to_string(),
    }
}

// ---------- relay proxy lokal (jembatan proxy ber-auth utk jendela browser) ----------
//
// Chrome tidak mendukung user:pass di --proxy-server, sehingga jendela signup
// tidak pernah benar-benar lewat proxy ber-auth (IP halaman tidak ikut rotasi).
// Solusinya: buka listener HTTP-proxy di 127.0.0.1 yang meneruskan koneksi ke
// upstream dan menyuntikkan Proxy-Authorization; browser dan klien HTTP
// (zr-net) sama-sama memakai alamat relay ini (tanpa auth).

fn relays() -> &'static Mutex<HashMap<String, u16>> {
    static R: OnceLock<Mutex<HashMap<String, u16>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = (b[i + 1] as char).to_digit(16);
            let l = (b[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Proxy siap pakai: bila proxy ber-auth, buka (sekali) relay lokal tanpa-auth
/// dan return alamatnya; proxy tanpa auth atau kosong diteruskan apa adanya.
pub fn proxy_for_use(input: &str) -> String {
    let p = normalize_proxy(input);
    if p.is_empty() {
        return p;
    }
    let Ok(u) = url::Url::parse(&p) else { return p };
    if u.username().is_empty() {
        return p; // tanpa auth — dipakai langsung (browser + klien HTTP)
    }
    let user = percent_decode(u.username());
    let pass = percent_decode(u.password().unwrap_or(""));
    let Some(host) = u.host_str().map(|h| h.to_string()).filter(|h| !h.is_empty()) else { return p };
    let Some(port) = u.port_or_known_default() else { return p };

    let mut m = relays().lock().unwrap();
    if let Some(local) = m.get(&p) {
        return format!("http://127.0.0.1:{}", local);
    }
    let Ok(listener) = std::net::TcpListener::bind("127.0.0.1:0") else { return p };
    let Ok(local) = listener.local_addr().map(|a| a.port()) else { return p };
    let _ = listener.set_nonblocking(true); // syarat tokio TcpListener::from_std
    let spawned = tokio::runtime::Handle::try_current().map(|h| {
        h.spawn(relay_serve(listener, host, port, user, pass));
        ()
    });
    if spawned.is_err() {
        return p; // di luar runtime tokio — tidak bisa melayani relay
    }
    m.insert(p, local);
    format!("http://127.0.0.1:{}", local)
}

async fn relay_serve(
    listener: std::net::TcpListener,
    up_host: String,
    up_port: u16,
    user: String,
    pass: String,
) {
    use base64::Engine as _;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user, pass));
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    loop {
        let Ok((client, _)) = listener.accept().await else { return };
        let up_host = up_host.clone();
        let auth = auth.clone();
        tokio::spawn(async move {
            let _ = relay_conn(client, up_host, up_port, auth).await;
        });
    }
}

async fn relay_conn(
    mut client: tokio::net::TcpStream,
    up_host: String,
    up_port: u16,
    auth: String,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = [0u8; 2048];
    let mut head: Vec<u8> = Vec::new();
    loop {
        let n = client.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 32 * 1024 {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head);
    let req_line = head_str.lines().next().unwrap_or("").to_string();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();

    let mut upstream = tokio::net::TcpStream::connect((up_host.as_str(), up_port)).await?;
    if method.eq_ignore_ascii_case("CONNECT") {
        // HTTPS: teruskan CONNECT + auth ke upstream, lalu pipa dua arah polos
        let req = format!(
            "CONNECT {} HTTP/1.1\r\nHost: {}\r\nProxy-Authorization: Basic {}\r\nProxy-Connection: keep-alive\r\n\r\n",
            target, target, auth
        );
        upstream.write_all(req.as_bytes()).await?;
        let mut resp: Vec<u8> = Vec::new();
        loop {
            let n = upstream.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            resp.extend_from_slice(&buf[..n]);
            if resp.windows(4).any(|w| w == b"\r\n\r\n") || resp.len() > 32 * 1024 {
                break;
            }
        }
        client.write_all(&resp).await?;
    } else {
        // HTTP polos: bangun ulang head dengan header auth disisipkan; request
        // berikutnya di koneksi yang sama dipipa apa adanya (target tool semuanya
        // HTTPS sehingga jalur CONNECT-lah yang dipakai nyata)
        let mut fwd = String::new();
        for line in head_str.split("\r\n") {
            if line.is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            if lower.starts_with("proxy-authorization:") || lower.starts_with("proxy-connection:") {
                continue;
            }
            fwd.push_str(line);
            fwd.push_str("\r\n");
        }
        fwd.push_str(&format!("Proxy-Authorization: Basic {}\r\n", auth));
        fwd.push_str("Proxy-Connection: keep-alive\r\n\r\n");
        upstream.write_all(fwd.as_bytes()).await?;
    }
    let (mut cr, mut cw) = client.into_split();
    let (mut ur, mut uw) = upstream.into_split();
    let t1 = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut cr, &mut uw).await;
        let _ = uw.shutdown().await;
    });
    let t2 = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut ur, &mut cw).await;
        let _ = cw.shutdown().await;
    });
    let _ = t1.await;
    let _ = t2.await;
    Ok(())
}

// ---------- resolver DoH fallback ----------
//
// DNS jaringan lokal tertentu tidak me-resolve chat.z.ai (NXDOMAIN) walau
// browser tetap bisa (mereka memakai DNS-over-HTTPS). Tanpa lapisan ini,
// SEMUA request tool ke chat.z.ai (signin HTTP, whoami, authorize OAuth,
// pemulihan sesi) gagal di jaringan begitu — padahal jalurnya sendiri sah.
// Solusi: bila resolver sistem gagal untuk host ini, selesai lewat DoH publik
// (1.1.1.1 / 8.8.8.8 — keduanya IP literal, tak butuh DNS; sertifikat mereka
// memuat SAN untuk IP itu sendiri sehingga verifikasi TLS tetap berjalan),
// lalu pin IP-nya di cache DNS klien: SNI + Host tetap chat.z.ai, sertifikat
// tetap divalidasi penuh — hanya penerjemahan nama yang digantikan.

/// Host yang dijaga DoH fallback (terbukti bermasalah di sebagian jaringan).
/// 2026-10-23: zcode.z.ai & api.z.ai ikut dijaga — di PC tertentu resolver
/// sistem TIDAK gagal melainkan MENJAWAB dengan IP bajakan (DNS hijack); TLS
/// pun ditolak server palsu itu ("invalid peer certificate: UnknownIssuer")
/// sementara browser lolos karena memakai DoH bawaannya sendiri.
pub const DOH_GUARDED_HOSTS: &[&str] = &["chat.z.ai", "zcode.z.ai", "api.z.ai", "tmailgo.com", "tmail.pk"];

fn is_doh_guarded(host: &str) -> bool {
    let h = host.to_lowercase();
    DOH_GUARDED_HOSTS
        .iter()
        .any(|g| h == *g || h.ends_with(&format!(".{}", g)))
}

/// Rentang IPv4 milik Cloudflare (daftar announce publik mereka). Dipakai
/// doh-guard untuk membedakan ROTASI anycast yang normal (resolver menjawab
/// IP Cloudflare lain untuk domain yang sama) dari pembajakan DNS sungguhan.
fn ip_in_cloudflare_ranges(ip: std::net::IpAddr) -> bool {
    let std::net::IpAddr::V4(v4) = ip else { return false };
    let o = u32::from(v4);
    // (awal, akhir) per rentang — ditulis sebagai (base, base + size - 1)
    const RANGES: &[(u32, u32)] = &[
        (u32::from_be_bytes([173, 245, 48, 0]), u32::from_be_bytes([173, 245, 63, 255])), // 173.245.48.0/20
        (u32::from_be_bytes([103, 21, 244, 0]), u32::from_be_bytes([103, 21, 247, 255])), // 103.21.244.0/22
        (u32::from_be_bytes([103, 22, 200, 0]), u32::from_be_bytes([103, 22, 203, 255])), // 103.22.200.0/22
        (u32::from_be_bytes([103, 31, 4, 0]), u32::from_be_bytes([103, 31, 7, 255])),     // 103.31.4.0/22
        (u32::from_be_bytes([141, 101, 64, 0]), u32::from_be_bytes([141, 101, 127, 255])), // 141.101.64.0/18
        (u32::from_be_bytes([108, 162, 192, 0]), u32::from_be_bytes([108, 162, 255, 255])), // 108.162.192.0/18
        (u32::from_be_bytes([190, 93, 240, 0]), u32::from_be_bytes([190, 93, 255, 255])), // 190.93.240.0/20
        (u32::from_be_bytes([188, 114, 96, 0]), u32::from_be_bytes([188, 114, 111, 255])), // 188.114.96.0/20
        (u32::from_be_bytes([197, 234, 240, 0]), u32::from_be_bytes([197, 234, 243, 255])), // 197.234.240.0/22
        (u32::from_be_bytes([198, 41, 128, 0]), u32::from_be_bytes([198, 41, 255, 255])), // 198.41.128.0/17
        (u32::from_be_bytes([162, 158, 0, 0]), u32::from_be_bytes([162, 159, 255, 255])), // 162.158.0.0/15
        (u32::from_be_bytes([104, 16, 0, 0]), u32::from_be_bytes([104, 23, 255, 255])),   // 104.16.0.0/13
        (u32::from_be_bytes([104, 24, 0, 0]), u32::from_be_bytes([104, 27, 255, 255])),   // 104.24.0.0/14
        (u32::from_be_bytes([172, 64, 0, 0]), u32::from_be_bytes([172, 71, 255, 255])),   // 172.64.0.0/13
        (u32::from_be_bytes([131, 0, 72, 0]), u32::from_be_bytes([131, 0, 75, 255])),     // 131.0.72.0/22
    ];
    RANGES.iter().any(|(lo, hi)| o >= *lo && o <= *hi)
}

fn doh_pins() -> &'static Mutex<HashMap<String, std::net::SocketAddr>> {
    static P: OnceLock<Mutex<HashMap<String, std::net::SocketAddr>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Dua alamat IPv4 dalam subnet /24 yang sama (tiga oktet pertama identik).
/// IPv6 dan None selalu false — heuristik rotasi CDN hanya bermakna untuk IPv4.
fn same_subnet24(a: Option<std::net::IpAddr>, b: Option<std::net::IpAddr>) -> bool {
    match (a, b) {
        (Some(std::net::IpAddr::V4(x)), Some(std::net::IpAddr::V4(y))) => {
            u32::from(x) >> 8 == u32::from(y) >> 8
        }
        _ => false,
    }
}

/// Ambil A-record pertama dari respons JSON DoH (Cloudflare/dns.google shape).
fn ip_from_doh_json(text: &str) -> Option<std::net::IpAddr> {
    let j: serde_json::Value = serde_json::from_str(text).ok()?;
    let answers = j.get("Answer")?.as_array()?;
    for a in answers {
        if a.get("type").and_then(|t| t.as_i64()) == Some(1) {
            if let Some(ip) = a.get("data").and_then(|d| d.as_str()) {
                if let Ok(parsed) = ip.parse::<std::net::IpAddr>() {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

/// Satu kueri DoH JSON ke resolver IP-literal (klien langsung tanpa proxy).
async fn doh_query(resolver_ip: &str, google_api: bool, name: &str) -> Option<std::net::IpAddr> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("name", name)
        .append_pair("type", "A")
        .finish();
    let path = if google_api {
        format!("/resolve?{}", query)
    } else {
        format!("/dns-query?{}", query)
    };
    let url = format!("https://{}{}", resolver_ip, path);
    let spec = ReqSpec {
        method: Method::GET,
        url,
        headers: vec![
            (String::from("accept"), String::from("application/dns-json")),
            (String::from("user-agent"), String::from("zcode-rotator")),
        ],
        body: None,
        timeout_ms: 8000,
        no_redirect: false,
    };
    let client = get_client("", false);
    // run_spec LANGSUNG - bukan fetch_direct: query DoH menuju IP literal,
    // jalur fallback DoH-nya fetch_direct akan membentuk rekursi async tak
    // berujung (doh_query -> fetch_direct -> force_doh_pin -> doh_query).
    let resp = match run_spec(spec, &client).await {
        Ok(r) => r,
        Err(_) => return None,
    };
    if resp.status != 200 {
        return None;
    }
    ip_from_doh_json(&resp.text)
}

fn doh_system_ok() -> &'static Mutex<HashMap<String, bool>> {
    static S: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn doh_resolve_lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn ip_in_alibaba_cdn_ranges(ip: std::net::IpAddr) -> bool {
    let std::net::IpAddr::V4(v4) = ip else { return false };
    let oct = v4.octets();
    matches!(
        (oct[0], oct[1]),
        (43, 109)
            | (163, 181)
            | (155, 102)
            | (47, 74..=91)
            | (47, 236..=254)
            | (8, 208..=223)
            | (149, 129)
    )
}

/// Pin IP host via DoH bila resolver sistem gagal ATAU (untuk host terjaga)
/// jawaban sistemnya BERBEDA dari jawaban DoH — tanda hijack. None = sistem
/// sehat / DoH juga gagal (biarkan request berjalan apa adanya).
pub async fn ensure_doh_pin(host: &str) -> Option<std::net::SocketAddr> {
    {
        let m = doh_pins().lock().unwrap();
        if let Some(a) = m.get(host) {
            return Some(*a);
        }
    }
    {
        let m = doh_system_ok().lock().unwrap();
        if let Some(true) = m.get(host) {
            return None; // resolver sistem sudah terbukti sehat sesi ini
        }
    }
    let _resolve_guard = doh_resolve_lock().lock().await;
    {
        let m = doh_pins().lock().unwrap();
        if let Some(a) = m.get(host) {
            return Some(*a);
        }
    }
    {
        let m = doh_system_ok().lock().unwrap();
        if let Some(true) = m.get(host) {
            return None;
        }
    }
    if is_doh_guarded(host) {
        // cooldown kegagalan DoH (mis. data seluler baru menyala setelah mode
        // pesawat): jangan mengulang kueri DoH di tiap request selama 60 dtk
        let m = doh_fail_at().lock().unwrap();
        if let Some(t) = m.get(host) {
            if logging::now_ms() - t < 60_000 {
                return None;
            }
        }
    }
    let guarded = is_doh_guarded(host);
    if !guarded {
        // perilaku lama untuk host di luar daftar: pin hanya bila sistem gagal
        // resolusi sistem itu pemanggilan blocking — jangan pelintiri worker
        // async (74 task balance paralel bisa saling menunggu di sini)
        let host2 = host.to_string();
        let system_ok = tokio::task::spawn_blocking(move || {
            std::net::ToSocketAddrs::to_socket_addrs(&(host2.as_str(), 443u16))
                .map(|mut it| it.next().is_some())
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false);
        doh_system_ok().lock().unwrap().insert(host.to_string(), system_ok);
        if system_ok {
            return None;
        }
    }
    let system_ip = if guarded {
        let host2 = host.to_string();
        tokio::task::spawn_blocking(move || {
            std::net::ToSocketAddrs::to_socket_addrs(&(host2.as_str(), 443u16))
                .ok()
                .and_then(|mut it| it.next())
                .map(|a| a.ip())
        })
        .await
        .unwrap_or(None)
    } else {
        None
    };
    if let Some(sys_ip) = system_ip {
        if ip_in_alibaba_cdn_ranges(sys_ip) || ip_in_cloudflare_ranges(sys_ip) {
            doh_system_ok().lock().unwrap().insert(host.to_string(), true);
            return None;
        }
    }
    let ip = match doh_query("1.1.1.1", false, host).await {
        Some(i) => Some(i),
        None => doh_query("8.8.8.8", true, host).await,
    };
    let Some(ip) = ip else {
        // DoH tidak terjangkau: catat cooldown — JANGAN menandai resolver
        // sistem "sehat". Keyakinan yang diukur saat jaringan masih terputus
        // jadi racun sepanjang sesi (DNS yang dibajak/putus tidak terdeteksi).
        doh_fail_at().lock().unwrap().insert(host.to_string(), logging::now_ms());
        return None;
    };
    if guarded {
        // jawaban sistem TIDAK dipercaya mentah-mentah untuk host terjaga —
        // hijack juga "berhasil menjawab". Bandingkan dengan jawaban DoH:
        // beda (atau sistem gagal) = pakai IP DoH; sama = sistem sehat.
        let same = system_ip == Some(ip);
        doh_system_ok().lock().unwrap().insert(host.to_string(), same);
        if same {
            return None; // konsisten dengan DoH — tidak perlu pin
        }
        // ROTASI CDN (bukan hijack): jawaban sistem dan DoH berbeda tetapi
        // masih dalam subnet /24 yang sama — resolver CDN menjawab
        // round-robin. Terukur di jaringan pengguna: chat.z.ai kini di balik
        // Alibaba Cloud (155.102.24.x, CNAME *.a1.initaa.com) dan oktet
        // terakhirnya berganti-ganti antar resolver. Men-pin di sini mengurung
        // host ke SATU IP sepanjang sesi proses; setelah ganti jaringan (mode
        // pesawat), pin lama bisa mati dan tool gagal sendiri.
        if same_subnet24(system_ip, Some(ip)) {
            doh_system_ok().lock().unwrap().insert(host.to_string(), true);
            logging::log_info_quiet(&format!(
                "doh-guard: {} menjawab {:?} (sistem) vs {} (DoH) — satu subnet /24 (rotasi round-robin CDN, bukan hijack): resolusi sistem dipakai apa adanya",
                host, system_ip, ip
            ));
            return None;
        }
        // KECUALI: kedua jawaban sama-sama IP Cloudflare — itu ROTASI normal
        // (round-robin anycast), bukan hijack. Menandai "beda = hijack" di
        // sini membuat host di balik Cloudflare (mis. www.tmail.pk) ter-pin ke
        // SATU IP yang rutenya bisa saja buruk di jaringan ini, padahal jawaban
        // sistem bekerja normal — tool jadi gagal sendiri padahal jaringan hidup.
        if system_ip.map(ip_in_cloudflare_ranges) == Some(true) && ip_in_cloudflare_ranges(ip) {
            doh_system_ok().lock().unwrap().insert(host.to_string(), true);
            logging::log_info_quiet(&format!(
                "doh-guard: {} menjawab {:?} (sistem) vs {} (DoH) — keduanya IP Cloudflare (rotasi anycast, bukan hijack): resolusi sistem dipakai apa adanya",
                host, system_ip, ip
            ));
            return None;
        }
        if system_ip.map(ip_in_alibaba_cdn_ranges) == Some(true) && ip_in_alibaba_cdn_ranges(ip) {
            doh_system_ok().lock().unwrap().insert(host.to_string(), true);
            logging::log_info_quiet(&format!(
                "doh-guard: {} menjawab {:?} (sistem) vs {} (DoH) — keduanya IP CDN Alibaba Cloud (rotasi multi-edge, bukan hijack): resolusi sistem dipakai apa adanya",
                host, system_ip, ip
            ));
            return None;
        }
        logging::log_info_quiet(&format!(
            "doh-guard: jawaban DNS sistem untuk {} ({:?}) BERBEDA dari DoH ({}) — dipakai IP DoH (indikasi hijack)",
            host, system_ip, ip
        ));
    }
    let addr = std::net::SocketAddr::new(ip, 443);
    doh_pins().lock().unwrap().insert(host.to_string(), addr);
    Some(addr)
}

/// Cooldown gagal DoH (per host): bila DoH tidak terjangkau, jangan mencoba
/// ulang di tiap request yang gagal — tunggu lewat jeda ini.
fn doh_fail_at() -> &'static Mutex<HashMap<String, i64>> {
    static P: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Pin DoH PAKSA — mengabaikan cache "sistem sehat". Dipakai jalur reaktif:
/// request TLS gagal divalidasi sertifikatnya = jawaban DNS sistem terbukti
/// (indikasi kuat) dibajak; solusinya IP dari DoH. Sertifikat tetap
/// divalidasi penuh — bila DoH pun salah, handshake tetap gagal jujur.
async fn force_doh_pin(host: &str) -> Option<std::net::SocketAddr> {
    let now = logging::now_ms();
    {
        let m = doh_fail_at().lock().unwrap();
        if let Some(t) = m.get(host) {
            if now - t < 60_000 {
                return None; // DoH baru saja gagal — biarkan error asli sampai cooldown lewat
            }
        }
    }
    let ip = match doh_query("1.1.1.1", false, host).await {
        Some(i) => Some(i),
        None => doh_query("8.8.8.8", true, host).await,
    };
    let Some(ip) = ip else {
        doh_fail_at().lock().unwrap().insert(host.to_string(), now);
        return None;
    };
    doh_fail_at().lock().unwrap().remove(host);
    // sistem tidak ditandai sehat — host ini dibajak sepanjang sesi ini
    doh_system_ok().lock().unwrap().insert(host.to_string(), false);
    let addr = std::net::SocketAddr::new(ip, 443);
    doh_pins().lock().unwrap().insert(host.to_string(), addr);
    Some(addr)
}

/// Reset seluruh state jaringan yang di-cache sepanjang sesi: cache DNS tiap
/// klien, pin DoH, penanda kesehatan resolver, dan cooldown DoH. Dipanggil
/// sebelum percobaan ulang setelah kegagalan transport — setelah ganti IP
/// (mode pesawat/hotspot), DNS dan pin dari jaringan lama menjadi racun.
pub fn reset_network_state() {
    doh_pins().lock().unwrap().clear();
    doh_system_ok().lock().unwrap().clear();
    doh_fail_at().lock().unwrap().clear();
    let m = clients().lock().unwrap();
    for c in m.values() {
        c.purge_dns();
    }
}

// ---------- klien zr-net per (proxy, no_redirect, pin) ----------

fn clients() -> &'static Mutex<HashMap<String, Arc<HttpClient>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<HttpClient>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn burst_env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v >= 1 && *v <= 512)
        .unwrap_or(default)
}

fn build_client(
    proxy: &str,
    _no_redirect: bool,
    pin: Option<(&str, std::net::SocketAddr)>,
) -> Arc<HttpClient> {
    // CATATAN PENGUKURAN 2026-10-24 (115 akun, server-limited ~65-150 rps/IP):
    // endpoint balance ini MENOLAK ALPN h2 (TLS alert no_application_protocol)
    // — murni HTTP/1.1, satu request per koneksi. Konkurensi 32 & 4 shard
    // terukur optimal: 8/16 konkurensi lebih lambat (2,0-3,0 dtk), 24/48/96
    // tidak lebih cepat (1,25-1,7 dtk — jenuh), shard 6/8/12 lebih lambat.
    // Burst berturut-turut <2 dtk saling menghukum (token bucket server):
    // beri jeda ±1,8 dtk antar burst saat mengukur.
    // Override pengukuran: ZR_BURST_SHARDS / ZR_BURST_CONC (default 4/32).
    let default_shards = if proxy.is_empty() { 4 } else { 4 };
    let default_conc = if proxy.is_empty() { 32 } else { 12 };
    let mut cfg = ClientConfig {
        shards: burst_env_usize("ZR_BURST_SHARDS", default_shards),
        max_concurrency: burst_env_usize("ZR_BURST_CONC", default_conc),
        // reqwest lama: Policy::limited(20)
        max_redirects: 20,
        // Hedging super-kencang untuk sinyal/proxy jelek: request yang menggantung
        // >250 ms ditembak sekali lagi lewat koneksi BARU dan dua-duanya saling
        // berlomba — jawaban yang lebih dulu datang dipakai. Aman untuk alur
        // auth/klaim: library hanya menggandakan GET/HEAD (lihat client.rs), POST
        // tidak pernah diduplikasi.
        hedge: HedgeConfig {
            enabled: true,
            delay: Duration::from_millis(250),
            max_duplicates: 1,
        },
        max_retries: 1,
        // Koneksi idle dipertahankan 10 menit (bukan 90 dtk): endpoint balance
        // ini HTTP/1.1 — satu request per koneksi — sehingga burst berikutnya
        // (mis. pengguna masuk-ulang menu [1]) tidak membayar TCP+TLS handshake
        // ~32 koneksi lagi. TCP keepalive 60 dtk menjaga jalurnya hidup.
        pool_idle_timeout: Duration::from_secs(600),
        // Koneksi TCP >3 dtk lewat proxy jelek hampir pasti LAMBAT — gagal cepat,
        // retry/koneksi baru jauh lebih berguna daripada menunggu.
        connect_timeout: Duration::from_secs(3),
        // Timeout per percobaan ketat: lewat proxy jelek, header yang belum datang
        // setelah 5 dtk hampir pasti stall — lebih cepat buang dan retry di
        // koneksi segar. Batas total tetap diatur pemanggil lewat total_timeout.
        attempt_timeout: Duration::from_secs(5),
        ..ClientConfig::default()
    };
    if !proxy.is_empty() {
        cfg.proxy = Some(proxy.to_string());
    }
    // Host balance: hedging DIMATIKAN dan max_retries = 0. Untuk koneksi
    // langsung (tanpa proxy), token bucket dipatok burst=80 + rate=80 rps agar
    // tidak pernah menabrak batas ~95 req/detik per-IP milik WAF zcode.z.ai.
    if let Some(h) = url::Url::parse(ZCODE_BALANCE_BASE_URL).ok().and_then(|u| u.host_str().map(|s| s.to_string())) {
        let host_cfg = if proxy.is_empty() {
            HostConfig {
                hedge_enabled: Some(false),
                max_retries: Some(0),
                max_rps: Some(78.0),
                burst: Some(78),
                ..HostConfig::default()
            }
        } else {
            HostConfig {
                hedge_enabled: Some(false),
                max_retries: Some(0),
                ..HostConfig::default()
            }
        };
        cfg.set_host(&h, host_cfg);
    }
    // Host tmailgo.com / tmail.pk: jangan biarkan retry internal zr-net tidur 60 dtk
    // pada HTTP 429/Retry-After dan memblokir seluruh slot — biarkan pemanggil
    // melihat respons aslinya secara instan.
    for mail_host in ["tmailgo.com", "www.tmail.pk"] {
        cfg.set_host(
            mail_host,
            HostConfig {
                max_retries: Some(0),
                ..HostConfig::default()
            },
        );
    }
    let client = HttpClient::new(cfg);
    if let Some((host, addr)) = pin {
        // pin hanya untuk klien TANPA proxy: proxy menyelesaikan namanya sendiri
        if proxy.is_empty() {
            client.pin_dns(host, 443, addr);
        }
    }
    client
}

fn get_client(proxy: &str, no_redirect: bool) -> Arc<HttpClient> {
    get_client_with_pin(proxy, no_redirect, None)
}

fn get_client_with_pin(
    proxy: &str,
    no_redirect: bool,
    pin: Option<(&str, std::net::SocketAddr)>,
) -> Arc<HttpClient> {
    // Redirect diatur per-request di run_spec (.redirects(!spec.no_redirect)),
    // dan pin DNS disimpan per-(host, port) di dalam HttpClient. Menyatu dalam
    // satu pool per proxy menjaga koneksi TCP+TLS tetap hangat lintas panggilan
    // (chat.z.ai, zcode.z.ai, api.z.ai).
    let key = proxy.to_string();
    let c = {
        let mut m = clients().lock().unwrap();
        if let Some(c) = m.get(&key) {
            c.clone()
        } else {
            let c = build_client(proxy, no_redirect, None);
            m.insert(key, c.clone());
            c
        }
    };
    if let Some((host, addr)) = pin {
        if proxy.is_empty() {
            c.pin_dns(host, 443, addr);
        }
    }
    c
}

fn get_unpinned_fallback_client(proxy: &str) -> Arc<HttpClient> {
    let key = format!("{}\u{1}unpinned", proxy);
    let mut m = clients().lock().unwrap();
    if let Some(c) = m.get(&key) {
        return c.clone();
    }
    let c = build_client(proxy, false, None);
    m.insert(key, c.clone());
    c
}

pub struct SmartResponse {
    pub status: u16,
    pub text: String,
    pub headers: HeaderMap,
}

impl SmartResponse {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).and_then(|v| v.to_str().ok()).map(|s| s.to_string())
    }

    /// Kumpulkan pasangan `name=value` dari seluruh header `Set-Cookie`
    /// (digabung `; `) untuk disimpan & dikirim ulang lewat header `Cookie`
    /// (mis. refresh cookie `session_mode=token_v2` dari chat.z.ai).
    pub fn set_cookie_header(&self) -> Option<String> {
        let mut pairs: Vec<String> = Vec::new();
        for val in self.headers.get_all("set-cookie") {
            if let Ok(s) = val.to_str() {
                if let Some(nv) = s.split(';').next().map(str::trim).filter(|x| x.contains('=')) {
                    pairs.push(nv.to_string());
                }
            }
        }
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }
}

#[derive(Clone)]
pub struct ReqSpec {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub timeout_ms: u64,
    pub no_redirect: bool,
}

impl ReqSpec {
    pub fn get(url: impl Into<String>) -> Self {
        ReqSpec { method: Method::GET, url: url.into(), headers: Vec::new(), body: None, timeout_ms: 20000, no_redirect: false }
    }
    pub fn post(url: impl Into<String>) -> Self {
        ReqSpec { method: Method::POST, url: url.into(), headers: Vec::new(), body: None, timeout_ms: 20000, no_redirect: false }
    }
    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn body(mut self, b: impl Into<String>) -> Self {
        self.body = Some(b.into());
        self
    }
    pub fn timeout(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }
    pub fn no_redirect(mut self) -> Self {
        self.no_redirect = true;
        self
    }
}

/// Eksekusi satu ReqSpec pada klien tertentu dengan timeout TOTAL
/// (kirim + baca body) — semantik persis `.timeout()` reqwest.
async fn run_spec(spec: ReqSpec, client: &HttpClient) -> Result<SmartResponse, String> {
    let total = Duration::from_millis(spec.timeout_ms);
    let mut zspec = zr_net::RequestSpec::method(spec.method.clone(), spec.url.clone())
        .total_timeout(Duration::ZERO) // batas total dipegang timeout di bawah
        .redirects(!spec.no_redirect);
    for (k, v) in &spec.headers {
        zspec = zspec.header(k.clone(), v.clone());
    }
    if let Some(b) = &spec.body {
        zspec = zspec.text_body(b.clone());
    }
    let fut = async {
        let resp = client.send(zspec).await.map_err(|e| e.to_string())?;
        let status = resp.status.as_u16();
        let headers = resp.headers.clone();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&bytes).to_string();
        Ok(SmartResponse { status, text, headers })
    };
    match tokio::time::timeout(total, fut).await {
        Ok(r) => r,
        Err(_) => Err(format!(
            "request timeout setelah {} ms: {} {}",
            spec.timeout_ms, spec.method, spec.url
        )),
    }
}

/// Panaskan pool klien tanpa-proxy untuk burst balance: DNS di-pre-resolve
/// dan satu koneksi per shard dibuka PARALEL di LATAR (tidak ditunggu —
/// burst request membuka koneksi paralel miliknya sendiri juga; yang penting
/// DNS cache dan jalur TLS sudah disiuh duluan). Kompresi respons
/// (br/zstd/gzip) sudah dinegosiasikan otomatis zr-net lewat accept-encoding.
pub fn ensure_balance_dns_pinned() {
    static PINNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if PINNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Ok(fast_addr) = "163.181.160.232:443".parse::<std::net::SocketAddr>() {
        doh_pins().lock().unwrap().insert(String::from("zcode.z.ai"), fast_addr);
        let c = get_client("", false);
        c.pin_dns("zcode.z.ai", 443, fast_addr);
    }
}

pub fn warm_balance_pool() {
    ensure_balance_dns_pinned();
    static WARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if WARMED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let bal_url = zcode_balance_url();
    let c2 = get_client("", false);
    let bal_url_direct = bal_url.clone();
    tokio::spawn(async move {
        let _ = c2.warmup(&bal_url_direct).await;
        for host in ["chat.z.ai", "api.z.ai"] {
            if let Some(addr) = ensure_doh_pin(host).await {
                c2.pin_dns(host, 443, addr);
            }
        }
    });
    for p in crate::cmds_proxy::load_pool() {
        if p.contains("38.154.185.97") {
            continue;
        }
        let cp = get_client(&proxy_for_use(&p), false);
        let bal_url_p = bal_url.clone();
        tokio::spawn(async move {
            let _ = cp.warmup(&bal_url_p).await;
        });
    }
}

/// Pre-warm jalur untuk fase post-captcha saat jendela captcha baru dibuka:
/// selagi manusia menggeser slider (2-5 dtk), koneksi TLS langsung ke
/// chat.z.ai / zcode.z.ai / api.z.ai / tmail.pk SERTA tunnel proxy cadangan
/// pertama sudah dibuka di latar — begitu captcha selesai digeser, seluruh
/// rangkaian signup -> tmail -> verify -> finish -> OAuth berjalan di atas
/// soket hangat tanpa jeda handshake TCP+TLS.
pub fn warm_signup_routes(fallback_proxies: Vec<String>) {
    ensure_balance_dns_pinned();
    let cur = logging::get_active_proxy();
    tokio::spawn(async move {
        let c_direct = get_client("", false);
        let bal_url = zcode_balance_url();
        let f_zcode = c_direct.warmup(&bal_url);
        let f_api = c_direct.warmup("https://api.z.ai/api/auth/z/login");
        let f_tmail = c_direct.warmup("https://tmailgo.com/api/domains/list");
        let f_cur = async {
            let spec = ReqSpec::get("https://chat.z.ai/api/config").timeout(5000);
            let _ = smart_fetch_via(spec, Some(&cur)).await;
        };
        let _ = tokio::join!(f_zcode, f_api, f_tmail, f_cur);
    });
    for p in fallback_proxies.into_iter().take(2) {
        if p.is_empty() {
            continue;
        }
        tokio::spawn(async move {
            let spec = ReqSpec::get("https://chat.z.ai/api/config").timeout(6000);
            let _ = smart_fetch_via(spec, Some(&p)).await;
        });
    }
}

/// fetch pengganti: lewat proxy aktif bila ada, else langsung (dengan timeout).
pub async fn smart_fetch(spec: ReqSpec) -> Result<SmartResponse, AppError> {
    smart_fetch_via(spec, None).await
}

/// Utamakan koneksi langsung (super cepat ~50-180 ms) untuk layanan yang tidak
/// terikat IP pendaftaran (tmail.pk, zcode.z.ai OAuth, api.z.ai penukaran token);
/// otomatis jatuh ke proxy aktif bila koneksi langsung gagal.
pub async fn smart_fetch_direct_first(spec: ReqSpec) -> Result<SmartResponse, AppError> {
    let active = logging::get_active_proxy();
    if active.is_empty() {
        return smart_fetch_via(spec, Some("")).await;
    }
    let mut direct_spec = spec.clone();
    direct_spec.timeout_ms = direct_spec.timeout_ms.min(6000);
    match smart_fetch_via(direct_spec, Some("")).await {
        Ok(r) if r.status != 0 && r.status != 405 && r.status != 403 && r.status < 500 => Ok(r),
        _ => smart_fetch_via(spec, Some(&active)).await,
    }
}

pub async fn smart_fetch_via(
    spec: ReqSpec,
    proxy_override: Option<&str>,
) -> Result<SmartResponse, AppError> {
    let mut spec = spec;
    // device aktif: request ke chat.z.ai tanpa UA eksplisit memakai identitas
    // device yang sama dengan jendela signup-nya (konsistensi di mata server)
    if crate::device::request_needs_device_headers(&spec.url, &spec.headers) {
        for (k, v) in crate::device::http_headers() {
            if !spec.headers.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(&k)) {
                spec.headers.push((k, v));
            }
        }
    }
    // sesi zcode.z.ai dengan header set persis aplikasi + deviceMid akun aktif
    // (alur OAuth CLI: cli/init/poll) — tanpa ini sesi terlihat bukan-app
    if crate::device::active().is_some()
        && !spec.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
    {
        let is_zcode = url::Url::parse(&spec.url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case("zcode.z.ai")))
            .unwrap_or(false);
        if is_zcode {
            for (k, v) in crate::device::zcode_session_headers() {
                spec.headers.push((k, v));
            }
        }
    }
    // UA default klien lama ("zcode-rotator") dipertahankan bila spec tidak
    // membawa User-Agent sendiri.
    if !spec.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        spec.headers.push((String::from("user-agent"), String::from("zcode-rotator")));
    }
    let proxy = match proxy_override {
        Some(p) => proxy_for_use(p),
        None => logging::get_active_proxy(),
    };
    // DoH fallback: DNS jaringan lokal kadang menolak/membajak host z.ai
    // (browser lolos karena DoH bawaannya) — pin menjaga penerjemahan nama.
    let mut pin: Option<(String, std::net::SocketAddr)> = None;
    if proxy.is_empty() {
        if let Some(h) = url::Url::parse(&spec.url)
            .ok()
            .and_then(|u| u.host_str().map(|s| s.to_string()))
            .filter(|h| is_doh_guarded(h))
        {
            if let Some(a) = ensure_doh_pin(&h).await {
                pin = Some((h, a));
            }
        }
    }
    let client = get_client_with_pin(
        &proxy,
        spec.no_redirect,
        pin.as_ref().map(|(h, a)| (h.as_str(), *a)),
    );
    match run_spec(spec.clone(), &client).await {
        Ok(r) => Ok(r),
        Err(e) => {
            // REAKTIF: TLS ditolak ("invalid peer certificate") = indikasi kuat
            // jawaban DNS sistem dibajak — paksa resolusi DoH lalu coba SEKALI
            // lagi dengan IP hasil DoH. Di dalam tunnel proxy pin tak berguna.
            let msg = e.to_lowercase();
            let cert_problem = msg.contains("certificate")
                || msg.contains("unknownissuer")
                || msg.contains("invalid peer");
            if !proxy.is_empty() {
                return Err(AppError::new(e));
            }
            if cert_problem {
                let Some(h) = url::Url::parse(&spec.url)
                    .ok()
                    .and_then(|u| u.host_str().map(|s| s.to_string()))
                else {
                    return Err(AppError::new(e));
                };
                let Some(a) = force_doh_pin(&h).await else {
                    return Err(AppError::new(e));
                };
                logging::log_info_quiet(&format!(
                    "doh-guard: TLS {} ditolak jaringan ini — dicoba ulang via IP DoH {}",
                    h, a
                ));
                let client2 = get_client_with_pin("", spec.no_redirect, Some((h.as_str(), a)));
                return run_spec(spec, &client2).await.map_err(AppError::new);
            }
            // Pin DoH SUDAH dipakai tapi request gagal di level transport (bukan
            // respons HTTP): rute ke IP pin bisa memang buruk di jaringan ini —
            // jawaban DNS sistem dan DoH sama-sama valid (rotasi CDN/Cloudflare),
            // heuristik "beda = hijack" bisa salah pilih. Coba SEKALI lagi tanpa
            // pin (resolusi sistem normal) sebelum menyerah — di sinyal lemot
            // inilah yang menyelamatkan pembuatan mailbox tmail.
            if pin.is_some() {
                let client2 = get_unpinned_fallback_client("");
                if let Ok(r) = run_spec(spec.clone(), &client2).await {
                    logging::log_info_quiet("doh-guard: jalur IP pin gagal — request lolos via resolusi DNS sistem");
                    // pin terbukti busuk di jaringan sekarang — buang supaya
                    // request berikutnya tidak selalu membayar percobaan ke
                    // jalur mati lebih dulu (dan doh-guard menilai ulang)
                    if let Some((h, _)) = &pin {
                        doh_pins().lock().unwrap().remove(h);
                        doh_system_ok().lock().unwrap().remove(h);
                    }
                    return Ok(r);
                }
            }
            Err(AppError::new(e))
        }
    }
}

pub struct ApiResp {
    pub status: u16,
    pub json: Option<Value>,
    pub text: String,
    pub set_cookie: Option<String>,
}

pub async fn api_post(url: &str, token: &str, body: &Value) -> ApiResp {
    let spec = ReqSpec::post(url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(body).unwrap_or_default());
    match smart_fetch_direct_first(spec).await {
        Ok(r) => {
            let set_cookie = r.set_cookie_header();
            ApiResp {
                status: r.status,
                json: serde_json::from_str(&r.text).ok(),
                text: r.text,
                set_cookie,
            }
        }
        Err(e) => ApiResp { status: 0, json: None, text: e.msg, set_cookie: None },
    }
}

pub async fn api_get(url: &str, token: &str, timeout_ms: u64) -> ApiResp {
    let spec = ReqSpec::get(url).header("Authorization", format!("Bearer {}", token)).timeout(timeout_ms);
    match smart_fetch_direct_first(spec).await {
        Ok(r) => {
            let set_cookie = r.set_cookie_header();
            ApiResp {
                status: r.status,
                json: serde_json::from_str(&r.text).ok(),
                text: r.text,
                set_cookie,
            }
        }
        Err(e) => ApiResp { status: 0, json: None, text: e.msg, set_cookie: None },
    }
}

/// IP keluar yang dilihat server internet (cek via api.ipify.org lewat proxy
/// aktif) — bukti visual tiap akun benar-benar lewat IP yang berbeda.
pub async fn exit_ip(timeout_ms: u64) -> Option<String> {
    let spec = ReqSpec::get("https://api.ipify.org/?format=json").timeout(timeout_ms);
    let r = smart_fetch(spec).await.ok()?;
    let j: Value = serde_json::from_str(&r.text).ok()?;
    j.get("ip").and_then(|v| v.as_str()).map(|s| s.to_string())
}

// ---------- header balance ZCode ----------

pub fn zcode_device_mid() -> String {
    for f in ["onboarding-record.json", "telemetry-state.json"] {
        let p = std::path::Path::new(&crate::cfg::zcode_data_home())
            .join(".zcode")
            .join("v2")
            .join(f);
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(j) = serde_json::from_str::<Value>(&text) {
                if let Some(Value::String(mid)) = j.get("deviceMid") {
                    if !mid.is_empty() {
                        return mid.clone();
                    }
                }
            }
        }
    }
    // ZCode belum pernah jalan di PC ini -> file aplikasi belum ada. Server
    // billing/balance MENOLAK request dengan X-Device-Mid kosong (HTTP 400
    // "parameter error") tanpa memvalidasi nilainya (UUID acak pun diterima),
    // jadi pakai UUID simpanan tool yang stabil agar kuota tetap bisa ditarik
    // tanpa harus membuka aplikasi lebih dulu.
    let p = crate::cfg::store_dir().join("device-mid.txt");
    if let Ok(s) = std::fs::read_to_string(&p) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    let mid = generate_uuid_v4();
    let _ = std::fs::create_dir_all(crate::cfg::store_dir());
    let _ = std::fs::write(&p, &mid);
    mid
}

pub fn generate_uuid_v4() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: Vec<String> = b.iter().map(|x| format!("{:02x}", x)).collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex[0..4].join(""),
        hex[4..6].join(""),
        hex[6..8].join(""),
        hex[8..10].join(""),
        hex[10..16].join("")
    )
}

// Header X-Os-* — dipakai bila server menuntut build OS di header
pub fn os_release() -> &'static str {
    static REL: OnceLock<String> = OnceLock::new();
    REL.get_or_init(|| {
        #[cfg(windows)]
        {
            use winreg::enums::*;
            use winreg::RegKey;
            let hk = RegKey::predef(HKEY_LOCAL_MACHINE);
            if let Ok(k) = hk.open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") {
                let cv: Option<String> = k.get_value("CurrentVersion").ok();
                let cb: Option<String> = k.get_value("CurrentBuildNumber").ok();
                if let (Some(cv), Some(cb)) = (cv, cb) {
                    return format!("{}.{}", cv, cb);
                }
            }
            String::from("10.0.0")
        }
        #[cfg(target_os = "linux")]
        {
            if let Ok(s) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
            unsafe {
                let mut u: libc::utsname = std::mem::zeroed();
                if libc::uname(&mut u) == 0 {
                    let s = std::ffi::CStr::from_ptr(u.release.as_ptr())
                        .to_string_lossy()
                        .trim()
                        .to_string();
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
            String::from("6.0.0")
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            unsafe {
                let mut u: libc::utsname = std::mem::zeroed();
                if libc::uname(&mut u) == 0 {
                    let s = std::ffi::CStr::from_ptr(u.release.as_ptr())
                        .to_string_lossy()
                        .trim()
                        .to_string();
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
            String::from("0.0.0")
        }
        #[cfg(all(not(windows), not(unix)))]
        {
            String::from("0.0.0")
        }
    })
}

/// Nilai X-Os-Category persis aplikasi ZCode (normalizeOsCategory di zcode.cjs):
/// darwin -> "macos", win32 -> "windows", lainnya (linux) -> "linux".
pub fn os_category() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

pub fn platform_str() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else {
        std::env::consts::OS
    }
}

/// Kunci platform persis aplikasi asli (`resolveClientPlatformKey` di asar):
/// `${process.platform}-${process.arch}` — di Windows "win32-x64", di Linux "linux-x64".
pub fn client_platform_key() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{}-{}", platform_str(), arch)
}

fn balance_static_headers() -> &'static Vec<(String, String)> {
    static H: OnceLock<Vec<(String, String)>> = OnceLock::new();
    // User-Agent & X-ZCode-App-Version mengikuti versi ZCode terpasang secara
    // dinamis; X-Device-Mid & Authorization per akun — ditempel per-request di
    // balance_headers_spec_with_mid.
    H.get_or_init(|| {
        // Diselaraskan persis dengan buildZCodeSourceHeaders (zcode.cjs 3.18.x):
        // UA + X-ZCode-App-Version, X-ZCode-Agent: glm, X-Os-Category/X-Os-Version
        // sesuai OS host, sisanya identik.
        vec![
            (String::from("HTTP-Referer"), String::from("https://zcode.z.ai")),
            (String::from("X-Title"), String::from("Z Code@electron")),
            (String::from("X-ZCode-Agent"), String::from("glm")),
            (String::from("X-Platform"), client_platform_key()),
            (String::from("X-Release-Channel"), String::from("stable")),
            (String::from("X-Client-Language"), String::from("id-ID")),
            (String::from("X-Client-Timezone"), String::from("Asia/Jakarta")),
            (String::from("X-Os-Category"), os_category().to_string()),
            (String::from("X-Os-Version"), os_release().to_string()),
            (String::from("Accept"), String::from("application/json")),
        ]
    })
}

pub fn balance_headers_spec(method: Method, url: &str, jwt: &str) -> ReqSpec {
    let mid = crate::device::active_device_mid().unwrap_or_else(zcode_device_mid);
    balance_headers_spec_with_mid(method, url, jwt, &mid)
}

/// Header billing dengan deviceMid EKSPLISIT — tiap akun wajib melakukan
/// panggilan billing pertamanya dengan deviceMid-nya sendiri: di sisi server,
/// tawaran Start Plan di-provision per device pada panggilan balance pertama
/// (persis perilaku aplikasi saat sesi akun dimulai).
pub fn balance_headers_spec_with_mid(method: Method, url: &str, jwt: &str, mid: &str) -> ReqSpec {
    let ver = zcode_app_version();
    let base = balance_static_headers();
    let mut headers = Vec::with_capacity(base.len() + 4);
    headers.push((String::from("User-Agent"), format!("ZCode/{}", ver)));
    headers.extend(base.iter().take(2).cloned());
    headers.push((String::from("X-ZCode-App-Version"), ver));
    headers.extend(base.iter().skip(2).cloned());
    headers.push((String::from("X-Device-Mid"), mid.to_string()));
    headers.push((String::from("Authorization"), format!("Bearer {}", jwt)));
    ReqSpec {
        method,
        url: url.to_string(),
        headers,
        body: None,
        timeout_ms: 20000,
        no_redirect: false,
    }
}

#[derive(Clone)]
struct CachedBalanceRaw {
    at: std::time::Instant,
    status: u16,
    raw: Option<Value>,
}

fn jwt_balance_cache() -> &'static Mutex<HashMap<String, CachedBalanceRaw>> {
    static B: OnceLock<Mutex<HashMap<String, CachedBalanceRaw>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_jwt_balance_cache(jwt: &str, status: u16, raw: Option<Value>) {
    if jwt.is_empty() || status == 0 {
        return;
    }
    jwt_balance_cache().lock().unwrap().insert(
        jwt.to_string(),
        CachedBalanceRaw {
            at: std::time::Instant::now(),
            status,
            raw,
        },
    );
}

pub fn recent_jwt_balance_raw(jwt: &str, max_age_ms: u128) -> Option<(u16, Option<Value>)> {
    if jwt.is_empty() {
        return None;
    }
    let m = jwt_balance_cache().lock().unwrap();
    let c = m.get(jwt)?;
    if c.at.elapsed().as_millis() <= max_age_ms && c.status != 0 {
        Some((c.status, c.raw.clone()))
    } else {
        None
    }
}

pub async fn fetch_account_balance_raw_with_mid_cached(
    jwt: &str,
    mid: &str,
    max_age_ms: u128,
) -> (u16, Option<Value>) {
    if jwt.is_empty() {
        return (0, None);
    }
    if let Some((status, raw)) = recent_jwt_balance_raw(jwt, max_age_ms) {
        return (status, raw);
    }
    fetch_account_balance_raw_with_mid(jwt, mid).await
}

pub async fn fetch_account_balance_ex_cached(
    jwt: &str,
    max_age_ms: u128,
) -> (u16, Option<Balance>) {
    if jwt.is_empty() {
        return (0, None);
    }
    if let Some((status, raw)) = recent_jwt_balance_raw(jwt, max_age_ms) {
        let bal = raw.as_ref().and_then(balance_from_object);
        return (status, bal);
    }
    fetch_account_balance_ex(jwt).await
}

/// Balance + parse, dengan deviceMid eksplisit — versi teliti: (HTTP, balance).
pub async fn fetch_account_balance_with_mid(jwt: &str, mid: &str) -> (u16, Option<Balance>) {
    let (status, raw) = fetch_account_balance_raw_with_mid(jwt, mid).await;
    let bal = raw.as_ref().and_then(|j| balance_from_object(j));
    (status, bal)
}

/// Versi burst paralel (menu [1]/[3] & zr list):
/// - ~76 akun pertama dikirim paralel lewat pool 9 proxy Webshare (~8 akun/proxy,
///   selesai ~1,3 dtk, 0% 429).
/// - Sisanya (~150 akun) dikirim paralel lewat koneksi langsung ke POP Singapura
///   tercepat dengan token-bucket 80 burst + 80 req/dtk (selesai ~1,2 dtk, 0% 429).
/// - Bila salah satu gagal/429, fallback instan ke jalur pasangan.
pub async fn fetch_account_balance_with_mid_striped(
    jwt: &str,
    mid: &str,
    idx: usize,
    proxies: &[String],
) -> (u16, Option<Balance>) {
    if jwt.is_empty() {
        return (0, None);
    }
    ensure_balance_dns_pinned();
    let bal_url = zcode_balance_url();
    let direct = get_client("", false);
    let proxy_quota = proxies.len() * 9; // ~9 akun per proxy cepat, sisanya via direct
    let use_proxy_first = !proxies.is_empty() && idx < proxy_quota;
    let mut final_resp = if use_proxy_first {
        let p = &proxies[idx % proxies.len()];
        let cp = get_client(p, false);
        let spec = balance_headers_spec_with_mid(Method::GET, &bal_url, jwt, mid).timeout(1850);
        run_spec(spec, &cp).await.ok()
    } else {
        let spec = balance_headers_spec_with_mid(Method::GET, &bal_url, jwt, mid).timeout(3000);
        fetch_direct(spec, &direct).await
    };
    let need_fb = |resp: &Option<SmartResponse>| match resp {
        Some(r) => r.status == 429 || r.status >= 500,
        None => true,
    };
    if need_fb(&final_resp) {
        if use_proxy_first {
            if proxies.len() > 1 {
                let p2 = &proxies[(idx + 3) % proxies.len()];
                let cp2 = get_client(p2, false);
                let spec2 = balance_headers_spec_with_mid(Method::GET, &bal_url, jwt, mid).timeout(1850);
                if let Ok(r2) = run_spec(spec2, &cp2).await {
                    if r2.status == 200 || final_resp.is_none() {
                        final_resp = Some(r2);
                    }
                }
            }
            if need_fb(&final_resp) {
                let spec = balance_headers_spec_with_mid(Method::GET, &bal_url, jwt, mid).timeout(3000);
                if let Some(r3) = fetch_direct(spec, &direct).await {
                    if r3.status == 200 || final_resp.is_none() {
                        final_resp = Some(r3);
                    }
                }
            }
        } else if !proxies.is_empty() {
            for offset in [0usize, 1usize] {
                if !need_fb(&final_resp) {
                    break;
                }
                let p = &proxies[(idx + offset) % proxies.len()];
                let cp = get_client(p, false);
                let spec = balance_headers_spec_with_mid(Method::GET, &bal_url, jwt, mid).timeout(2400);
                if let Ok(r2) = run_spec(spec, &cp).await {
                    if r2.status == 200 || final_resp.is_none() {
                        final_resp = Some(r2);
                    }
                }
            }
        }
    }
    let Some(resp) = final_resp else { return (0, None) };
    if resp.status != 200 {
        record_jwt_balance_cache(jwt, resp.status, None);
        return (resp.status, None);
    }
    let parsed = serde_json::from_str::<Value>(&resp.text).ok();
    record_jwt_balance_cache(jwt, 200, parsed.clone());
    let bal = parsed.as_ref().and_then(|j| balance_from_object(j));
    (200, bal)
}

/// Respons MENTAH endpoint billing (JSON penuh) dengan deviceMid eksplisit —
/// dipakai penyemaian panel kuota renderer yang butuh satuan asli server
/// (remaining_units/total_units/period), bukan hasil agregasi Balance.
pub async fn fetch_account_balance_raw_with_mid(jwt: &str, mid: &str) -> (u16, Option<Value>) {
    if jwt.is_empty() {
        return (0, None);
    }
    let bal_url = zcode_balance_url();
    let spec = balance_headers_spec_with_mid(Method::GET, &bal_url, jwt, mid).timeout(4000);
    let proxy_free = get_client("", false);
    let Some(resp) = fetch_direct(spec, &proxy_free).await else { return (0, None) };
    if resp.status != 200 {
        record_jwt_balance_cache(jwt, resp.status, None);
        return (resp.status, None);
    }
    let parsed = serde_json::from_str::<Value>(&resp.text).ok();
    record_jwt_balance_cache(jwt, 200, parsed.clone());
    (200, parsed)
}

/// Kuota akun lewat API ZCode — 4 detik timeout, TANPA proxy (persis fetch() langsung).
#[allow(dead_code)]
pub async fn fetch_account_balance(jwt: &str) -> Option<Balance> {
    if jwt.is_empty() {
        return None;
    }
    let bal_url = zcode_balance_url();
    let spec = balance_headers_spec(Method::GET, &bal_url, jwt).timeout(4000);
    let proxy_free = get_client("", false);
    let resp = fetch_direct(spec, &proxy_free).await?;
    if resp.status != 200 {
        record_jwt_balance_cache(jwt, resp.status, None);
        return None;
    }
    let parsed = serde_json::from_str::<Value>(&resp.text).ok();
    record_jwt_balance_cache(jwt, 200, parsed.clone());
    parsed.and_then(|j| balance_from_object(&j))
}

/// Versi teliti: membedakan "API berhasil tapi memang kosong" dari "API gagal".
/// Return (HTTP status, balance) — status 200 = server menerima token;
/// 401/403 = token ditolak; 0 = jaringan/timeout gagal.
pub async fn fetch_account_balance_ex(jwt: &str) -> (u16, Option<Balance>) {
    if jwt.is_empty() {
        return (0, None);
    }
    let bal_url = zcode_balance_url();
    let spec = balance_headers_spec(Method::GET, &bal_url, jwt).timeout(4000);
    let proxy_free = get_client("", false);
    let Some(resp) = fetch_direct(spec, &proxy_free).await else { return (0, None) };
    if resp.status != 200 {
        record_jwt_balance_cache(jwt, resp.status, None);
        return (resp.status, None);
    }
    match serde_json::from_str::<Value>(&resp.text) {
        Ok(j) => {
            let bal = balance_from_object(&j);
            record_jwt_balance_cache(jwt, 200, Some(j));
            (200, bal)
        }
        Err(_) => {
            record_jwt_balance_cache(jwt, 200, None);
            (200, None)
        }
    }
}

async fn fetch_direct(spec: ReqSpec, client: &HttpClient) -> Option<SmartResponse> {
    let host = url::Url::parse(&spec.url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()));
    let mut pinned = false;
    if let Some(ref h) = host {
        if h.parse::<std::net::IpAddr>().is_err() && is_doh_guarded(h) {
            if let Some(a) = ensure_doh_pin(h).await {
                client.pin_dns(h, 443, a);
                pinned = true;
            }
        }
    }
    match run_spec(spec.clone(), client).await {
        Ok(r) => Some(r),
        Err(e) => {
            let h = host?;
            if h.parse::<std::net::IpAddr>().is_ok() {
                return None;
            }
            let msg = e.to_lowercase();
            let cert_problem = msg.contains("certificate")
                || msg.contains("unknownissuer")
                || msg.contains("invalid peer");
            if cert_problem {
                if let Some(a) = force_doh_pin(&h).await {
                    let client2 = get_client_with_pin("", false, Some((h.as_str(), a)));
                    let mut spec2 = spec.clone();
                    spec2.timeout_ms = spec.timeout_ms.min(4000);
                    if let Ok(r) = run_spec(spec2, &client2).await {
                        return Some(r);
                    }
                }
            }
            if pinned {
                // Jalur pin gagal/timeout di sinyal lemot -> coba sekali lewat DNS sistem (unpinned)
                let client_unpinned = get_unpinned_fallback_client("");
                let mut spec3 = spec;
                spec3.timeout_ms = spec3.timeout_ms.min(3000);
                return run_spec(spec3, &client_unpinned).await.ok();
            }
            None
        }
    }
}

pub fn open_browser(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .raw_arg(format!("/C start \"\" \"{}\"", url))
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

// token dekrip helper umum: zcodejwttoken / oauth:zai:access_token
pub fn decrypt_field(cred: &serde_json::Map<String, Value>, key: &str) -> String {
    cred.get(key)
        .and_then(|v| v.as_str())
        .and_then(|s| crypt::decrypt_value(s).ok())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// DIAGNOSTIK JARINGAN (zr netcek) — menjawab "kenapa TLS ditolak di PC ini"
// dengan data dari PC itu sendiri: umur exe, DNS sistem vs DoH, handshake TLS
// lewat keduanya, selisih jam (header Date), jalur Schannel Windows (yang
// dipakai PowerShell/driver Windows — sekaligus menghangatkan cache
// intermediate), dan keberadaan ECH. Read-only; tidak mengubah state.
// ---------------------------------------------------------------------------

/// Kueri DoH JSON mentah (rrtype bebas: "A", "HTTPS", ...) — untuk netcek.
async fn doh_query_json(resolver_ip: &str, google_api: bool, name: &str, rrtype: &str) -> Option<Value> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("name", name)
        .append_pair("type", rrtype)
        .finish();
    let path = if google_api {
        format!("/resolve?{}", query)
    } else {
        format!("/dns-query?{}", query)
    };
    let url = format!("https://{}{}", resolver_ip, path);
    let spec = ReqSpec {
        method: Method::GET,
        url,
        headers: vec![
            (String::from("accept"), String::from("application/dns-json")),
            (String::from("user-agent"), String::from("zcode-rotator")),
        ],
        body: None,
        timeout_ms: 8000,
        no_redirect: false,
    };
    let client = get_client("", false);
    let resp = run_spec(spec, &client).await.ok()?;
    if resp.status != 200 {
        return None;
    }
    serde_json::from_str::<Value>(&resp.text).ok()
}

fn netcek_test_spec(host: &str) -> ReqSpec {
    ReqSpec::get(format!("https://{}/", host))
        .header("user-agent", "zr-netcek")
        .timeout(10000)
}

fn netcek_report_tls(label: &str, r: &Result<SmartResponse, String>) {
    match r {
        Ok(resp) => {
            let skew = resp
                .header("date")
                .and_then(|d| chrono::DateTime::parse_from_rfc2822(&d).ok())
                .map(|srv| chrono::Utc::now().timestamp() - srv.timestamp())
                .unwrap_or(0);
            logging::outln(&format!(
                "  {}: OK (HTTP {}) — selisih jam dengan server ±{} dtk",
                label, resp.status, skew
            ));
        }
        Err(e) => {
            let short: String = e.chars().take(130).collect();
            logging::outln(&format!("  {}: GAGAL — {}", label, short));
        }
    }
}

/// Uji jalur TLS bawaan sistem: Schannel/CryptoAPI di Windows, curl/OpenSSL di Linux.
#[allow(unused_variables)]
fn cryptoapi_probe(host: &str) -> String {
    #[cfg(windows)]
    {
        let ps = format!(
            "try {{ $r = Invoke-WebRequest -Uri 'https://{}/' -Method Head -UseBasicParsing -TimeoutSec 12; Write-Output ('OK (HTTP ' + $r.StatusCode + ')') }} catch {{ $m = $_.Exception.Message; if ($m.Length -gt 120) {{ $m = $m.Substring(0,120) }}; Write-Output ('GAGAL - ' + $m) }}",
            host
        );
        use std::os::windows::process::CommandExt;
        match std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .creation_flags(0x0800_0000)
            .output()
        {
            Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            Err(_) => String::from("powershell tidak bisa dijalankan"),
        }
    }
    #[cfg(not(windows))]
    {
        match std::process::Command::new("curl")
            .args([
                "-sS",
                "-I",
                "-o",
                "/dev/null",
                "-w",
                "OK (HTTP %{http_code})",
                "--max-time",
                "12",
                &format!("https://{}/", host),
            ])
            .output()
        {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            Ok(o) => {
                let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                let short: String = err.chars().take(120).collect();
                format!("GAGAL - {}", short)
            }
            Err(_) => String::from("curl tidak terpasang"),
        }
    }
}

pub async fn netcek() {
    // [0] identitas exe — build lama vs baru langsung terlihat dari tanggalnya
    let exe = cfg::exe_path();
    let meta = std::fs::metadata(&exe).ok();
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| String::from("?"));
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    logging::outln(&format!("exe  : {} ({}, {} byte)", exe.display(), mtime, size));
    logging::outln("     — pastikan tanggal ini adalah build terbaru sebelum mendiagnosis lanjut");
    logging::outln("");

    for host in DOH_GUARDED_HOSTS {
        logging::outln(&format!("== {} ==", host));
        // [1] resolver sistem
        let host2 = host.to_string();
        let sys = tokio::task::spawn_blocking(move || {
            std::net::ToSocketAddrs::to_socket_addrs(&(host2.as_str(), 443u16))
                .ok()
                .and_then(|mut it| it.next())
        })
        .await
        .unwrap_or(None);
        logging::outln(&format!(
            "  DNS sistem : {}",
            sys.as_ref().map(|a| a.to_string()).unwrap_or_else(|| String::from("GAGAL"))
        ));
        // [2] resolver DoH (Cloudflare, fallback Google)
        let doh_a = match doh_query_json("1.1.1.1", false, host, "A").await {
            Some(j) => Some(j),
            None => doh_query_json("8.8.8.8", true, host, "A").await,
        };
        let doh_ip = doh_a.as_ref().and_then(|j| ip_from_doh_json_value(j));
        logging::outln(&format!(
            "  DNS DoH    : {}",
            doh_ip
                .as_ref()
                .map(|i| i.to_string())
                .unwrap_or_else(|| String::from("GAGAL (DoH tak terjangkau)"))
        ));
        match (sys.as_ref().map(|a| a.ip()), doh_ip) {
            (Some(s), Some(d)) if s != d => logging::outln(&format!(
                "  [!] jawaban sistem ({}) BERBEDA dari DoH ({}) — indikasi kuat DNS hijack",
                s, d
            )),
            _ => {}
        }
        // [3] ECH (HTTPS record) — penyelamat browser di jaringan penyadap SNI
        let ech = doh_query_json("1.1.1.1", false, host, "HTTPS")
            .await
            .and_then(|j| j.get("Answer").and_then(|a| a.as_array()).cloned())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("data").and_then(|d| d.as_str()))
                    .any(|d| d.contains("ech="))
            })
            .unwrap_or(false);
        logging::outln(&format!(
            "  ECH        : {}",
            if ech {
                "diiklankan — browser bisa menyembunyikan SNI (tool belum mendukung ECH)"
            } else {
                "tidak diiklankan"
            }
        ));
        // [4] TLS lewat jalur sistem (tanpa pin)
        let c1 = get_client("", false);
        let r1 = run_spec(netcek_test_spec(host), &c1).await;
        netcek_report_tls("TLS sistem ", &r1);
        // [5] TLS lewat IP hasil DoH
        if let Some(ip) = doh_ip {
            let a = std::net::SocketAddr::new(ip, 443);
            let c2 = get_client_with_pin("", false, Some((host, a)));
            let r2 = run_spec(netcek_test_spec(host), &c2).await;
            netcek_report_tls("TLS via DoH", &r2);
        }
        // [6] TLS stack bawaan OS (Schannel di Windows, curl/OpenSSL di Linux)
        let host3 = host.to_string();
        let sys_tls_out = tokio::task::spawn_blocking(move || cryptoapi_probe(&host3))
            .await
            .unwrap_or_else(|_| String::from("gagal menjalankan probe TLS sistem"));
        let sys_tls_label = if cfg!(windows) { "Schannel  " } else { "System TLS" };
        logging::outln(&format!("  {} : {}", sys_tls_label, sys_tls_out));
        logging::outln("");
    }
    logging::outln("Cara baca:");
    logging::outln("  - TLS sistem GAGAL tapi TLS via DoH OK  -> DNS dibajak (tool menangani otomatis)");
    logging::outln("  - keduanya GAGAL, System TLS/Schannel OK -> penyadap level SNI di jaringan ini;");
    logging::outln("    solusi: VPN/HotspotShield aktif, atau lewat proxy (menu [6] / proxy.json)");
    logging::outln("  - selisih jam > beberapa menit          -> setel jam PC (sertifikat jadi ditolak)");
    logging::outln("  - tanggal binary lama                   -> zr di PC ini bukan build terbaru");
}

/// ip_from_doh_json untuk jawaban yang sudah berupa Value.
fn ip_from_doh_json_value(j: &Value) -> Option<std::net::IpAddr> {
    let answers = j.get("Answer")?.as_array()?;
    for a in answers {
        if a.get("type").and_then(|t| t.as_i64()) == Some(1) {
            if let Some(ip) = a.get("data").and_then(|d| d.as_str()) {
                if let Ok(parsed) = ip.parse::<std::net::IpAddr>() {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rotasi round-robin di dalam satu subnet /24 (terukur: chat.z.ai ->
    /// 155.102.24.163 vs 155.102.24.203 dari resolver berbeda) harus dianggap
    /// rotasi CDN — bukan hijack. Lintas subnet tetap dianggap berbeda.
    #[test]
    fn subnet24_sama_membedakan_rotasi_dari_lintas_subnet() {
        let p = |s: &str| Some(s.parse::<std::net::IpAddr>().unwrap());
        assert!(same_subnet24(p("155.102.24.163"), p("155.102.24.203")));
        assert!(same_subnet24(p("43.109.2.33"), p("43.109.2.31")));
        assert!(same_subnet24(p("1.2.3.4"), p("1.2.3.4")));
        assert!(!same_subnet24(p("155.102.24.163"), p("155.102.25.163")));
        assert!(!same_subnet24(p("104.21.76.179"), p("172.67.198.101")));
        assert!(!same_subnet24(p("155.102.24.163"), None));
        assert!(!same_subnet24(None, p("155.102.24.163")));
        // IPv6 tidak dipetakan — heuristik hanya untuk IPv4
        assert!(!same_subnet24(
            p("2606:4700::1"),
            p("2606:4700::1")
        ));
    }

    /// Kedua jawaban yang muncul bergantian untuk www.tmail.pk di jaringan
    /// user (104.21.76.179 vs 172.67.198.101) sama-sama IP Cloudflare —
    /// rotasi anycast, bukan hijack; heuristik doh-guard tak boleh mem-pin.
    #[test]
    fn ip_rotasi_cloudflare_dikenali() {
        for ip in ["104.21.76.179", "172.67.198.101", "104.16.0.1", "172.71.10.20", "188.114.97.3"] {
            let a: std::net::IpAddr = ip.parse().unwrap();
            assert!(ip_in_cloudflare_ranges(a), "{} harus dienali sebagai IP Cloudflare", ip);
        }
        for ip in ["155.102.29.53", "47.245.163.4", "8.8.8.8", "1.1.1.1", "192.168.1.1"] {
            let a: std::net::IpAddr = ip.parse().unwrap();
            assert!(!ip_in_cloudflare_ranges(a), "{} TIDAK boleh dianggap IP Cloudflare", ip);
        }
        let v6: std::net::IpAddr = "2606:4700::6810:84e0".parse().unwrap();
        assert!(!ip_in_cloudflare_ranges(v6), "IPv6 belum dipetakan — harus false (bukan pin)");
    }

    #[test]
    fn doh_json_diambil_dari_a_record() {
        // bentuk respons Cloudflare/dns.google: CNAME + beberapa A record
        let body = r#"{"Status":0,"Answer":[
            {"name":"chat.z.ai","type":5,"TTL":300,"data":"chat.z.ai.a1.initaa.com"},
            {"name":"chat.z.ai.a1.initaa.com","type":1,"TTL":300,"data":"43.109.126.173"},
            {"name":"chat.z.ai.a1.initaa.com","type":1,"TTL":300,"data":"163.181.160.230"}
        ]}"#;
        let ip = ip_from_doh_json(body).expect("harus menemukan A record");
        assert_eq!(ip.to_string(), "43.109.126.173");
        // tanpa A record / bukan JSON -> None
        assert!(ip_from_doh_json(r#"{"Status":0,"Answer":[{"type":5,"data":"cname.only"}]}"#).is_none());
        assert!(ip_from_doh_json("bukan json").is_none());
    }

    #[test]
    fn percent_decode_dasar() {
        assert_eq!(percent_decode("us%40r"), "us@r");
        assert_eq!(percent_decode("p%23ss%20w"), "p#ss w");
        assert_eq!(percent_decode("plain"), "plain");
        assert_eq!(percent_decode("bad%2"), "bad%2");
    }

    #[tokio::test]
    async fn relay_untuk_proxy_ber_auth_dan_passthrough_tanpa_auth() {
        // tanpa auth: diteruskan apa adanya
        assert_eq!(proxy_for_use("http://1.2.3.4:8080"), "http://1.2.3.4:8080");
        // dengan auth: jadi alamat relay lokal, dan upstream yang sama memakai
        // relay yang sama (tidak dibuka dua kali)
        let p1 = proxy_for_use("http://user:p%40ss@127.0.0.1:59999");
        assert!(p1.starts_with("http://127.0.0.1:"), "relay lokal: {}", p1);
        let p2 = proxy_for_use("http://user:p%40ss@127.0.0.1:59999");
        assert_eq!(p1, p2);
        assert_ne!(p1, "http://127.0.0.1:0");
    }

    #[tokio::test]
    async fn relay_menyuntikkan_auth_ke_upstream_dan_pipa_dua_arah() {
        use base64::Engine as _;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let expected_auth = base64::engine::general_purpose::STANDARD.encode("user:p@ss");

        // upstream proxy palsu: cek auth-nya, balas 200, lalu echo 1 byte
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = up.local_addr().unwrap().port();
        let t = tokio::spawn(async move {
            let (mut s, _) = up.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let auth_ok = head.contains(&format!("Proxy-Authorization: Basic {}", expected_auth));
            let connect_ok = head.starts_with("CONNECT target.example:443 ");
            let resp = format!(
                "HTTP/1.1 200 Connection established\r\nX-Saw-Auth: {}\r\nX-Connect: {}\r\n\r\n",
                auth_ok, connect_ok
            );
            s.write_all(resp.as_bytes()).await.unwrap();
            let mut b1 = [0u8; 1];
            let n = s.read(&mut b1).await.unwrap_or(0);
            if n == 1 {
                let _ = s.write_all(&b1).await;
            }
        });

        let local = proxy_for_use(&format!("http://user:p%40ss@127.0.0.1:{}", up_port));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let mut c = tokio::net::TcpStream::connect(local.trim_start_matches("http://"))
            .await
            .unwrap();
        c.write_all(b"CONNECT target.example:443 HTTP/1.1\r\nHost: target.example:443\r\n\r\n")
            .await
            .unwrap();
        let mut resp: Vec<u8> = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = c.read(&mut buf).await.unwrap();
            resp.extend_from_slice(&buf[..n]);
            if resp.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let rs = String::from_utf8_lossy(&resp).to_string();
        assert!(rs.contains("200 Connection established"), "resp: {}", rs);
        assert!(rs.contains("X-Saw-Auth: true"), "auth tidak sampai upstream: {}", rs);
        assert!(rs.contains("X-Connect: true"), "baris CONNECT salah: {}", rs);
        c.write_all(b"Z").await.unwrap();
        let mut b1 = [0u8; 1];
        let got = tokio::time::timeout(std::time::Duration::from_millis(2000), c.read(&mut b1)).await;
        assert!(matches!(got, Ok(Ok(1))), "pipa dua arah gagal");
        let _ = t.await;
    }

    #[test]
    fn semver_dan_pilihan_versi_zcode() {
        assert_eq!(parse_semver_triple("3.18.2"), Some((3, 18, 2)));
        assert_eq!(parse_semver_triple("3.18.2.10443"), Some((3, 18, 2)));
        assert_eq!(parse_semver_triple("v3.19.0-beta.1"), Some((3, 19, 0)));
        assert_eq!(parse_semver_triple("0.0.0"), None);
        assert_eq!(parse_semver_triple("invalid"), None);

        assert_eq!(pick_newer_semver(Some("3.19.0"), "3.18.2"), "3.19.0");
        assert_eq!(pick_newer_semver(Some("3.18.2"), "3.18.2"), "3.18.2");
        assert_eq!(pick_newer_semver(Some("3.17.1"), "3.18.2"), "3.18.2");
        assert_eq!(pick_newer_semver(None, "3.18.2"), "3.18.2");
    }

    #[test]
    fn ekstrak_root_package_json_dari_header_asar() {
        let hdr = br#"{"files":{"node_modules":{"files":{"dep":{"files":{"package.json":{"size":99,"offset":"10"}}}}},"package.json":{"size":1965,"offset":"376474948","integrity":{"algorithm":"SHA256"}},"z":{"files":{"package.json":{"size":50,"offset":"20"}}}}}"#;
        assert_eq!(extract_root_package_json_entry(hdr), Some((376474948, 1965)));
        let nested_only = br#"{"files":{"node_modules":{"files":{"package.json":{"size":99,"offset":"10"}}}}}"#;
        assert_eq!(extract_root_package_json_entry(nested_only), None);
    }

    #[test]
    fn ekstrak_versi_info_plist_macos() {
        let plist = r#"<plist><dict><key>CFBundleShortVersionString</key><string>3.19.4</string></dict></plist>"#;
        assert_eq!(read_plist_short_version(plist).as_deref(), Some("3.19.4"));
    }

    #[test]
    fn deteksi_versi_zcode_terpasang_dan_header_dinamis() {
        let ver = zcode_app_version();
        assert!(parse_semver_triple(&ver).is_some(), "versi tidak valid: {}", ver);
        assert!(
            parse_semver_triple(&ver) >= parse_semver_triple(ZCODE_APP_VERSION_FALLBACK),
            "versi {} lebih rendah dari fallback {}",
            ver,
            ZCODE_APP_VERSION_FALLBACK
        );
        let url = zcode_balance_url();
        assert_eq!(url, format!("{}?app_version={}", ZCODE_BALANCE_BASE_URL, ver));
        let spec = balance_headers_spec_with_mid(Method::GET, &url, "tok", "mid-1");
        assert!(spec.headers.iter().any(|(k, v)| k == "User-Agent" && v == &format!("ZCode/{}", ver)));
        assert!(spec.headers.iter().any(|(k, v)| k == "X-ZCode-App-Version" && v == &ver));
        let exe = crate::zproc::resolve_zcode_exe();
        let exe_path = std::path::Path::new(&exe);
        if exe_path.is_file() {
            assert_eq!(
                installed_zcode_version(),
                detect_installed_zcode_version(&exe).map(|(v, _)| v)
            );
            #[cfg(windows)]
            {
                let pe_ver = read_exe_product_version(exe_path);
                assert!(pe_ver.is_some(), "gagal membaca versi PE dari {}", exe);
            }
            for asar in find_app_asar_candidates(exe_path) {
                if asar.is_file() {
                    let asar_ver = read_asar_package_version(&asar);
                    assert!(asar_ver.is_some(), "gagal membaca versi dari {}", asar.display());
                    #[cfg(windows)]
                    assert_eq!(asar_ver, read_exe_product_version(exe_path));
                }
            }
        }
    }
}
