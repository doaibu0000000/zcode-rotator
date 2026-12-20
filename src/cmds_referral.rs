// cmds_referral.rs — PAKAI LINK REFERRAL (zr referral <link> [nomor|nama], menu [5])
// Bind kode invite ke akun terpilih: POST /zcode-api/incentive/referral/bind-code
// menuntut captcha Aliyun (pola sama dengan zr klaim) — hasil geseran manusia di
// jendela kecil dikirim sebagai header X-Aliyun-Captcha-Verify-Param. Info kode &
// status tugas reward diambil dari endpoint incentive/referral (sama dengan web).
use crate::browser;
use crate::cmds_klaim::{captcha_window, fetch_zcode_client_configs};
use crate::flows;
use crate::logging::{self, outln};
use crate::net;
use crate::store::{self, AResult};
use crate::net::Method;
use crate::{cfg, crypt};
use serde_json::{json, Value};
use url::form_urlencoded;
use std::sync::OnceLock;

const INVITER_INFO_URL: &str = "https://zcode.z.ai/api/v1/incentive/referral/inviter-info?invite_code=";
const SUMMARY_URL: &str = "https://zcode.z.ai/api/v1/incentive/referral/summary";
const BIND_URL: &str = "https://zcode.z.ai/zcode-api/incentive/referral/bind-code";
/// Chat completions klien ZCode (coding plan) — lalu lintas yang dihitung
/// server untuk tugas reward `send_message`.
const CODING_COMPLETIONS_URL: &str = "https://api.z.ai/api/coding/paas/v4/chat/completions";
/// OAuth client id WEB ZCode (HAR chat.z.ai 2026-10-22 entry 43) — alur
/// undangan web memakai client ini, bukan client CLI.
const WEB_OAUTH_CLIENT_ID: &str = "client_P8X5CMWmlaRO9gyO-KSqtg";
const WEB_OAUTH_REDIRECT_URI: &str = "https://zcode.z.ai/en/login";
/// Scene captcha Aliyun untuk SIGNUP/LOGIN chat.z.ai (halaman /auth) —
/// BUKAN scene chat. Terverifikasi 2026-10-23 dari bundle prod-fe-1.1.112:
/// chunk auth `_page-BfhNsedI.js` mengimpor konfigurasi `cst` (export `dQ`)
/// untuk captcha auth-nya: SceneId "36qgs6xb", PREFIX "no8xfe", REGION "sgp",
/// MODE embed. Cocok dengan HAR 2026-10-22 (entry 23 init embed + entry 30
/// signup sukses). Nilai ini tidak ikut rotasi scene.
///
/// JANGAN tertukar dengan scene captcha CHAT (/chat/completions): di bundle
/// utama konfigurasi `Rh` (MODE popup) memilih scene dari hostname —
/// "chat.z.ai" -> "didk33e0", hostname lain -> "xswyjefn". Param dari scene
/// chat itu PASTI ditolak backend signup ("The captcha verification failed").
/// Scene zcode.z.ai (klaim/bind) diambil dinamis dari client/configs.
///
/// Bila suatu saat signup ditolak lagi: ekstrak ulang dari bundle
/// z-cdn.chatglm.cn/z-ai/frontend/prod-fe-*/assets/index-*.js — string
/// "36qgs6xb" ada di konfigurasi `cst` (embed, auth), "didk33e0"/"xswyjefn"
/// di konfigurasi `Rh` (popup, chat).
const CHAT_CAPTCHA_SCENE: &str = "36qgs6xb";

/// Ambil kode invite dari link (https://zcode.z.ai/invite/DM972BZF) atau kode langsung.
pub fn extract_invite_code(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pos) = find_ignore_case(s, "/invite/") {
        let rest = &s[pos + "/invite/".len()..];
        let code: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if !code.is_empty() {
            return Some(code);
        }
    }
    // bukan link: terima bila tampak seperti kode tunggal (tanpa spasi / scheme / path)
    if !s.contains(char::is_whitespace) && !s.contains("://") && !s.contains('/') {
        return Some(s.to_string());
    }
    None
}

