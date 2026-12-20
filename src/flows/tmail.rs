// flows/tmail.rs — Temp mail (tmailgo.com), pembuatan mailbox signup & addmail via API
use super::*;

// ---------------------------------------------------------------------------
// tmailgo.com — email sementara untuk pembuatan akun otomatis (HAR 2026-12-03)
// ---------------------------------------------------------------------------

pub const TMAIL: &str = "https://tmailgo.com";
pub const TMAIL_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";

pub(super) fn uuid_v4() -> String {
    let mut b = crypt::random_bytes(16);
    if b.len() < 16 {
        b.resize(16, 0);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

pub async fn tmail_fetch_ex(
    path: &str,
    body: Option<Value>,
    token: Option<&str>,
    extra_headers: &[(&str, &str)],
    timeout_ms: u64,
) -> ApiResp {
    let mut spec = ReqSpec {
        method: if body.is_some() { net::Method::POST } else { net::Method::GET },
        url: format!("{}{}", TMAIL, path),
        headers: vec![
            (String::from("user-agent"), TMAIL_UA.to_string()),
            (String::from("accept"), String::from("*/*")),
            (String::from("origin"), TMAIL.to_string()),
            (String::from("referer"), format!("{}/", TMAIL)),
        ],
        body: None,
        timeout_ms,
        no_redirect: false,
    };
    if let Some(b) = &body {
        spec.headers.push((String::from("content-type"), String::from("application/json")));
        spec.body = Some(b.to_string());
    }
    if let Some(t) = token.filter(|s| !s.is_empty()) {
        spec.headers.push((String::from("x-mailbox-token"), t.to_string()));
        spec.headers.push((String::from("authorization"), format!("Bearer {}", t)));
    }
    for (k, v) in extra_headers {
        spec.headers.push(((*k).to_string(), (*v).to_string()));
    }
    match net::smart_fetch_direct_first(spec).await {
        Ok(r) => {
            let set_cookie = r.set_cookie_header();
            ApiResp { status: r.status, json: serde_json::from_str(&r.text).ok(), text: r.text, set_cookie }
        }
        Err(e) => ApiResp { status: 0, json: None, text: e.msg, set_cookie: None },
    }
}

pub async fn tmail_fetch(path: &str, body: Option<Value>, token: Option<&str>, timeout_ms: u64) -> ApiResp {
    tmail_fetch_ex(path, body, token, &[], timeout_ms).await
}

/// Bagian lokal email acak ala "ameliassinta": suku kata + angka.
#[allow(dead_code)]
pub fn random_local_part() -> String {
    let a = ["ama", "bella", "cin", "dara", "elia", "fina", "gita", "hana", "inta", "jaya", "kira", "lina", "maya", "nina", "okta", "puti", "rina", "sari", "tira", "ulia", "vina", "wati", "yani", "zara"];
    let b = ["sinta", "lia", "wati", "bell", "ka", "nda", "mi", "ra", "sha", "lita", "ndra", "wan", "ika", "manik", "ova", "tha"];
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let pa = a[rng.gen_range(0..a.len())];
    let pb = b[rng.gen_range(0..b.len())];
    format!("{}{}{}", pa, pb, 10 + rng.gen_range(0..890))
}

/// Password kuat acak: huruf besar/kecil + angka + simbol.
pub fn random_strong_password() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    format!(
        "Zx{}*Aa{}",
        crypt::b64url(&crypt::random_bytes(9)),
        10 + rng.gen_range(0..89)
    )
}

/// Pastikan password memenuhi syarat kekuatan chat.z.ai (hindari `PASSWORD_TOO_WEAK`):
/// minimal 10 karakter, memuat huruf besar, huruf kecil, angka, dan simbol.
pub fn is_strong_password(p: &str) -> bool {
    p.len() >= 10
        && p.chars().any(|c| c.is_ascii_uppercase())
        && p.chars().any(|c| c.is_ascii_lowercase())
        && p.chars().any(|c| c.is_ascii_digit())
        && p.chars().any(|c| !c.is_ascii_alphanumeric())
}

/// Password default untuk akun z.ai baru: memakai flag `--password` bila diberi,
/// selain itu memakai `accountPassword` di `config.json` (mis. `Subang22*Subang22*`)
/// bila kuat, atau jatuh ke `random_strong_password()`.
pub fn default_zai_password(override_pw: Option<&str>) -> String {
    if let Some(p) = override_pw.map(str::trim).filter(|s| !s.is_empty()) {
        return p.to_string();
    }
    let cfg_pw = crate::cfg::cfg().account_password.clone();
    if is_strong_password(&cfg_pw) {
        cfg_pw
    } else {
        random_strong_password()
    }
}

fn tmail_domains_cache() -> &'static std::sync::Mutex<Option<(i64, Vec<String>)>> {
    static C: std::sync::OnceLock<std::sync::Mutex<Option<(i64, Vec<String>)>>> =
        std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(None))
}

