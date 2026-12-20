// net/mod.rs — Lapisan HTTP (zr-net), smart_fetch, api_get/post & submodul jaringan
mod balance;
mod doh;
mod proxy_relay;
mod version;

pub use balance::*;
pub use doh::*;
pub use proxy_relay::*;
pub use version::*;
use doh::{doh_pins, force_doh_pin, is_doh_guarded};
#[cfg(test)]
use doh::{ip_from_doh_json, ip_in_cloudflare_ranges, same_subnet24};
#[cfg(test)]
use proxy_relay::percent_decode;
#[cfg(test)]
use version::{
    detect_installed_zcode_version, extract_root_package_json_entry, find_app_asar_candidates,
    parse_semver_triple, pick_newer_semver, read_asar_package_version, read_plist_short_version,
    ZCODE_BALANCE_BASE_URL,
};
#[cfg(all(test, windows))]
use version::read_exe_product_version;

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