fn find_ignore_case(hay: &str, needle: &str) -> Option<usize> {
    let (hb, nb) = (hay.as_bytes(), needle.as_bytes());
    if nb.len() > hb.len() {
        return None;
    }
    (0..=hb.len() - nb.len()).find(|&i| hb[i..i + nb.len()].eq_ignore_ascii_case(nb))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Validasi kode invite ke server (endpoint publik — sama dengan halaman
/// undangan). Ok = nama pengundang (dimask server), Err = pesan server.
pub async fn validate_invite(code: &str) -> Result<String, String> {
    let (_, ij, itext) = api_referral_get(&format!("{}{}", INVITER_INFO_URL, code), "").await;
    match ij
        .as_ref()
        .filter(|j| api_ok(Some(j)))
        .and_then(|j| j.pointer("/data/name_masked"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
    {
        Some(n) => Ok(n),
        None => Err(server_msg(ij.as_ref(), 0, &itext)),
    }
}

/// Bungkus teks panjang jadi baris ±`width` karakter dengan indentasi seragam.
pub fn wrap_lines(text: &str, width: usize, indent: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::from(indent);
    for word in text.split_whitespace() {
        if !line.trim().is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            out.push(line.trim_end().to_string());
            line = String::from(indent);
        }
        if !line.trim().is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.trim().is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push(indent.trim_end().to_string());
    }
    out
}

/// Pesan baku "kode ditolak server" yang rapi (dipakai semua jalur referral).
pub fn print_invite_rejected(code: &str, reason: &str) {
    outln(&format!("  [x] Kode \"{}\" ditolak server:", code));
    for line in wrap_lines(reason, 56, "      ") {
        outln(&line);
    }
    outln("  Ini kendala jaringan PC ini (TLS disadap), bukan kode-nya.");
    outln("  Diagnosa : jalankan  zr netcek  lalu kirim hasilnya");
    outln("  Solusi   : VPN aktif di PC ini, atau proxy (menu [6] / proxy.json)");
    outln("  Setelah jaringan aman, ulangi menu [5].");
}

/// X-Device-Mid sesi: deviceMid ZCode bila ada, else UUID simpanan tool yang
/// stabil (net::zcode_device_mid() kini selalu non-kosong — server menolak
/// header kosong dengan HTTP 400 "parameter error").
fn session_device_mid() -> String {
    static MID: OnceLock<String> = OnceLock::new();
    MID.get_or_init(|| net::zcode_device_mid()).clone()
}

/// pastikan header X-Device-Mid tidak terkirim kosong
fn with_device_mid(mut spec: net::ReqSpec) -> net::ReqSpec {
    let mid = session_device_mid();
    match spec.headers.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("X-Device-Mid")) {
        Some(slot) => slot.1 = mid,
        None => spec.headers.push((String::from("X-Device-Mid"), mid)),
    }
    spec
}

// ---------------------------------------------------------------------------
// LINK REFERRAL TERSIMPAN (state.json) — dipakai otomatis zr buat & watcher
// klaim untuk setiap akun yang baru dibuat (alur onboarding web: daftar ->
// bind kode -> kirim pesan), sehingga reward Global Build (100 juta unit
// GLM-5.3-Flash) tergejar tanpa memasang ulang link per akun.
// ---------------------------------------------------------------------------

/// Kode invite yang sedang dipasang (dari link tersimpan).
pub fn saved_referral_code() -> Option<String> {
    let link = store::load_state().get("referralLink")?.as_str()?.to_string();
    extract_invite_code(&link)
}

/// Simpan link referral; return kode invite bila link dikenali.
pub fn save_referral_link(link: &str) -> Option<String> {
    let code = extract_invite_code(link)?;
    let mut st = store::load_state();
    store::state_obj_mut(&mut st).insert(
        String::from("referralLink"),
        Value::String(link.trim().to_string()),
    );
    store::save_state(&st);
    Some(code)
}

/// Lepas link referral tersimpan.
pub fn clear_saved_referral() {
    let mut st = store::load_state();
    if let Some(o) = st.as_object_mut() {
        o.remove("referralLink");
    }
    store::save_state(&st);
}

/// Config captcha Aliyun untuk incentive (sama seperti klaim) — dari client/configs.
async fn captcha_config() -> (String, String, String) {
    let mut scene = String::from("11xygtvd");
    let mut prefix = String::from("no8xfe");
    let mut region = String::from("sgp");
    let cfgs = fetch_zcode_client_configs().await;
    if let Some(cap) = cfgs.get("captcha") {
        if let Some(sid) = cap.get("sceneId").and_then(|v| v.as_str()) {
            scene = sid.to_string();
            prefix = cap.get("prefix").and_then(|v| v.as_str()).unwrap_or("no8xfe").to_string();
            region = cap.get("region").and_then(|v| v.as_str()).unwrap_or("sgp").to_string();
        }
    }
    (scene, prefix, region)
}

// ---------------------------------------------------------------------------
// OAuth WEB ZCode (HAR chat.z.ai 2026-10-22 entry 43-46) — alur undangan web:
// authorize client web -> code -> POST /api/v1/oauth/token -> data.token
// (zcodejwt) + data.zai.access_token.
// ---------------------------------------------------------------------------

/// state OAuth ala web: {nonce, app_return_to, redirect_uri} base64url —
/// app_return_to menunjuk halaman undangan dengan acceptIntent sehingga sesi
/// yang terbentuk adalah "lanjutan penerimaan undangan".
fn web_oauth_state(invite_url: &str) -> String {
    let state_json = json!({
        "nonce": net::generate_uuid_v4(),
        "app_return_to": format!("{}?acceptIntent={}", invite_url, net::generate_uuid_v4()),
        "redirect_uri": WEB_OAUTH_REDIRECT_URI
    });
    crypt::b64url(state_json.to_string().as_bytes())
}

/// Setujui authorize untuk client web (HAR entry 44 + `AuthOauthAuthorizePage`
/// terbaru): POST approve response_type=code dengan `Authorization: Bearer` +
/// `Origin` + `x-region: overseas` (tanpa menggandakan `Cookie: token=` pada
/// `token_v2`); code diambil dari redirect_url.
async fn web_authorize_code(session: &str, state: &str) -> Result<String, String> {
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("client_id", WEB_OAUTH_CLIENT_ID),
            ("redirect_uri", WEB_OAUTH_REDIRECT_URI),
            ("state", state),
            ("response_type", "code"),
            ("action", "approve"),
        ])
        .finish();
    let token_v2 = flows::is_token_v2_jwt(session);
    let attempts: &[bool] = if token_v2 { &[false] } else { &[false, true] };
    let mut last_err = String::new();
    for &with_legacy_cookie in attempts {
        let mut spec = net::ReqSpec::post(format!("{}/api/oauth/authorize", flows::CHAT_ZAI))
            .header("Authorization", format!("Bearer {}", session))
            .header("Origin", flows::CHAT_ZAI)
            .header("x-region", "overseas")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .no_redirect()
            .timeout(15000)
            .body(body.clone());
        if with_legacy_cookie {
            spec = spec.header("Cookie", format!("token={}", session));
        }
        match net::smart_fetch(spec).await {
            Ok(ap) => {
                let mut locs: Vec<String> = Vec::new();
                if let Some(l) = ap.header("location") {
                    locs.push(l);
                }
                if let Ok(j2) = serde_json::from_str::<Value>(&ap.text) {
                    if let Some(ru) = j2.get("redirect_url").and_then(|v| v.as_str()) {
                        locs.push(ru.to_string());
                    } else if let Some(c) = j2.get("code").and_then(|v| v.as_str()) {
                        return Ok(c.to_string());
                    }
                }
                for loc in &locs {
                    if let Some(code) = flows::extract_code_from_url(loc) {
                        return Ok(code);
                    }
                }
                last_err = format!("server tidak mengembalikan code (HTTP {})", ap.status);
            }
            Err(e) => last_err = e.msg,
        }
    }
    Err(last_err)
}

/// Tukar code OAuth web menjadi token (HAR entry 46): respons data berisi
/// token + zai.access_token — bentuk sama dengan data poll CLI sehingga
/// save_flow_account bisa dipakai langsung.
async fn exchange_web_oauth_token(code: &str, state: &str) -> Result<Value, String> {
    let spec = net::ReqSpec::post("https://zcode.z.ai/api/v1/oauth/token")
        .header("Content-Type", "application/json")
        .header("Origin", "https://zcode.z.ai")
        .timeout(20000)
        .body(json!({ "code": code, "redirect_uri": WEB_OAUTH_REDIRECT_URI, "state": state }).to_string());
    match net::smart_fetch(spec).await {
        Ok(r) => {
            let j: Option<Value> = serde_json::from_str(&r.text).ok();
            match j {
                Some(j) if j.get("code").and_then(|v| v.as_i64()) == Some(0) => {
                    Ok(j.get("data").cloned().unwrap_or_else(|| json!({})))
                }
                Some(j) => Err(j
                    .get("msg")
                    .or_else(|| j.get("message"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("HTTP {}", r.status))),
                None => Err(format!("HTTP {}", r.status)),
            }
        }
        Err(e) => Err(e.msg),
    }
}

/// Flag --daftar [N] + --mode proxy|manual: jumlah akun baru lewat alur
/// undangan dan metode IP-nya. None = jumlah/metode ditanya di dalam alur
/// (gaya "Pembuatan Akun Otomatis").
fn daftar_flag(args: &[String]) -> Option<(usize, Option<bool>)> {
    let i = args.iter().position(|a| a == "--daftar" || a == "--signup")?;
    let n = args
        .get(i + 1)
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v >= 1)
        .unwrap_or(1);
    let mode = args
        .iter()
        .position(|a| a == "--mode")
        .and_then(|i| args.get(i + 1).map(|s| s.trim().to_lowercase()))
        .and_then(|m| match m.as_str() {
            "manual" | "manual-ip" => Some(true),
            "proxy" => Some(false),
            _ => None,
        });
    Some((n, mode))
}

/// Uji jalur jaringan (proxy "" = langsung): chat.z.ai + tmail.pk harus
/// terjangkau SEBELUM captcha dibuka — geseran captcha tidak boleh terbuang
/// di jalur mati. chat.z.ai: status apa pun (200/401) = sampai server.
async fn path_reachable(proxy: &str) -> bool {
    logging::set_active_proxy(proxy);
    let zai = match net::smart_fetch(
        net::ReqSpec::get("https://chat.z.ai/api/config")
            .header("user-agent", flows::TMAIL_UA)
            .timeout(10000),
    )
    .await
    {
        Ok(r) => r.status != 0,
        Err(_) => false,
    };
    if !zai {
        return false;
    }
    // mailbox dibuat lewat jalur yang sama — tmail ikut diuji saat via proxy
    if !proxy.is_empty() {
        return crate::cmds_proxy::tmail_reachable_via(proxy).await;
    }
    true
}