fn tmail_domains_fetch_lock() -> &'static tokio::sync::Mutex<()> {
    static L: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub async fn tmail_domains() -> Result<Vec<String>, String> {
    {
        let c = tmail_domains_cache().lock().unwrap();
        if let Some((at, doms)) = c.as_ref() {
            if logging::now_ms() - *at < 600_000 && !doms.is_empty() {
                return Ok(doms.clone());
            }
        }
    }
    let _guard = tmail_domains_fetch_lock().lock().await;
    {
        let c = tmail_domains_cache().lock().unwrap();
        if let Some((at, doms)) = c.as_ref() {
            if logging::now_ms() - *at < 600_000 && !doms.is_empty() {
                return Ok(doms.clone());
            }
        }
    }
    let r = tmail_fetch("/api/domains/list", None, None, 10000).await;
    let mut doms: Vec<String> = Vec::new();
    if let Some(arr) = r.json.as_ref().and_then(|j| j.as_array()) {
        for d in arr {
            let verified = d.get("is_verified").and_then(|v| v.as_bool()).unwrap_or(false);
            let approved = d.get("admin_approval").and_then(|v| v.as_str()).unwrap_or("") == "approved";
            if verified && approved {
                if let Some(name) = d.get("domain_name").and_then(|v| v.as_str()) {
                    doms.push(name.to_lowercase());
                }
            }
        }
    }
    if doms.is_empty() {
        return Err(format!("tmailgo.com: daftar domain kosong (HTTP {})", r.status));
    }
    *tmail_domains_cache().lock().unwrap() = Some((logging::now_ms(), doms.clone()));
    Ok(doms)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailSource {
    Tmailgo,
    CustomWorker,
    CustomImap,
}

pub struct TmailMailbox {
    pub email: String,
    pub password: String,
    pub token: String,
    pub source: MailSource,
}

/// Buat mailbox acak di tmailgo.com memakai protokol 2-fase (`/api/mailbox/generate`).
pub async fn tmail_create_mailbox(desired_pw: &str) -> Result<TmailMailbox, String> {
    let excl = crate::cmds_buat::blocked_mail_domains();
    tmail_create_mailbox_ex(desired_pw, &excl).await
}

/// Versi dengan daftar domain yang DIHINDARI: z.ai menolak domain-email
/// sementara ("EMAIL_DOMAIN_BLOCKED") — hanya domain aktif yang TIDAK dalam
/// masa jeda blokir 1 minggu yang dikirim ke `POST /api/mailbox/generate`.
/// PENTING: TIDAK PERNAH mereset daftar blokir secara otomatis saat semua domain
/// diblokir — domain yang diblokir wajib dijeda penuh 1 minggu sebelum dipakai lagi.
pub async fn tmail_create_mailbox_ex(_desired_pw: &str, exclude_domains: &[String]) -> Result<TmailMailbox, String> {
    let doms_all = tmail_domains().await?;
    let mut last_err = String::new();
    for attempt in 0..3 {
        let fresh_blocked = crate::cmds_buat::blocked_mail_domains();
        let doms: Vec<String> = doms_all
            .iter()
            .filter(|d| {
                !exclude_domains.iter().any(|x| x.eq_ignore_ascii_case(d))
                    && !fresh_blocked.iter().any(|x| x.eq_ignore_ascii_case(d))
            })
            .cloned()
            .collect();
        if doms.is_empty() {
            let hint = crate::cmds_buat::soonest_blocked_hint(&doms_all)
                .map(|h| format!(" (terdekat aktif lagi: {})", h))
                .unwrap_or_default();
            return Err(format!(
                "ALL_DOMAINS_BLOCKED: Semua domain tmailgo.com ({}) sedang dalam masa jeda blokir 1 minggu{}. Tambahkan domain sendiri di menu Domain atau tunggu jeda berakhir.",
                doms_all.len(),
                hint
            ));
        }

        let req_id_prep = uuid_v4();
        let prep = tmail_fetch_ex(
            "/api/mailbox/generate",
            Some(json!({ "phase": "prepare", "domains": doms })),
            None,
            &[("x-generation-request-id", &req_id_prep)],
            10000,
        )
        .await;
        if prep.status == 429 {
            return Err(format!("tmailgo.com: HTTP 429 ({})", api_msg(&prep)));
        }
        let capability = prep
            .json
            .as_ref()
            .filter(|j| j.get("status").and_then(|v| v.as_str()) == Some("prepared"))
            .and_then(|j| j.get("capability"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let Some(capability) = capability else {
            last_err = api_msg(&prep);
            if attempt < 2 {
                crate::zproc::sleep_ms(120).await;
            }
            continue;
        };

        let req_id_commit = uuid_v4();
        let comm = tmail_fetch_ex(
            "/api/mailbox/generate",
            Some(json!({ "phase": "commit", "capability": capability })),
            None,
            &[("x-generation-request-id", &req_id_commit)],
            10000,
        )
        .await;
        if comm.status == 429 {
            return Err(format!("tmailgo.com: HTTP 429 ({})", api_msg(&comm)));
        }
        let ok = comm.status == 200
            && comm
                .json
                .as_ref()
                .and_then(|j| j.get("status"))
                .and_then(|v| v.as_str())
                == Some("complete");
        if ok {
            let email = comm
                .json
                .as_ref()
                .and_then(|j| j.get("email"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let token = comm
                .json
                .as_ref()
                .and_then(|j| j.get("token"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut password = comm
                .json
                .as_ref()
                .and_then(|j| j.get("password"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !email.is_empty() && !token.is_empty() {
                // Verifikasi ketat: jangan pernah pakai domain yang masuk daftar jeda blokir 1 minggu!
                let ret_dom = email.split('@').nth(1).unwrap_or("").to_lowercase();
                if !ret_dom.is_empty()
                    && (exclude_domains.iter().any(|x| x.eq_ignore_ascii_case(&ret_dom))
                        || crate::cmds_buat::is_mail_domain_blocked(&ret_dom).is_some())
                {
                    last_err = format!("server tmailgo mengembalikan domain yang sedang diblokir ({})", ret_dom);
                    if attempt < 2 {
                        crate::zproc::sleep_ms(120).await;
                    }
                    continue;
                }
                if password.is_empty() {
                    let pw_r = tmail_fetch(
                        "/api/mailbox/password",
                        Some(json!({ "email": email })),
                        Some(&token),
                        6000,
                    )
                    .await;
                    if let Some(pw) = pw_r.json.as_ref().and_then(|j| j.get("password")).and_then(|v| v.as_str()) {
                        password = pw.to_string();
                    }
                }
                return Ok(TmailMailbox {
                    email,
                    password,
                    token,
                    source: MailSource::Tmailgo,
                });
            }
        }
        last_err = api_msg(&comm);
        if attempt < 2 {
            crate::zproc::sleep_ms(120).await;
        }
    }
    Err(format!("tmailgo.com: gagal membuat mailbox acak ({})", last_err))
}

/// Pembuat mailbox terpadu untuk pembuatan akun otomatis:
/// mendukung domain sendiri (Server Tmail Cloudflare Worker identik tmailgo.com maupun
/// catch-all IMAP) & tmailgo.com sesuai mode pilihan user, dan SELALU melewati domain
/// yang sedang dalam masa jeda blokir 1 minggu.
pub async fn create_signup_mailbox(desired_pw: &str) -> Result<TmailMailbox, String> {
    use crate::custom_mail::{self, mailboxes::SavedMailbox, DomainMode, ReceiverBackend};

    let cfg = custom_mail::load_config();
    let blocked = crate::cmds_buat::blocked_mail_domains();
    let has_custom_domains = !cfg.domains.is_empty();
    let active_backend = cfg.active_backend();
    let custom_ok = active_backend.is_some();

    let make_custom = |dom: String| async {
        let now_str = chrono::Local::now().format("%d/%m %H:%M").to_string();
        match active_backend {
            Some(ReceiverBackend::WorkerApi) => {
                let mb = custom_mail::worker_api::worker_generate_mailbox(
                    &cfg.worker_url,
                    &cfg.worker_api_key,
                    &[dom],
                    desired_pw,
                )
                .await?;
                let _ = custom_mail::mailboxes::upsert_mailbox(SavedMailbox {
                    email: mb.email.clone(),
                    password: mb.password.clone(),
                    token: mb.token.clone(),
                    source: String::from("worker"),
                    created_at: now_str,
                });
                Ok(TmailMailbox {
                    email: mb.email,
                    password: mb.password,
                    token: mb.token,
                    source: MailSource::CustomWorker,
                })
            }
            Some(ReceiverBackend::Imap) => {
                let email = custom_mail::generate_custom_email(&dom);
                let _ = custom_mail::mailboxes::upsert_mailbox(SavedMailbox {
                    email: email.clone(),
                    password: desired_pw.to_string(),
                    token: String::new(),
                    source: String::from("imap"),
                    created_at: now_str,
                });
                Ok(TmailMailbox {
                    email,
                    password: desired_pw.to_string(),
                    token: String::new(),
                    source: MailSource::CustomImap,
                })
            }
            _ => Err(String::from(
                "CUSTOM_CONFIG_ERROR: Penerima email domain sendiri belum diatur. Buka Kelola Domain → tab Server Tmail (Cloudflare) atau Inbox IMAP.",
            )),
        }
    };

    match cfg.mode {
        DomainMode::CustomOnly => {
            if !has_custom_domains {
                return Err(String::from(
                    "CUSTOM_CONFIG_ERROR: Mode 'Hanya Domain Sendiri' aktif tetapi daftar domain sendiri masih kosong. Tambahkan domain di tombol Kelola Domain.",
                ));
            }
            if !custom_ok {
                return Err(String::from(
                    "CUSTOM_CONFIG_ERROR: Penerima email domain sendiri belum diatur. Buka Kelola Domain → tab Server Tmail (Cloudflare) atau Inbox IMAP agar kode verifikasi terbaca otomatis.",
                ));
            }
            if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                return make_custom(dom).await;
            }
            let hint = crate::cmds_buat::soonest_blocked_hint(&cfg.domains)
                .map(|h| format!(" (terdekat aktif lagi: {})", h))
                .unwrap_or_default();
            Err(format!(
                "ALL_DOMAINS_BLOCKED: Semua domain sendiri ({}) sedang dalam masa jeda blokir 1 minggu{}. Tambahkan domain baru atau tunggu jeda berakhir.",
                cfg.domains.len(),
                hint
            ))
        }
        DomainMode::CustomFirst => {
            if has_custom_domains && custom_ok {
                if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                    return make_custom(dom).await;
                }
                // Semua domain sendiri sedang jeda 1 minggu -> fallback ke tmailgo.com yang TIDAK diblokir
                match tmail_create_mailbox_ex(desired_pw, &blocked).await {
                    Ok(mb) => Ok(mb),
                    Err(e) if e.starts_with("ALL_DOMAINS_BLOCKED:") => {
                        let mut all = cfg.domains.clone();
                        if let Ok(tm) = tmail_domains().await {
                            all.extend(tm);
                        }
                        let hint = crate::cmds_buat::soonest_blocked_hint(&all)
                            .map(|h| format!(" (terdekat aktif lagi: {})", h))
                            .unwrap_or_default();
                        Err(format!(
                            "ALL_DOMAINS_BLOCKED: Semua domain sendiri dan tmailgo.com sedang dalam masa jeda blokir 1 minggu{}. Tambahkan domain baru di menu Domain atau tunggu jeda berakhir.",
                            hint
                        ))
                    }
                    Err(e) => Err(e),
                }
            } else {
                if has_custom_domains && !custom_ok {
                    static WARNED_RECEIVER: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !WARNED_RECEIVER.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        outln("  [!] Domain sendiri sudah diisi tetapi Server Tmail (Cloudflare) / Inbox IMAP belum diatur — memakai tmailgo.com sementara (atur di tombol Kelola Domain).");
                    }
                }
                tmail_create_mailbox_ex(desired_pw, &blocked).await
            }
        }
        DomainMode::Combined => {
            let custom_avail: Vec<String> = if has_custom_domains && custom_ok {
                cfg.domains
                    .iter()
                    .filter(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            let tmail_avail: Vec<String> = match tmail_domains().await {
                Ok(all) => all
                    .into_iter()
                    .filter(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)))
                    .collect(),
                Err(_) => Vec::new(),
            };
            let total = custom_avail.len() + tmail_avail.len();
            if total == 0 {
                let mut all = cfg.domains.clone();
                if let Ok(tm) = tmail_domains().await {
                    all.extend(tm);
                }
                let hint = crate::cmds_buat::soonest_blocked_hint(&all)
                    .map(|h| format!(" (terdekat aktif lagi: {})", h))
                    .unwrap_or_default();
                return Err(format!(
                    "ALL_DOMAINS_BLOCKED: Semua domain (domain sendiri & tmailgo.com) sedang dalam masa jeda blokir 1 minggu{}.",
                    hint
                ));
            }
            use rand::Rng;
            let pick_idx = rand::thread_rng().gen_range(0..total);
            if pick_idx < custom_avail.len() {
                if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                    return make_custom(dom).await;
                }
            }
            if !tmail_avail.is_empty() {
                if let Ok(mb) = tmail_create_mailbox_ex(desired_pw, &blocked).await {
                    return Ok(mb);
                }
            }
            if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                return make_custom(dom).await;
            }
            Err(String::from(
                "ALL_DOMAINS_BLOCKED: Tidak ada domain aktif yang tersedia saat ini.",
            ))
        }
        DomainMode::TmailOnly => tmail_create_mailbox_ex(desired_pw, &blocked).await,
    }
}

/// Pra-cek cepat SEBELUM membuka jendela captcha: pastikan minimal 1 domain aktif
/// (tidak dalam masa jeda blokir 1 minggu) siap dipakai.
pub async fn ensure_signup_domain_available() -> Result<(), String> {
    use crate::custom_mail::{self, DomainMode};

    let cfg = custom_mail::load_config();
    let blocked = crate::cmds_buat::blocked_mail_domains();
    let custom_active: Vec<String> = if !cfg.domains.is_empty() && cfg.custom_ready() {
        cfg.domains
            .iter()
            .filter(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    match cfg.mode {
        DomainMode::CustomOnly => {
            if cfg.domains.is_empty() {
                return Err(String::from(
                    "Mode 'Hanya Domain Sendiri' aktif tetapi belum ada domain ditambahkan. Buka Kelola Domain untuk menambah domain.",
                ));
            }
            if !cfg.custom_ready() {
                return Err(String::from(
                    "Penerima email domain sendiri belum diatur. Buka Kelola Domain → tab Server Tmail (Cloudflare) atau Inbox IMAP terlebih dahulu.",
                ));
            }
            if custom_active.is_empty() {
                let hint = crate::cmds_buat::soonest_blocked_hint(&cfg.domains)
                    .map(|h| format!(" (terdekat aktif lagi: {})", h))
                    .unwrap_or_default();
                return Err(format!(
                    "Semua domain sendiri ({}) sedang dalam masa jeda blokir 1 minggu{}. Tambahkan domain baru atau tunggu jeda berakhir.",
                    cfg.domains.len(),
                    hint
                ));
            }
            Ok(())
        }
        DomainMode::CustomFirst | DomainMode::Combined => {
            if !custom_active.is_empty() {
                return Ok(());
            }
            if let Ok(tm) = tmail_domains().await {
                let tm_active = tm
                    .iter()
                    .any(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)));
                if tm_active {
                    return Ok(());
                }
                let mut all = cfg.domains.clone();
                all.extend(tm);
                let hint = crate::cmds_buat::soonest_blocked_hint(&all)
                    .map(|h| format!(" (terdekat aktif lagi: {})", h))
                    .unwrap_or_default();
                return Err(format!(
                    "Semua domain yang tersedia sedang dalam masa jeda blokir 1 minggu{}. Tambahkan domain sendiri di menu Domain atau tunggu jeda berakhir.",
                    hint
                ));
            }
            Ok(())
        }
        DomainMode::TmailOnly => {
            if let Ok(tm) = tmail_domains().await {
                let tm_active = tm
                    .iter()
                    .any(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)));
                if !tm_active {
                    let hint = crate::cmds_buat::soonest_blocked_hint(&tm)
                        .map(|h| format!(" (terdekat aktif lagi: {})", h))
                        .unwrap_or_default();
                    return Err(format!(
                        "Semua domain tmailgo.com ({}) sedang dalam masa jeda blokir 1 minggu{}. Tambahkan domain sendiri di menu Domain atau tunggu jeda berakhir.",
                        tm.len(),
                        hint
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Cek daftar link verifikasi sesuai sumber mailbox (tmailgo API, Server Tmail Worker, atau IMAP catch-all).
pub async fn list_verify_links(source: MailSource, recipient: &str, token: &str) -> Vec<(String, String)> {
    match source {
        MailSource::Tmailgo => tmail_list_verify_links(recipient, token).await,
        MailSource::CustomWorker => {
            crate::custom_mail::worker_api::worker_list_verify_links(recipient, token).await
        }
        MailSource::CustomImap => crate::custom_mail::imap_list_verify_links(recipient).await,
    }
}

/// Cek inbox sekali sesuai sumber mailbox.
pub async fn check_verify_once(source: MailSource, recipient: &str, token: &str) -> Option<(String, String)> {
    list_verify_links(source, recipient, token).await.into_iter().next()
}

/// Long-poll PUSH instan khusus CustomWorker (Durable Object v3): menahan koneksi hingga email masuk
/// (<150ms latensi dari Cloudflare Email Routing, tanpa polling loop maupun delay KV 15–60 dtk).
pub async fn wait_verify_links_custom_worker(
    recipient: &str,
    token: &str,
    wait_sec: u64,
    exclude_tokens: &[String],
) -> Vec<(String, String)> {
    crate::custom_mail::worker_api::worker_wait_verify_links(
        recipient,
        token,
        wait_sec,
        exclude_tokens,
    )
    .await
}

pub async fn tmail_list_emails(recipient: &str, token: &str) -> Option<Value> {
    let r = tmail_fetch(
        &format!("/api/emails/list?recipient={}", urlencoding_escape(recipient)),
        None,
        Some(token),
        12000,
    )
    .await;
    if r.status == 200 && r.json.as_ref().and_then(|j| j.get("emails")).and_then(|v| v.as_array()).is_some() {
        return r.json.and_then(|j| j.get("emails").cloned());
    }
    None
}

pub async fn tmail_email_detail(recipient: &str, id: &str, token: &str) -> Option<Value> {
    static DETAIL_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Value>>> =
        std::sync::OnceLock::new();
    let cache = DETAIL_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let key = format!("{}:{}", recipient, id);
    if let Some(v) = cache.lock().unwrap().get(&key).cloned() {
        return Some(v);
    }
    let r = tmail_fetch(
        &format!("/api/emails/detail?recipient={}&id={}", urlencoding_escape(recipient), urlencoding_escape(id)),
        None,
        Some(token),
        8000,
    )
    .await;
    let em = r.json.and_then(|j| j.get("email").cloned());
    if let Some(ref v) = em {
        let mut m = cache.lock().unwrap();
        if m.len() > 128 {
            m.clear();
        }
        m.insert(key, v.clone());
    }
    em
}

/// Kumpulkan SEMUA link verifikasi z.ai dari inbox (dedup per token, urut
/// sesuai daftar inbox API). Penting: begitu resend_email dipicu, z.ai
/// mengganti token verifikasi — email PERTAMA yang baru muncul di inbox
/// sesudahnya membawa token lama yang sudah mati, sementara email hasil
/// resend (token baru) bisa datang belakangan. Pemanggil perlu semua
/// kandidat agar bisa mencoba token berikutnya.
pub async fn tmail_list_verify_links(recipient: &str, token: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen_tokens: Vec<String> = Vec::new();
    let Some(list) = tmail_list_emails(recipient, token).await else {
        return out;
    };
    static RE_LINK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static RE_VERIFY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static RE_ZAI: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re_link = RE_LINK.get_or_init(|| regex::Regex::new(r#"(?i)https://chat\.z\.ai/auth/[^\s"'<>\\]+"#).unwrap());
    let re_verify = RE_VERIFY.get_or_init(|| regex::Regex::new(r#"(?i)https://chat\.z\.ai/auth/verify[^ \r\n"'<>)\\]+"#).unwrap());
    let re_zai = RE_ZAI.get_or_init(|| regex::Regex::new(r"(?i)z\.ai").unwrap());
    for it in list.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let Some(id) = it.get("id") else { continue };
        let id = match id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let from = format!(
            "{} {}",
            it.get("sender").and_then(|v| v.as_str()).unwrap_or(""),
            it.get("sender_name").and_then(|v| v.as_str()).unwrap_or("")
        );
        if !re_zai.is_match(&from) {
            continue;
        }
        let preview = it.get("preview").and_then(|v| v.as_str()).unwrap_or("");
        let mut link = re_link
            .find(preview)
            .map(|m| m.as_str().to_string())
            .filter(|l| l.to_lowercase().contains("token="));
        if link.is_none() || !link.as_ref().map(|l| l.to_lowercase().contains("token=")).unwrap_or(false) {
            let det = tmail_email_detail(recipient, &id, token).await;
            let body = det
                .map(|d| {
                    format!(
                        "{}\n{}",
                        d.get("body_text").and_then(|v| v.as_str()).unwrap_or(""),
                        d.get("body_html").and_then(|v| v.as_str()).unwrap_or("")
                    )
                })
                .unwrap_or_default();
            link = re_verify.find(&body).map(|m| m.as_str().to_string()).or(link);
        }
        let Some(l) = link else { continue };
        if !l.to_lowercase().contains("token=") {
            continue;
        }
        let cleaned = l.replace("&amp;", "&");
        let cleaned = cleaned.trim_end_matches(['.', ',', ';']).to_string();
        let tok = parse_verify_link(&cleaned).map(|p| p.token).unwrap_or_default();
        if tok.is_empty() || seen_tokens.contains(&tok) {
            continue;
        }
        seen_tokens.push(tok);
        let subject = it.get("subject").and_then(|v| v.as_str()).unwrap_or("").to_string();
        out.push((cleaned, subject));
    }
    out
}

/// Cek inbox sekali; return {link, subject} bila email verifikasi z.ai sudah masuk.
#[allow(dead_code)]
pub async fn tmail_check_verify_once(recipient: &str, token: &str) -> Option<(String, String)> {
    tmail_list_verify_links(recipient, token).await.into_iter().next()
}

/// Login mailbox tmail yang SUDAH ada via request (bukan signup baru):
/// POST /api/auth/login → token mailbox (header x-mailbox-token/Bearer).
/// Terbukti dari probe langsung: 200 + token untuk kredensial benar,
/// 401 INVALID_CREDENTIALS untuk password salah.
pub async fn tmail_login(email: &str, password: &str) -> Result<String, String> {
    let spec = ReqSpec::post(format!("{}/api/auth/login", TMAIL))
        .header("user-agent", TMAIL_UA)
        .header("accept", "*/*")
        .header("origin", TMAIL)
        .header("referer", format!("{}/", TMAIL))
        .header("content-type", "application/json")
        .body(json!({ "email": email, "password": password }).to_string());
    let r = match net::smart_fetch(spec).await {
        Ok(r) => r,
        Err(e) => return Err(format!("gagal menghubungi tmail: {}", e.msg)),
    };
    let j: Option<Value> = serde_json::from_str(&r.text).ok();
    let ok = r.status == 200
        && j.as_ref().and_then(|x| x.get("success")).and_then(|v| v.as_bool()) == Some(true);
    let tok = j
        .as_ref()
        .and_then(|x| x.get("token"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if ok && !tok.is_empty() {
        Ok(tok)
    } else {
        Err(j.as_ref()
            .and_then(|x| x.get("error").or_else(|| x.get("message")))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("HTTP {}", r.status)))
    }
}

/// TAMBAH AKUN 100% VIA REQUEST (tanpa browser, tanpa paste link):
/// login mailbox tmail via API → kirim ulang email verifikasi → pantau inbox
/// via API → finalisasi akun → sesi → simpan. Syarat: mailbox-nya tmail.pk
/// dan password mailbox diketahui (default: accountPassword di config.json).
/// Return (meta akun, password z.ai yang terpakai).
pub async fn addmail_via_request(
    email: &str,
    mailbox_password: &str,
    name_arg: Option<&str>,
    auto_switch: Option<bool>,
) -> Result<(Value, String), String> {
    let username = email.split('@').next().unwrap_or("").to_string();
    let token = tmail_login(email, mailbox_password).await?;
    outln("  [OK] Mailbox tmail terbuka via request — inbox dipantau via API (tanpa browser).");

    // status akun dari respons resend: sukses = masih pending (lanjut);
    // pesan "pending" server = SUDAH terverifikasi → jalur email memang mati.
    let r = resend_verification_email(email, &username).await;
    let msg = api_msg(&r);
    let re_pending = regex::Regex::new(r"(?i)pending").unwrap();
    let success_true = r.json.as_ref().and_then(|j| j.get("success")).and_then(|v| v.as_bool()) == Some(true);
    if r.status == 200 && success_true {
        outln(&format!("  [OK] Email verifikasi dikirim ke {} — menunggu masuk inbox ...", email));
    } else if re_pending.is_match(&msg) {
        return Err(String::from(
            "akun ini SUDAH terverifikasi — email verifikasi tidak akan dikirim. Pilihan tanpa browser: adopsi token (zr login <email> --token @file); atau captcha sekali lewat jendela login",
        ));
    } else {
        return Err(format!("server menolak kirim ulang verifikasi: {}", msg));
    }

    let t0 = logging::now_ms();
    let wait_ms: i64 = 240_000;
    let mut last_beat = t0;
    // inbox bisa memuat email verifikasi LAMA yang tokennya sudah digantikan
    // resend berikutnya — tiap token baru di inbox dicoba berurutan, dan token
    // yang ditolak server ("invalid/expired") dilewati tanpa menggagalkan akun
    let mut tried: Vec<String> = Vec::new();
    loop {
        if logging::now_ms() - t0 > wait_ms {
            return Err(String::from(
                "email verifikasi tidak kunjung masuk inbox tmail (240 dtk) — buka tmailgo.com manual, salin link-nya, lalu: zr addmail --finish <email> --link <link>",
            ));
        }
        crate::zproc::sleep_ms(2500).await;
        for (link, _subject) in tmail_list_verify_links(email, &token).await {
            let tok = parse_verify_link(&link).map(|p| p.token).unwrap_or_default();
            if tok.is_empty() || tried.contains(&tok) {
                continue;
            }
            tried.push(tok);
            outln("\n  [OK] Link verifikasi diambil dari inbox via API — memfinalisasi akun ...");
            match addmail_finalize(&link, email, &username, name_arg, auto_switch).await {
                Ok(hasil) => return Ok(hasil),
                Err(e) => {
                    let low = e.to_lowercase();
                    if low.contains("invalid") || low.contains("expired") || low.contains("kedaluwarsa") {
                        outln("  [i] Token ditolak server (token lama hasil resend?) — mencari email verifikasi lain di inbox ...");
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        if logging::now_ms() - last_beat >= 30_000 {
            last_beat = logging::now_ms();
            outln(&format!("  [i] masih memantau inbox ... ({}dtk)", (logging::now_ms() - t0) / 1000));
        }
    }
}

/// Finalisasi akun dari link verifikasi (jalur otomatis): validasi token →
/// set password (konvensi tool: email-nya sendiri; fallback acak bila ditolak
/// server) → sesi → simpan + rekam token sesi untuk pemulihan tanpa browser.
pub async fn addmail_finalize(
    link: &str,
    email: &str,
    username: &str,
    name_arg: Option<&str>,
    auto_switch: Option<bool>,
) -> Result<(Value, String), String> {
    let parsed = parse_verify_link(link)
        .filter(|p| !p.token.is_empty())
        .ok_or_else(|| String::from("link verifikasi tidak dikenali"))?;
    let v_email = if parsed.email.is_empty() { email.to_string() } else { parsed.email.clone() };
    let v_username = if parsed.username.is_empty() { username.to_string() } else { parsed.username.clone() };
    let v = verify_signup_email(&parsed.token, &v_email, &v_username).await;
    if v.status != 200 || v.json.as_ref().and_then(|j| j.get("success")).and_then(|x| x.as_bool()) != Some(true) {
        return Err(format!("verifikasi token gagal: {}", api_msg(&v)));
    }
    for attempt in 0..2 {
        let pw = if attempt == 0 {
            default_zai_password(None)
        } else {
            random_strong_password()
        };
        let r = finish_signup_with_token(&parsed.token, &v_email, &v_username, &pw).await;
        let (sess, me_direct) = extract_auth_token_and_user(&r);
        if r.status == 200 && !sess.is_empty() {
            let me = match me_direct {
                Some(u) => Some(u),
                None => chat_zai_whoami(&sess).await,
            };
            let Some((me, me_email)) = session_is_valid(&me) else {
                return Err(String::from("sesi tidak valid setelah finalisasi"));
            };
            outln(&format!("  [OK] Akun {} aktif — seluruh proses via request, tanpa browser.", me_email));
            let meta = finish_token_login(Some(&sess), Some(&me), name_arg, auto_switch, "email-auto", None).await;
            let Some(meta) = meta else {
                return Err(String::from(
                    "akun z.ai jadi tetapi flow OAuth/simpan gagal — pulihkan: zr login <email> --token (token sesi sudah terekam)",
                ));
            };
            if let Some(n) = meta.get("name").and_then(|x| x.as_str()) {
                store::save_chat_session_token(n, &sess);
                if let Some(ref ck) = r.set_cookie {
                    store::save_chat_session_cookie(n, ck);
                }
            }
            return Ok((meta, pw));
        }
        let msg = api_msg(&r);
        if attempt == 0 && msg.to_lowercase().contains("password") {
            outln("  [i] Server menolak password = email — memakai password acak kuat ...");
            continue;
        }
        return Err(format!("finalisasi gagal: {}", msg));
    }
    Err(String::from("finalisasi gagal"))
}
