// net/doh.rs — Resolver DNS-over-HTTPS (DoH), DNS pinning anti-poisoning & netcek
use super::*;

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

pub(super) fn is_doh_guarded(host: &str) -> bool {
    let h = host.to_lowercase();
    DOH_GUARDED_HOSTS
        .iter()
        .any(|g| h == *g || h.ends_with(&format!(".{}", g)))
}

/// Rentang IPv4 milik Cloudflare (daftar announce publik mereka). Dipakai
/// doh-guard untuk membedakan ROTASI anycast yang normal (resolver menjawab
/// IP Cloudflare lain untuk domain yang sama) dari pembajakan DNS sungguhan.
pub(super) fn ip_in_cloudflare_ranges(ip: std::net::IpAddr) -> bool {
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

pub(super) fn doh_pins() -> &'static Mutex<HashMap<String, std::net::SocketAddr>> {
    static P: OnceLock<Mutex<HashMap<String, std::net::SocketAddr>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Dua alamat IPv4 dalam subnet /24 yang sama (tiga oktet pertama identik).
/// IPv6 dan None selalu false — heuristik rotasi CDN hanya bermakna untuk IPv4.
pub(super) fn same_subnet24(a: Option<std::net::IpAddr>, b: Option<std::net::IpAddr>) -> bool {
    match (a, b) {
        (Some(std::net::IpAddr::V4(x)), Some(std::net::IpAddr::V4(y))) => {
            u32::from(x) >> 8 == u32::from(y) >> 8
        }
        _ => false,
    }
}

/// Ambil A-record pertama dari respons JSON DoH (Cloudflare/dns.google shape).
pub(super) fn ip_from_doh_json(text: &str) -> Option<std::net::IpAddr> {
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

pub(super) fn doh_system_ok() -> &'static Mutex<HashMap<String, bool>> {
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
pub(super) fn doh_fail_at() -> &'static Mutex<HashMap<String, i64>> {
    static P: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Pin DoH PAKSA — mengabaikan cache "sistem sehat". Dipakai jalur reaktif:
/// request TLS gagal divalidasi sertifikatnya = jawaban DNS sistem terbukti
/// (indikasi kuat) dibajak; solusinya IP dari DoH. Sertifikat tetap
/// divalidasi penuh — bila DoH pun salah, handshake tetap gagal jujur.
pub(super) async fn force_doh_pin(host: &str) -> Option<std::net::SocketAddr> {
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