/// DAFTAR AKUN BARU DI DALAM ALUR UNDANGAN (HAR chat.z.ai 2026-10-22):
/// mailbox tmail -> signup API ber-captcha (entry 30) -> verifikasi email via
/// inbox tmail -> finish_signup (sesi) -> OAuth web ZCode (entry 43-46) ->
/// akun tersimpan -> bind kode undangan (captcha) -> kirim pesan chat.
/// Captcha: 2 geseran per akun (signup + bind) — sisanya otomatis.
/// Jumlah akun & metode IP ditanya persis seperti zr buat (atau diberi
/// lewat flag: --daftar N + --mode proxy|manual). Dipanggil CLI & menu [5].
pub async fn cmd_referral_daftar(code: &str, count: Option<usize>, ip_manual: Option<bool>) -> AResult<()> {
    // validasi kode + info pengundang (endpoint publik — seperti halaman invite)
    let inviter = match validate_invite(code).await {
        Ok(n) => n,
        Err(reason) => {
            print_invite_rejected(code, &reason);
            logging::set_exit_code(1);
            return Ok(());
        }
    };
    store::acquire_login_lock();
    browser::clean_stale_login_profiles();

    // Header kotak gaya "Pembuatan Akun Otomatis" (lebar mengikuti isi) —
    // hanya tampilan; alur di bawahnya tidak berubah.
    crate::menu::top_margin();
    let baris_kode = format!("  Kode undangan : {} (pengundang {})", code, inviter);
    let baris_email = "  Sumber email  : tmailgo.com";
    let lebar_kotak = baris_kode
        .chars()
        .count()
        .max(baris_email.chars().count())
        .max(30);
    logging::out_raw(&format!(
        "╭─ DAFTAR LEWAT UNDANGAN {}╮\n",
        "─".repeat(lebar_kotak - 24)
    ));
    logging::out_raw(&format!("│{}│\n", store::pad_end(&baris_kode, lebar_kotak)));
    logging::out_raw(&format!("│{}│\n", store::pad_end(baris_email, lebar_kotak)));
    logging::out_raw(&format!("╰{}╯\n\n", "─".repeat(lebar_kotak)));

    // [Tanya 1] jumlah akun — dilewati bila sudah diberi lewat --daftar N
    let count = match count {
        Some(n) => n,
        None => {
            outln("  Berapa akun yang ingin didaftarkan lewat undangan ini?");
            outln("  Kosongkan untuk 1 akun.");
            outln("");
            loop {
                let j = logging::prompt("  Jumlah  › ");
                match crate::cmds_buat::parse_jumlah_akun(&j) {
                    Some(n) => break n,
                    None => outln("  [x] Isi angka >= 1."),
                }
            }
        }
    };

    // Langsung pakai mode Manual IP tanpa tanya metode koneksi lagi.
    let ip_manual = ip_manual.unwrap_or(true);
    outln("");
    outln(&format!(
        "  {} akun · captcha 2 geseran per akun (signup + bind) — sisanya otomatis.",
        count
    ));
    let mut dibuat: Vec<String> = Vec::new();
    for seq in 1..=count {
        outln("");
        outln(&format!("  ===== Akun {}/{} =====", seq, count));

        // [0a] mode manual IP: IP keluar dicek DULU — IP sama masih boleh
        // sampai 10x signup, setelah itu wajib beda (mode pesawat/hotspot)
        // sebelum apa pun jalan.
        let mut ip_pakai: Option<String> = None;
        if ip_manual {
            match crate::cmds_buat::pastikan_ip_baru(seq).await {
                Some(ip) => ip_pakai = Some(ip),
                None => {
                    outln("  [i] Dihentikan sebelum target tercapai.");
                    break;
                }
            }
            logging::set_active_proxy("");
        }

        // [0b] jalur jaringan HARUS menjangkau chat.z.ai + tmail SEBELUM
        // captcha dibuka — geseran captcha tidak boleh terbuang di jalur
        // mati. Alur undangan selalu jalur LANGSUNG (pool proxy Webshare
        // khusus menu [4] Buat akun baru); guard DoH menangani DNS-nya.
        if !ip_manual {
            logging::set_active_proxy("");
            outln("  [IP] Jalur langsung (tanpa proxy — proxy hanya untuk menu [4])");
            if !path_reachable("").await {
                outln("      [x] Gagal menjangkau chat.z.ai/tmail — cek internet.");
                continue;
            }
            match net::exit_ip(8000).await {
                Some(ip) => outln(&format!(
                    "        IP keluar : {}  <- inilah yang dilihat server",
                    ip
                )),
                None => outln("        [!] Cek IP keluar gagal — lanjut dengan hati-hati"),
            }
        }

        // [1] device baru per akun (seolah PC berbeda) + mailbox tmail
        let dev = crate::device::DeviceProfile::generate();
        crate::device::set_active(Some(dev.clone()));
        outln(&format!(
            "  [DEV] Device baru: Chrome {} · {} · {}x{}",
            dev.major, dev.gpu_name, dev.screen_w, dev.screen_h
        ));
        let mailbox = match flows::create_signup_mailbox(cfg::cfg().account_password.as_str()).await {
            Ok(m) => m,
            Err(e) => {
                let clean = e
                    .strip_prefix("ALL_DOMAINS_BLOCKED:")
                    .or_else(|| e.strip_prefix("CUSTOM_CONFIG_ERROR:"))
                    .unwrap_or(&e)
                    .trim();
                outln(&format!(
                    "  [x] Mailbox gagal: {} — akun ini dilewati.",
                    clean
                ));
                continue;
            }
        };
        let email = mailbox.email.clone();
        let username = email.split('@').next().unwrap_or("").to_string();
        let zai_password = flows::default_zai_password(None);
        outln(&format!("  [OK] Email acak siap: {}", email));
        if let Some(dup) = store::find_saved_by_email(&email) {
            outln(&format!(
                "  [x] Email kebetulan sudah tersimpan sebagai \"{}\" — jalankan ulang.",
                dup
            ));
            continue;
        }

        // [2] captcha chat.z.ai -> signup API (HAR entry 30) — MODE embed +
        // callback `success`, persis integrasi captcha di halaman /auth asli.
        let Some(cap) = captcha_window::open_ex(
            &email,
            "Daftar Lewat Undangan",
            "Geser captcha untuk mendaftarkan akun baru.",
            CHAT_CAPTCHA_SCENE,
            "no8xfe",
            "sgp",
            180_000,
            &logging::get_active_proxy(),
            "embed",
            true,
        )
        .await else {
            outln("  [x] Captcha signup tidak diselesaikan — akun ini dilewati.");
            continue;
        };
        let up = flows::signup_with_captcha(&username, &email, &zai_password, &cap).await;
        if !(up.status == 200
            && up.json.as_ref().and_then(|j| j.get("success")).and_then(|v| v.as_bool()) == Some(true))
        {
            if up.status == 0 {
                outln("  [x] Signup gagal koneksi (jalur mati saat submit) — akun ini dilewati.");
            } else {
                let msg = flows::api_msg(&up);
                let re_domain_blocked = regex::Regex::new(
                    r"(?i)domain_blocked|email_domain|not supported|permanent email|disposable|blocked domain",
                )
                .unwrap();
                if re_domain_blocked.is_match(&msg) {
                    if let Some(dom) = email.split('@').nth(1) {
                        crate::cmds_buat::remember_blocked_mail_domain(dom);
                        outln(&format!(
                            "  [!] Domain \"{}\" diblokir z.ai — dijeda otomatis 1 minggu.",
                            dom
                        ));
                    }
                }
                outln(&format!(
                    "  [x] Signup ditolak server: {} — akun ini dilewati.",
                    msg
                ));
                if msg.to_lowercase().contains("captcha") {
                    outln("      [i] Scene signup yang benar: 36qgs6xb (CHAT_CAPTCHA_SCENE) — jangan");
                    outln("          tertukar dengan scene CHAT \"didk33e0\". Bila tetap ditolak, ekstrak");
                    outln("          ulang scene dari bundle (petunjuk di komentar CHAT_CAPTCHA_SCENE,");
                    outln("          src/cmds_referral.rs).");
                }
            }
            continue;
        }
        outln("  [OK] Signup diterima server — menunggu email verifikasi (inbox tmail) ...");

        // [3] verifikasi email via inbox (maks 4 menit)
        let t0 = logging::now_ms();
        let mut link = None;
        while logging::now_ms() - t0 < 240_000 {
            crate::zproc::sleep_ms(2500).await;
            if let Some(found) = flows::check_verify_once(mailbox.source, &email, &mailbox.token).await {
                link = Some(found.0);
                break;
            }
        }
        let Some(link) = link else {
            outln("  [x] Email verifikasi tidak kunjung datang — akun ini dilewati (inbox: tmailgo.com).");
            continue;
        };
        let Some(parsed) = flows::parse_verify_link(&link).filter(|p| !p.token.is_empty()) else {
            outln("  [x] Link verifikasi tidak bisa dibaca — akun ini dilewati.");
            continue;
        };
        let v = flows::verify_signup_email(&parsed.token, &email, &username).await;
        if v.status != 200
            || v.json.as_ref().and_then(|j| j.get("success")).and_then(|x| x.as_bool()) != Some(true)
        {
            outln(&format!(
                "  [x] Verifikasi token gagal: {} — akun ini dilewati.",
                flows::api_msg(&v)
            ));
            continue;
        }
        let mut pw_final = zai_password.clone();
        let mut sess = String::new();
        let mut sess_cookie: Option<String> = None;
        for attempt in 0..2 {
            let pw = if attempt == 0 { zai_password.clone() } else { flows::random_strong_password() };
            let r = flows::finish_signup_with_token(&parsed.token, &email, &username, &pw).await;
            let (tok, _) = flows::extract_auth_token_and_user(&r);
            if r.status == 200 && !tok.is_empty() {
                if attempt > 0 {
                    pw_final = pw;
                }
                sess = tok;
                sess_cookie = r.set_cookie;
                break;
            }
            if attempt == 1 {
                outln(&format!(
                    "  [x] Finalisasi gagal: {} — akun ini dilewati.",
                    flows::api_msg(&r)
                ));
            }
        }
        if sess.is_empty() {
            continue;
        }
        let me = flows::chat_zai_whoami(&sess).await;
        if flows::session_is_valid(&me).is_none() {
            outln("  [x] Sesi tidak valid setelah finalisasi — akun ini dilewati.");
            continue;
        }
        outln("  [OK] Akun z.ai aktif (terverifikasi) — masuk ke alur undangan ZCode ...");
        // mode manual IP: catat IP signup sukses ini (beserta hitungan
        // pemakaiannya) — pembanding cek IP akun berikutnya
        if let Some(ip) = &ip_pakai {
            crate::cmds_buat::catat_ip_signup_sukses(ip);
        }

        // [4] OAuth web (HAR entry 43-46): approve -> code -> tukar token
        let state = web_oauth_state(&format!("https://zcode.z.ai/en/invite/{}", code));
        let code_oauth = match web_authorize_code(&sess, &state).await {
            Ok(c) => c,
            Err(e) => {
                outln(&format!("  [x] OAuth web gagal: {} — akun ini dilewati (pulihkan: menu [2]).", e));
                continue;
            }
        };
        let data = match exchange_web_oauth_token(&code_oauth, &state).await {
            Ok(d) => d,
            Err(e) => {
                outln(&format!("  [x] Penukaran token gagal: {} — akun ini dilewati.", e));
                continue;
            }
        };
        let meta = match flows::save_flow_account(&data, None, "invite-daftar").await {
            Ok(m) => m,
            Err(e) => {
                outln(&format!("  [x] Gagal menyimpan akun: {} — akun ini dilewati.", e.msg));
                continue;
            }
        };
        let mname = meta.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if mname.is_empty() {
            continue;
        }
        let mut patch = serde_json::Map::new();
        patch.insert(
            String::from("tmailMailbox"),
            json!({ "email": email, "password": mailbox.password }),
        );
        patch.insert(String::from("zaiPassword"), Value::String(pw_final));
        patch.insert(String::from("createdBy"), Value::String(String::from("invite-daftar")));
        patch.insert(String::from("deviceProfile"), dev.to_json());
        store::save_account_meta(&mname, &patch);
        store::save_chat_session_token(&mname, &sess);
        if let Some(ref ck) = sess_cookie {
            store::save_chat_session_cookie(&mname, ck);
        }
        outln(&format!(
            "  [OK] Akun tersimpan sebagai \"{}\" — memakai kode undangan ...",
            mname
        ));

        // [5] bind kode undangan (captcha ke-2) + tugas kirim pesan
        if auto_bind_new_account(&mname, code).await {
            if complete_message_task(&mname).await {
                outln("      [OK] Tugas kirim pesan tercatat server.");
            }
            if let Some(t) = tasks_compact(&mname).await {
                outln(&format!("      Tugas: {}", t));
            }
        } else {
            outln("      [!] Bind belum berhasil — ulangi: zr referral <link> <akun>");
        }
        dibuat.push(mname);
    }
    crate::device::set_active(None);
    logging::set_active_proxy("");
    outln("");
    if dibuat.is_empty() {
        outln("  Tidak ada akun baru yang jadi.");
        return Ok(());
    }
    outln(&format!(
        "  Selesai: {}/{} akun baru lewat undangan tersimpan.",
        dibuat.len(),
        count
    ));
    outln("  Plan akun baru diklaim watcher — jendela captcha terbuka otomatis saat tawaran siap ...");
    crate::cmds_klaim::spawn_claim_watcher(dibuat, true);
    Ok(())
}

