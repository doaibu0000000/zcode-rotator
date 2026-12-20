// net/balance.rs — Header billing ZCode (X-Device-Mid), fetch kuota & cache singkat
use super::*;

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