async fn api_referral_get(url: &str, jwt: &str) -> (u16, Option<Value>, String) {
    let mut spec = with_device_mid(net::balance_headers_spec(Method::GET, url, jwt)).timeout(15000);
    if jwt.is_empty() {
        // endpoint publik: jangan kirim "Authorization: Bearer " kosong
        spec.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("Authorization"));
    }
    match net::smart_fetch(spec).await {
        Ok(r) => (r.status, serde_json::from_str(&r.text).ok(), r.text),
        Err(e) => (0, None, e.msg),
    }
}

/// POST bind-code — bentuk request web ZCode: body {"invite_code": ...} + captcha header.
async fn bind_code_via_api(jwt: &str, code: &str, captcha_param: &str, captcha_region: &str) -> (u16, Option<Value>, String) {
    let mut spec = with_device_mid(net::balance_headers_spec(Method::POST, BIND_URL, jwt))
        .header("Content-Type", "application/json")
        .header("Origin", "https://zcode.z.ai")
        .header("X-Aliyun-Captcha-Verify-Param", captcha_param)
        .body(json!({ "invite_code": code }).to_string());
    if !captcha_region.is_empty() {
        spec = spec.header("X-Aliyun-Captcha-Verify-Region", captcha_region);
    }
    match net::smart_fetch(spec).await {
        Ok(r) => (r.status, serde_json::from_str(&r.text).ok(), r.text),
        Err(e) => (0, None, e.msg),
    }
}

fn server_msg(j: Option<&Value>, status: u16, text: &str) -> String {
    if let Some(j) = j {
        if let Some(m) = j.get("message").or_else(|| j.get("msg")).and_then(|v| v.as_str()) {
            if !m.is_empty() {
                return m.to_string();
            }
        }
    }
    if status != 0 {
        format!("HTTP {}", status)
    } else {
        text.chars().take(160).collect()
    }
}

fn api_ok(j: Option<&Value>) -> bool {
    j.and_then(|j| j.get("code")).and_then(|v| v.as_i64()) == Some(0)
}

fn summary_invitee_tasks(j: &Value) -> Vec<(String, bool)> {
    j.pointer("/data/invitee/tasks")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some((
                        t.get("key")?.as_str()?.to_string(),
                        t.get("completed")?.as_bool()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn already_bound(j: &Value) -> bool {
    let has_inviter = j.pointer("/data/invitee/inviter").map(|v| !v.is_null()).unwrap_or(false);
    has_inviter || summary_invitee_tasks(j).iter().any(|(k, done)| k == "referral_bind_code" && *done)
}

fn task_label(k: &str) -> String {
    match k {
        "login_device" => String::from("Login lewat aplikasi/klien"),
        "referral_bind_code" => String::from("Bind kode referral"),
        "send_message" => String::from("Kirim pesan chat"),
        other => other.to_string(),
    }
}

pub async fn cmd_referral(args: &[String]) -> AResult<()> {
    if args.iter().any(|a| a == "--hapus" || a == "--clear") {
        clear_saved_referral();
        outln("[OK] Link referral tersimpan dilepas — akun baru tidak akan di-bind otomatis.");
        return Ok(());
    }
    if args.iter().any(|a| a == "--status") {
        return cmd_referral_status(args).await;
    }
    let positional: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).cloned().collect();
    let link_arg = args
        .iter()
        .position(|a| a == "--link")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let link = positional.first().cloned().or(link_arg).unwrap_or_default();
    let target = positional.get(1).cloned();

    if link.is_empty() {
        match saved_referral_code() {
            Some(c) => outln(&format!(
                "Link tersimpan: kode {} — dipakai otomatis di alur undangan (zr referral <link> --daftar). Lepas: zr referral --hapus",
                c
            )),
            None => {
                outln("Pemakaian: zr referral <link|kode> [nomor|nama]");
                outln("           zr referral <link> --semua        (bind ke SEMUA akun yang belum ter-bind)");
                outln("           zr referral <link> --daftar [N]   (daftar akun BARU lewat alur undangan; --mode proxy|manual)");
                outln("           zr referral --status [nomor|nama] (cek tugas reward semua akun)");
                outln("           zr referral --hapus               (lepas link tersimpan)");
                outln("  contoh: zr referral https://zcode.z.ai/invite/DM972BZF");
                outln("          zr referral DM972BZF");
            }
        }
        logging::set_exit_code(1);
        return Ok(());
    }
    let Some(code) = extract_invite_code(&link) else {
        outln(&format!("[x] Link referral tidak dikenali: {}", link));
        outln("    Contoh yang benar: https://zcode.z.ai/invite/DM972BZF");
        logging::set_exit_code(1);
        return Ok(());
    };
    // link yang valid formatnya langsung disimpan — akun baru di alur undangan
    // (zr referral <link> --daftar) dan watcher klaimnya memakainya otomatis
    if save_referral_link(&link).is_some() {
        outln("[i] Link tersimpan — akun baru di alur undangan otomatis memakai kode ini.");
    }

    // DAFTAR BARU LEWAT UNDANGAN: --daftar [N] — akun baru lahir di dalam alur
    // undangan (signup ber-captcha -> verifikasi email -> OAuth web -> bind),
    // bukan alur zr buat. Manual hanya captcha.
    if let Some((n, mode)) = daftar_flag(args) {
        return cmd_referral_daftar(&code, Some(n), mode).await;
    }

    browser::clean_stale_login_profiles();
    let names = store::list_account_names();
    if names.is_empty() {
        // TANPA akun di PC ini (mis. baru pindah PC): alur undangan tetap bisa
        // dijalankan penuh — daftar akun baru DI DALAM undangan via --daftar.
        // Browser dibuka sebagai jalur manual alternatif.
        let url = format!("https://zcode.z.ai/invite/{}", code);
        net::open_browser(&url);
        outln("  [i] Belum ada akun tersimpan di PC ini. Dua pilihan:");
        outln("  1) OTOMATIS — daftar akun baru DI DALAM alur undangan (persis alur");
        outln("     web: signup ber-captcha, verifikasi email, OAuth, bind, kirim");
        outln("     pesan — Anda hanya menggeser captcha):");
        outln(&format!(
            "        zr referral {} --daftar [jumlah]",
            link
        ));
        outln("  2) MANUAL — link invite sudah dibuka di browser Anda:");
        outln(&format!("        {}", url));
        outln("     Daftar/login di sana (web mem-bind sendiri), lalu tambahkan");
        outln("     akunnya ke tool (menu [2] / zr addmail).");
        outln("  Punya file export dari PC lain? zr import <file> — lalu:");
        outln("        zr referral <link> --semua   (bind ke semua akun sekaligus)");
        return Ok(());
    }

    // 1) validasi kode + info pengundang (endpoint publik — sebelum pilih akun)
    let (_, ij, itext) = api_referral_get(&format!("{}{}", INVITER_INFO_URL, code), "").await;
    let inviter_masked = ij
        .as_ref()
        .filter(|j| api_ok(Some(j)))
        .and_then(|j| j.pointer("/data/name_masked"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let Some(inviter_masked) = inviter_masked else {
        print_invite_rejected(&code, &server_msg(ij.as_ref(), 0, &itext));
        logging::set_exit_code(1);
        return Ok(());
    };

    // 2) pilih akun — persis alur yang diminta: link dulu, baru akun
    // MODE SEMUA AKUN: alur undangan diputar untuk tiap akun yang belum
    // ter-bind — bind (captcha per akun) + kirim pesan + verifikasi tugas.
    if args.iter().any(|a| a == "--semua" || a == "--all") {
        return cmd_referral_semua(&code, &names, &inviter_masked).await;
    }
    let mut name = match &target {
        Some(t) => store::resolve_account_name(t, &names),
        None => None,
    };
    if name.is_none() && target.is_some() {
        outln(&format!(
            "[x] Akun \"{}\" tidak ditemukan. Gunakan: zr referral <link> <nomor|nama>",
            target.unwrap_or_default()
        ));
        logging::set_exit_code(1);
        return Ok(());
    }
    if name.is_none() {
        outln(&format!(
            "  Link referral dari {} — mau dipakai akun mana?",
            inviter_masked
        ));
        store::print_account_list(&names);
        let pick = if names.len() == 1 {
            String::from("1")
        } else {
            logging::prompt("Pakai link referral dengan akun nomor (s = SEMUA akun, d = daftar akun BARU lewat undangan, Enter = batal): ").trim().to_string()
        };
        if pick.is_empty() {
            return Ok(());
        }
        if pick.eq_ignore_ascii_case("s") || pick.eq_ignore_ascii_case("semua") {
            return cmd_referral_semua(&code, &names, &inviter_masked).await;
        }
        if pick.eq_ignore_ascii_case("d") || pick.eq_ignore_ascii_case("daftar") {
            // jumlah & metode IP ditanya di dalam alurnya (gaya zr buat)
            return cmd_referral_daftar(&code, None, None).await;
        }
        name = store::resolve_account_name(&pick, &names);
        if name.is_none() {
            outln("[x] Pilihan tidak dikenali.");
            logging::set_exit_code(1);
            return Ok(());
        }
    }
    let name = name.unwrap();
    store::acquire_login_lock();
    let acc = store::load_account(&name)?;
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        outln("[x] Snapshot ini tidak berisi token ZCode yang bisa dibaca.");
        outln("    Perbarui snapshotnya: aktifkan akun ini di ZCode lalu zr capture");
        logging::set_exit_code(1);
        return Ok(());
    }

    outln("");
    outln(&format!(
        "  LINK REFERRAL — {} (snapshot \"{}\")",
        store::display_name(store::account_identity(&acc.cred_obj).as_ref(), &name),
        name
    ));
    outln("  -----------------------------------------------------------");
    outln(&format!("  Kode       : {}", code));
    outln(&format!("  Pengundang : {}", inviter_masked));

    // 3) cek status akun — bila sudah ter-bind, captcha tidak perlu dibuka
    let (_, sj, _) = api_referral_get(SUMMARY_URL, &jwt).await;
    if let Some(sj) = sj.filter(|j| api_ok(Some(j))) {
        if already_bound(&sj) {
            outln("  [i] Akun ini SUDAH ter-bind ke sebuah kode referral (satu akun = satu kode).");
            outln("      Tidak ada yang diubah.");
            return Ok(());
        }
    }

    // 4) captcha Aliyun — config diambil dari client/configs (sama seperti klaim)
    let (scene, prefix, region) = captcha_config().await;
    outln(&format!(
        "  Captcha    : scene {} ({}) — digeser Anda di jendela kecil",
        scene, region
    ));

    let label = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), &name);
    // Bind selalu koneksi LANGSUNG — pool proxy Webshare khusus menu [4].
    logging::set_active_proxy("");
    outln("  [i] Bind lewat koneksi langsung (proxy hanya untuk menu [4]).");
    // device milik akun ini — dipakai untuk header klaim/bind (deviceMid akun)
    let dev = crate::device::ensure_for_account(&name, &acc.meta);
    crate::device::set_active(Some(dev.clone()));
    let param = captcha_window::open(
        &label,
        "Pakai Link Referral",
        &format!(
            "Geser captcha untuk memakai link referral dari <b>{}</b>.",
            html_escape(&inviter_masked)
        ),
        &scene,
        &prefix,
        &region,
        180_000,
        &logging::get_active_proxy(),
    )
    .await;
    let Some(param) = param else {
        crate::device::set_active(None);
        logging::set_active_proxy("");
        outln("[x] Captcha tidak diselesaikan (timeout). Ulangi: zr referral");
        logging::set_exit_code(1);
        return Ok(());
    };
    outln("  [OK] Captcha diterima — mem-bind kode referral ...");

    // 5) bind; bila jalur /zcode-api ditolak di level rute/auth, coba jalur /api/v1
    let (status, j, text) = bind_code_via_api(&jwt, &code, &param, &region).await;
    let (status, j, text) = if matches!(status, 401 | 403 | 404) {
        outln(&format!(
            "  [i] Jalur utama menolak (HTTP {}), mencoba jalur alternatif ...",
            status
        ));
        bind_code_via_api_alt(&jwt, &code, &param, &region).await
    } else {
        (status, j, text)
    };
    crate::device::set_active(None);
    logging::set_active_proxy("");
    let Some(j) = j else {
        outln(&format!("[x] Jawaban server tidak bisa dibaca (HTTP {}): {}", status, text.chars().take(160).collect::<String>()));
        logging::set_exit_code(1);
        return Ok(());
    };
    if !api_ok(Some(&j)) {
        let msg = server_msg(Some(&j), status, &text);
        outln(&format!("  [x] Bind ditolak server: {}", msg));
        let lower = msg.to_lowercase();
        if lower.contains("captcha") || lower.contains("verify") {
            outln("      Kemungkinan captcha kedaluwarsa — ulangi dan geser sampai lulus.");
        } else if lower.contains("already") || lower.contains("bound") || lower.contains("bind") {
            outln("      Akun ini mungkin sudah memakai kode referral lain (satu akun = satu kode).");
        }
        logging::set_exit_code(1);
        return Ok(());
    }
    let bound = j.pointer("/data/bound").and_then(|v| v.as_bool()).unwrap_or(true);
    if !bound {
        outln("  [x] Server melaporkan kode tidak ter-bind untuk akun ini.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln(&format!("  [OK] Kode referral {} BERHASIL dipakai akun ini.", code));
    logging::log_info_quiet(&format!("referral bind kode={} akun={}", code, name));

    // 6) sisa tugas reward diotomatiskan: kirim satu pesan chat via API
    //    (send_message), lalu tarik status terakhir dari server. Tugas
    //    login_device selesai sendiri begitu akun diaktifkan di aplikasi ZCode.
    if complete_message_task(&name).await {
        outln("  [OK] Tugas kirim pesan tercatat server.");
    }
    print_task_status(&name).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// MODE SEMUA AKUN — alur undangan untuk seluruh akun yang belum ter-bind.
// Tiap akun melewati persis yang dilakukan halaman web saat "Accept
// invitation" (bind kode via API yang menuntut captcha) plus tugas kirim
// pesan chat, lalu status tugas diverifikasi dari server. Captcha digeser
// per akun; sisanya otomatis — pola yang sama dengan zr buat.
// ---------------------------------------------------------------------------

async fn cmd_referral_semua(code: &str, names: &[String], inviter: &str) -> AResult<()> {
    outln("");
    outln(&format!(
        "  ALUR UNDANGAN UNTUK SEMUA AKUN — kode {} (pengundang {})",
        code, inviter
    ));
    outln("  -----------------------------------------------------------");

    // pra-saring tanpa captcha: yang punya token dan belum ter-bind
    let mut kandidat: Vec<String> = Vec::new();
    let mut sudah = 0usize;
    let mut tanpa_token = 0usize;
    for n in names {
        let Ok(acc) = store::load_account(n) else { continue };
        let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
        if jwt.is_empty() {
            tanpa_token += 1;
            continue;
        }
        let (_, sj, _) = api_referral_get(SUMMARY_URL, &jwt).await;
        let bound = sj
            .as_ref()
            .filter(|j| api_ok(Some(j)))
            .map(|j| already_bound(j))
            .unwrap_or(false);
        if bound {
            sudah += 1;
        } else {
            kandidat.push(n.clone());
        }
    }
    outln(&format!(
        "  Akun: {} kandidat bind · {} sudah ter-bind · {} tanpa token",
        kandidat.len(),
        sudah,
        tanpa_token
    ));
    if kandidat.is_empty() {
        outln("  Tidak ada akun yang perlu di-bind — semua sudah memakai kode referral.");
        return Ok(());
    }
    outln(&format!(
        "  Captcha diminta {} kali (satu geseran per akun) — sisanya otomatis.",
        kandidat.len()
    ));

    let (mut sukses, mut gagal) = (0usize, 0usize);
    for (i, n) in kandidat.iter().enumerate() {
        outln("");
        outln(&format!("  ===== [{}/{}] {} =====", i + 1, kandidat.len(), n));
            if !auto_bind_new_account(n, code).await {
            gagal += 1;
            let j = logging::prompt("      Bind gagal/captcha tidak diselesaikan — lanjut ke akun berikutnya? [Y/n]: ");
            if !logging::yes_no(&j, true) {
                break;
            }
            continue;
        }
        sukses += 1;
        if complete_message_task(n).await {
            outln("      [OK] Tugas kirim pesan tercatat server.");
        } else {
            outln("      [!] Tugas kirim pesan belum tercatat (kuota/plan akun mungkin belum aktif) — cek: zr referral --status.");
        }
        if let Some(t) = tasks_compact(n).await {
            outln(&format!("      Tugas: {}", t));
        }
    }

    outln("");
    outln("  -----------------------------------------------------------");
    outln(&format!(
        "  Selesai: {} berhasil di-bind · {} gagal/dilewati · {} sudah ter-bind dari awal.",
        sukses, gagal, sudah
    ));
    outln("  Tugas \"login\" tiap akun lengkap sendiri begitu akunnya aktif di");
    outln("  aplikasi ZCode (rotasi daemon memutar akun — semua kebagian).");
    if gagal > 0 {
        outln("  Ulangi yang gagal kapan saja: zr referral <link> --semua (yang sudah ter-bind dilewati).");
    }
    Ok(())
}

/// Baris ringkas status tugas reward satu akun: "bind✓ · pesan✓ · login✗".
async fn tasks_compact(name: &str) -> Option<String> {
    let Ok(acc) = store::load_account(name) else { return None };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return None;
    }
    let (_, sj, _) = api_referral_get(SUMMARY_URL, &jwt).await;
    let j = sj.filter(|j| api_ok(Some(j)))?;
    let tasks = summary_invitee_tasks(&j);
    if tasks.is_empty() {
        return None;
    }
    Some(
        tasks
            .iter()
            .map(|(k, d)| {
                let s = match k.as_str() {
                    "login_device" => "login",
                    "referral_bind_code" => "bind",
                    "send_message" => "pesan",
                    _ => "tugas",
                };
                format!("{}{}", s, if *d { "✓" } else { "✗" })
            })
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

/// jalur alternatif bila rute /zcode-api tidak tersedia untuk klien ini
async fn bind_code_via_api_alt(jwt: &str, code: &str, captcha_param: &str, captcha_region: &str) -> (u16, Option<Value>, String) {
    let url = "https://zcode.z.ai/api/v1/incentive/referral/bind-code";
    let mut spec = with_device_mid(net::balance_headers_spec(Method::POST, url, jwt))
        .header("Content-Type", "application/json")
        .header("Origin", "https://zcode.z.ai")
        .header("X-Aliyun-Captcha-Verify-Param", captcha_param)
        .body(json!({ "invite_code": code }).to_string());
    if !captcha_region.is_empty() {
        spec = spec.header("X-Aliyun-Captcha-Verify-Region", captcha_region);
    }
    match net::smart_fetch(spec).await {
        Ok(r) => (r.status, serde_json::from_str(&r.text).ok(), r.text),
        Err(e) => (0, None, e.msg),
    }
}

// ---------------------------------------------------------------------------
// ONBOARDING REFERRAL OTOMATIS — dipanggil zr buat (akun baru) & watcher klaim.
// Alur web yang direplikasi (HAR 2026-10-22): daftar -> bind kode (captcha) ->
// kirim pesan. Captcha tetap digeser manusia di jendela kecil; sisanya request.
// ---------------------------------------------------------------------------

/// BIND OTOMATIS untuk satu akun — tanpa prompt, selalu koneksi LANGSUNG
/// (pool proxy Webshare khusus menu [4] Buat akun baru).
/// Return true bila akun ter-bind (termasuk kasus sudah ter-bind sebelumnya).
pub async fn auto_bind_new_account(name: &str, code: &str) -> bool {
    let Ok(acc) = store::load_account(name) else {
        outln("  [!] Referral: akun tidak bisa dibaca — bind dilewati.");
        return false;
    };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        outln("  [!] Referral: snapshot tidak berisi token ZCode — bind dilewati.");
        return false;
    }
    // sudah ter-bind? captcha tidak perlu dibuka
    let (_, sj, _) = api_referral_get(SUMMARY_URL, &jwt).await;
    if let Some(j) = sj.filter(|j| api_ok(Some(j))) {
        if already_bound(&j) {
            outln("  [i] Referral: akun sudah ter-bind sebuah kode — dilewati.");
            return true;
        }
    }
    let label = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), name);
    // identitas per akun: deviceMid milik akun — bind lewat koneksi langsung
    let dev = crate::device::ensure_for_account(name, &acc.meta);
    crate::device::set_active(Some(dev.clone()));
    logging::set_active_proxy("");
    let (scene, prefix, region) = captcha_config().await;
    outln(&format!(
        "  [>] Referral: jendela captcha terbuka — geser untuk bind kode {} ...",
        code
    ));
    let Some(param) = captcha_window::open(
        &label,
        "Referral Otomatis",
        &format!("Geser captcha untuk memakai kode referral <b>{}</b>.", html_escape(code)),
        &scene,
        &prefix,
        &region,
        180_000,
        &logging::get_active_proxy(),
    )
    .await else {
        outln("  [!] Captcha referral tidak diselesaikan — bind bisa diulang: zr referral <link> <akun>");
        return false;
    };
    let (status, j, text) = bind_code_via_api(&jwt, code, &param, &region).await;
    let (status, j, text) = if matches!(status, 401 | 403 | 404) {
        bind_code_via_api_alt(&jwt, code, &param, &region).await
    } else {
        (status, j, text)
    };
    let ok = j
        .as_ref()
        .filter(|j| api_ok(Some(j)))
        .map(|j| j.pointer("/data/bound").and_then(|v| v.as_bool()).unwrap_or(true))
        .unwrap_or(false);
    if ok {
        outln(&format!("  [OK] Referral: kode {} ter-bind ke {}.", code, name));
        logging::log_info_quiet(&format!("referral auto-bind kode={} akun={}", code, name));
    } else {
        let msg = j
            .as_ref()
            .map(|j| server_msg(Some(j), status, &text))
            .unwrap_or_else(|| text.chars().take(160).collect());
        outln(&format!("  [x] Referral: bind ditolak server: {}", msg));
    }
    ok
}

/// Tugas reward `send_message`: kirim satu pesan chat atas nama akun.
/// Jalur 1: coding completions (api.z.ai) dengan token bisnis + deviceMid akun —
/// lalu lintas yang dihitung ZCode. Jalur 2 (cadangan): chat web chat.z.ai
/// dengan token sesi tersimpan. Setiap jalur diverifikasi lewat summary reward;
/// server yang memutuskan task tercatat atau tidak.
pub async fn complete_message_task(name: &str) -> bool {
    async fn send_task_done(jwt: &str) -> Option<bool> {
        let (_, sj, _) = api_referral_get(SUMMARY_URL, jwt).await;
        sj.filter(|j| api_ok(Some(j)))
            .map(|j| summary_invitee_tasks(&j).iter().any(|(k, d)| k == "send_message" && *d))
    }
    let Ok(acc) = store::load_account(name) else {
        return false;
    };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return false;
    }
    if send_task_done(&jwt).await == Some(true) {
        return true;
    }

    // jalur 1 — coding completions (token bisnis + deviceMid akun)
    let business = net::decrypt_field(&acc.cred_obj, "oauth:zai:access_token");
    if !business.is_empty() {
        let dev = crate::device::ensure_for_account(name, &acc.meta);
        let mut sent = false;
        for model in ["GLM-5.3-Flash", "glm-5.3-flash", "glm-5.4", "GLM-5.4", "glm-4.6", "glm-4.5-flash", "glm-4.5"] {
            let (st, _, _) = coding_send_once(&business, &dev.device_mid, model).await;
            if st == 200 {
                sent = true;
                break;
            }
        }
        if sent {
            outln("  [i] Pesan chat terkirim via API coding — menunggu server mencatat tugasnya ...");
            crate::zproc::sleep_ms(2500).await;
            if send_task_done(&jwt).await == Some(true) {
                return true;
            }
        }
    }

    // jalur 2 — chat web chat.z.ai (token sesi tersimpan)
    if let Some(sess) = store::load_chat_session_token(&acc.meta) {
        if let Some(model) = chat_default_model(&sess).await {
            let (st, _, _) = chat_zai_send_once(&sess, &model).await;
            if st == 200 {
                outln("  [i] Pesan chat terkirim via chat web — menunggu server mencatat tugasnya ...");
                crate::zproc::sleep_ms(2500).await;
                if send_task_done(&jwt).await == Some(true) {
                    return true;
                }
            }
        }
    }
    false
}

async fn coding_send_once(business: &str, mid: &str, model: &str) -> (u16, Option<Value>, String) {
    let spec = net::balance_headers_spec_with_mid(Method::POST, CODING_COMPLETIONS_URL, business, mid)
        .header("Content-Type", "application/json")
        .timeout(30000)
        .body(
            json!({
                "model": model,
                "messages": [{ "role": "user", "content": "Hai" }],
                "stream": false,
                "max_tokens": 16
            })
            .to_string(),
        );
    match net::smart_fetch(spec).await {
        Ok(r) => (r.status, serde_json::from_str(&r.text).ok(), r.text),
        Err(e) => (0, None, e.msg),
    }
}

/// Id model chat web pertama yang memuat "glm" (daftar /api/models — HAR 2026-12-20 entry 2).
async fn chat_default_model(sess: &str) -> Option<String> {
    let spec = net::ReqSpec::get(format!("{}/api/models", flows::CHAT_ZAI))
        .header("Authorization", format!("Bearer {}", sess))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("x-region", "overseas")
        .timeout(12000);
    let r = net::smart_fetch_direct_first(spec).await.ok()?;
    let j: Value = serde_json::from_str(&r.text).ok()?;
    let arr = j.get("data")?.as_array()?;
    arr.iter()
        .filter_map(|m| m.get("id").and_then(|v| v.as_str()))
        .find(|id| id.to_lowercase().contains("glm") && !id.to_lowercase().contains("embedding"))
        .map(|s| s.to_string())
}

async fn chat_zai_send_once(sess: &str, model: &str) -> (u16, Option<Value>, String) {
    let mut spec = net::ReqSpec::post(format!("{}/api/chat/completions", flows::CHAT_ZAI))
        .header("Authorization", format!("Bearer {}", sess))
        .header("Origin", flows::CHAT_ZAI)
        .header("x-region", "overseas")
        .header("Content-Type", "application/json")
        .timeout(30000)
        .body(
            json!({
                "model": model,
                "messages": [{ "role": "user", "content": "Hai" }],
                "stream": false
            })
            .to_string(),
        );
    if !flows::is_token_v2_jwt(sess) {
        spec = spec.header("Cookie", format!("token={}", sess));
    }
    match net::smart_fetch(spec).await {
        Ok(r) => (r.status, serde_json::from_str(&r.text).ok(), r.text),
        Err(e) => (0, None, e.msg),
    }
}

/// Status tugas reward akun (dari summary server) — ringkas.
async fn print_task_status(name: &str) {
    let Ok(acc) = store::load_account(name) else { return };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return;
    }
    let (_, sj, _) = api_referral_get(SUMMARY_URL, &jwt).await;
    let Some(j) = sj.filter(|j| api_ok(Some(j))) else { return };
    let tasks = summary_invitee_tasks(&j);
    if tasks.is_empty() {
        return;
    }
    outln("  Tugas reward akun ini:");
    for (k, done) in &tasks {
        outln(&format!("    [{}] {}", if *done { "x" } else { " " }, task_label(k)));
    }
    let belum: Vec<&str> = tasks
        .iter()
        .filter(|(_, d)| !*d)
        .map(|(k, _)| match k.as_str() {
            "login_device" => "aktifkan akun di aplikasi ZCode (menu [1])",
            "send_message" => "kirim satu pesan chat",
            other => other,
        })
        .collect();
    if belum.is_empty() {
        outln("  [OK] Semua tugas referral akun ini lengkap — reward menyusul di halaman Rewards.");
    } else {
        outln(&format!("  [i] Sisa tugas: {}.", belum.join(" + ")));
    }
}

/// Dipanggil watcher klaim setelah plan akun sukses diklaim: lengkapi sisa
/// onboarding referral (bind bila belum, lalu kirim pesan chat pertama).
pub async fn post_claim_onboarding(name: &str) {
    let Some(code) = saved_referral_code() else { return };
    outln(&format!(
        "\n  [REFERRAL] {} — melengkapi onboarding referral (kode {}) ...",
        name, code
    ));
    auto_bind_new_account(name, &code).await;
    if complete_message_task(name).await {
        outln("  [REFERRAL] [OK] Tugas kirim pesan tercatat server.");
    } else {
        outln("  [REFERRAL] [!] Tugas kirim pesan belum tercatat — kirim satu pesan chat manual di ZCode.");
    }
    print_task_status(name).await;
}

// ---------------------------------------------------------------------------
// STATUS (read-only): zr referral --status [nomor|nama]
// Tarik langsung status 3 tugas reward tiap akun dari server — untuk menjawab
// "kenapa masih Pending" tanpa menebak.
// ---------------------------------------------------------------------------

async fn cmd_referral_status(args: &[String]) -> AResult<()> {
    let positional: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).cloned().collect();
    let names = store::list_account_names();
    if names.is_empty() {
        outln("Belum ada akun tersimpan.");
        logging::set_exit_code(1);
        return Ok(());
    }
    let targets: Vec<String> = match positional.first() {
        Some(t) => match store::resolve_account_name(t, &names) {
            Some(n) => vec![n],
            None => {
                outln(&format!("[x] Akun \"{}\" tidak ditemukan.", t));
                logging::set_exit_code(1);
                return Ok(());
            }
        },
        None => names.clone(),
    };
    browser::clean_stale_login_profiles();
    outln("  STATUS REFERRAL PER AKUN (data langsung dari server)");
    outln("  -----------------------------------------------------------");
    let mut first = true;
    for n in &targets {
        if !first {
            outln("");
        }
        first = false;
        let no = names.iter().position(|x| x == n).map(|p| p + 1).unwrap_or(0);
        let acc = store::load_account(n)?;
        let label = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), n);
        outln(&format!("  [{}] {}", no, label));
        let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
        if jwt.is_empty() {
            outln("      (snapshot tidak berisi token ZCode — perbarui: zr capture)");
            continue;
        }
        let (_, sj, _) = api_referral_get(SUMMARY_URL, &jwt).await;
        let Some(j) = sj.filter(|j| api_ok(Some(j))) else {
            outln("      [x] Gagal mengambil status dari server.");
            continue;
        };
        let bound_inviter = j
            .pointer("/data/invitee/inviter/name_masked")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let Some(inviter) = bound_inviter else {
            outln("      Belum memakai kode referral (belum ter-bind) — bisa dipakai via menu [5].");
            continue;
        };
        outln(&format!("      Ter-bind ke pengundang {}", inviter));
        let tasks = summary_invitee_tasks(&j);
        for (k, done) in &tasks {
            outln(&format!("      [{}] {}", if *done { "x" } else { " " }, task_label(k)));
        }
        if let Some(rewards) = j.pointer("/data/invitee/rewards").and_then(|r| r.as_array()) {
            for r in rewards {
                let title = r.get("title").and_then(|v| v.as_str()).unwrap_or("?");
                let state = r.get("state").and_then(|v| v.as_str()).unwrap_or("?");
                let cur = r.get("current").and_then(|v| v.as_i64()).unwrap_or(0);
                let tgt = r.get("target").and_then(|v| v.as_i64()).unwrap_or(0);
                outln(&format!("      Reward \"{}\": {} ({}/{})", title, state, cur, tgt));
            }
        }
        let belum: Vec<String> = tasks.iter().filter(|(_, d)| !*d).map(|(k, _)| task_label(k)).collect();
        if belum.is_empty() {
            outln("      [OK] Semua tugas akun ini selesai. Bila status di daftar pengundang");
            outln("      masih \"Pending\", itu masa tunggu server (di data API ada unlock_at");
            outln("      ±48 jam sejak bind) — tunggu lalu cek lagi di halaman Rewards.");
        } else {
            outln(&format!(
                "      [i] Yang belum dihitung: {} — inilah sebab statusnya masih Pending.",
                belum.join(" + ")
            ));
        }
    }
    Ok(())
}
