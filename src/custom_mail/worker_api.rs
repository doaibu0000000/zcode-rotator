// custom_mail/worker_api.rs — HTTP client identik protokol tmailgo.com untuk Cloudflare Email Worker
// Mendukung Web API (/api/domains/list, 2-fase /api/mailbox/generate, /api/auth/signup,
// /api/auth/login, /api/emails/list, /api/emails/detail) & Developer API v1 (/api/v1/*).
#![allow(dead_code)]

use super::otp::InboxMessage;
use super::{generate_custom_email, load_config, normalize_domain, normalize_worker_url};
use crate::crypt;
use crate::flows;
use crate::net::{self, ApiResp, Method, ReqSpec};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

const WORKER_UA: &str = "ZCodeRotator-TmailClient/4.0";

#[derive(Clone, Debug)]
pub struct WorkerMailbox {
    pub email: String,
    pub password: String,
    pub token: String,
}

fn uuid_v4() -> String {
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

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn detail_cache() -> &'static Mutex<HashMap<String, Value>> {
    static C: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn worker_fetch(
    base_url: &str,
    path: &str,
    body: Option<Value>,
    api_key: &str,
    mailbox_token: &str,
    mailbox_password: &str,
    extra_headers: &[(&str, &str)],
    timeout_ms: u64,
) -> ApiResp {
    let base = normalize_worker_url(base_url);
    if base.is_empty() {
        return ApiResp {
            status: 0,
            json: None,
            text: String::from("URL Server Tmail Worker belum diisi."),
            set_cookie: None,
        };
    }
    let url = format!("{}{}", base, path);
    let mut spec = ReqSpec {
        method: if body.is_some() {
            Method::POST
        } else {
            Method::GET
        },
        url,
        headers: vec![
            (String::from("user-agent"), WORKER_UA.to_string()),
            (String::from("accept"), String::from("application/json")),
            (String::from("origin"), base.clone()),
            (String::from("referer"), format!("{}/", base)),
        ],
        body: None,
        timeout_ms,
        no_redirect: false,
    };
    if let Some(b) = body {
        spec.headers
            .push((String::from("content-type"), String::from("application/json")));
        spec.body = Some(b.to_string());
    }
    let ak = api_key.trim();
    if !ak.is_empty() {
        spec.headers
            .push((String::from("x-api-key"), ak.to_string()));
        spec.headers
            .push((String::from("x-worker-secret"), ak.to_string()));
    }
    let tok = mailbox_token.trim();
    if !tok.is_empty() {
        spec.headers
            .push((String::from("x-mailbox-token"), tok.to_string()));
        spec.headers
            .push((String::from("authorization"), format!("Bearer {}", tok)));
    }
    let pw = mailbox_password.trim();
    if !pw.is_empty() {
        spec.headers
            .push((String::from("x-mailbox-password"), pw.to_string()));
    }
    for (k, v) in extra_headers {
        spec.headers.push(((*k).to_string(), (*v).to_string()));
    }
    match net::smart_fetch_direct_first(spec).await {
        Ok(r) => {
            let set_cookie = r.set_cookie_header();
            ApiResp {
                status: r.status,
                json: serde_json::from_str(&r.text).ok(),
                text: r.text,
                set_cookie,
            }
        }
        Err(e) => ApiResp {
            status: 0,
            json: None,
            text: e.msg,
            set_cookie: None,
        },
    }
}

/// Ekstrak daftar domain terverifikasi dari respons JSON `/api/domains/list`, `/api/v1/domains`,
/// atau `/api/health`.
pub fn parse_domains_response(val: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let arr = val
        .as_array()
        .or_else(|| val.get("domains").and_then(|v| v.as_array()));
    let Some(items) = arr else {
        return out;
    };
    for it in items {
        if let Some(s) = it.as_str() {
            if let Some(d) = normalize_domain(s) {
                if seen.insert(d.clone()) {
                    out.push(d);
                }
            }
            continue;
        }
        let verified = it
            .get("is_verified")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let approved = it
            .get("admin_approval")
            .and_then(|v| v.as_str())
            .map(|s| s.eq_ignore_ascii_case("approved"))
            .unwrap_or(true);
        if !verified || !approved {
            continue;
        }
        let raw_name = it
            .get("domain_name")
            .or_else(|| it.get("domain"))
            .or_else(|| it.get("name"))
            .and_then(|v| v.as_str());
        if let Some(d) = raw_name.and_then(normalize_domain) {
            if seen.insert(d.clone()) {
                out.push(d);
            }
        }
    }
    out
}

/// Uji koneksi ke Cloudflare Tmail Worker & ambil daftar domain aktif dari server.
pub async fn test_and_list_domains(
    worker_url: &str,
    api_key: &str,
) -> Result<(Vec<String>, String), String> {
    let base = normalize_worker_url(worker_url);
    if base.is_empty() {
        return Err(String::from("URL Server Tmail Worker belum diisi."));
    }
    let r = worker_fetch(&base, "/api/domains/list", None, api_key, "", "", &[], 10_000).await;
    if r.status == 401 || r.status == 403 {
        return Err(format!(
            "API Key Server Tmail ditolak ({}). Periksa kembali kunci rahasia Worker Anda.",
            flows::api_msg(&r)
        ));
    }
    if r.status == 200 {
        if let Some(j) = &r.json {
            let doms = parse_domains_response(j);
            let msg = if doms.is_empty() {
                format!("Terhubung ke {} (0 domain terdaftar di Worker — sinkronkan domain Anda).", base)
            } else {
                format!(
                    "Terhubung ke {} ({} domain aktif: {})",
                    base,
                    doms.len(),
                    doms.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
                )
            };
            return Ok((doms, msg));
        }
    }

    let r_v1 = worker_fetch(&base, "/api/v1/domains", None, api_key, "", "", &[], 10_000).await;
    if r_v1.status == 200 {
        if let Some(j) = &r_v1.json {
            let doms = parse_domains_response(j);
            return Ok((
                doms.clone(),
                format!("Terhubung ke {} via API v1 ({} domain aktif)", base, doms.len()),
            ));
        }
    }

    let r_h = worker_fetch(&base, "/api/health", None, api_key, "", "", &[], 8_000).await;
    if r_h.status == 200 {
        let doms = r_h
            .json
            .as_ref()
            .map(parse_domains_response)
            .unwrap_or_default();
        return Ok((
            doms.clone(),
            format!("Server Tmail aktif di {} ({} domain)", base, doms.len()),
        ));
    }

    Err(format!(
        "Gagal terhubung ke {} ({})",
        base,
        flows::api_msg(&r)
    ))
}

/// Sinkronkan daftar domain lokal ke Worker (`POST /api/domains/custom/add`) bila endpoint tersedia.
pub async fn sync_domains_to_worker(
    worker_url: &str,
    api_key: &str,
    domains: &[String],
) -> Result<usize, String> {
    let base = normalize_worker_url(worker_url);
    if base.is_empty() || domains.is_empty() {
        return Ok(0);
    }
    let mut synced = 0usize;
    for d in domains {
        let r = worker_fetch(
            &base,
            "/api/domains/custom/add",
            Some(json!({ "domainName": d.to_lowercase() })),
            api_key,
            "",
            "",
            &[],
            8_000,
        )
        .await;
        if r.status == 200 || r.status == 201 {
            synced += 1;
        }
    }
    Ok(synced)
}

/// Buat mailbox acak melalui protokol 2-fase identik `tmailgo.com` (`/api/mailbox/generate`),
/// dengan fallback ke `/api/v1/mailboxes` dan `/api/auth/signup`.
pub async fn worker_generate_mailbox(
    worker_url: &str,
    api_key: &str,
    allowed_domains: &[String],
    desired_pw: &str,
) -> Result<WorkerMailbox, String> {
    let base = normalize_worker_url(worker_url);
    if base.is_empty() {
        return Err(String::from("URL Server Tmail Worker belum diisi."));
    }
    if allowed_domains.is_empty() {
        return Err(String::from("Daftar domain aktif kosong."));
    }

    // 1) Jalur utama: protokol 2-fase tmailgo.com (`prepare` -> `commit`)
    let req_prep = uuid_v4();
    let prep = worker_fetch(
        &base,
        "/api/mailbox/generate",
        Some(json!({ "phase": "prepare", "domains": allowed_domains })),
        api_key,
        "",
        "",
        &[("x-generation-request-id", &req_prep)],
        10_000,
    )
    .await;
    if prep.status == 200 {
        if let Some(cap) = prep
            .json
            .as_ref()
            .filter(|j| j.get("status").and_then(|v| v.as_str()) == Some("prepared"))
            .and_then(|j| j.get("capability"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let req_commit = uuid_v4();
            let comm = worker_fetch(
                &base,
                "/api/mailbox/generate",
                Some(json!({ "phase": "commit", "capability": cap })),
                api_key,
                "",
                "",
                &[("x-generation-request-id", &req_commit)],
                10_000,
            )
            .await;
            if comm.status == 200 {
                if let Some(mb) = parse_mailbox_response(&comm, desired_pw) {
                    return Ok(mb);
                }
            }
        } else if let Some(mb) = parse_mailbox_response(&prep, desired_pw) {
            return Ok(mb);
        }
    }

    // 2) Fallback: Developer API v1 (`POST /api/v1/mailboxes`)
    let pick_dom = allowed_domains[0].clone();
    let r_v1 = worker_fetch(
        &base,
        "/api/v1/mailboxes",
        Some(json!({ "domain": pick_dom })),
        api_key,
        "",
        "",
        &[],
        10_000,
    )
    .await;
    if r_v1.status == 200 || r_v1.status == 201 {
        if let Some(mb) = parse_mailbox_response(&r_v1, desired_pw) {
            return Ok(mb);
        }
    }

    // 3) Fallback: buat nama lokal natural + `POST /api/auth/signup` (identik halaman signup tmailgo)
    let email = generate_custom_email(&pick_dom);
    let pw = if desired_pw.trim().len() >= 10 {
        desired_pw.trim().to_string()
    } else {
        flows::random_strong_password()
    };
    worker_signup_mailbox(&base, api_key, &email, &pw).await
}

/// Daftarkan alamat email spesifik (`username@domain` + `password`) identik `POST /api/auth/signup`
/// pada `https://tmailgo.com/login?signup=true`.
pub async fn worker_signup_mailbox(
    worker_url: &str,
    api_key: &str,
    email: &str,
    password: &str,
) -> Result<WorkerMailbox, String> {
    let base = normalize_worker_url(worker_url);
    let em = email.trim().to_lowercase();
    let pw = password.trim().to_string();
    if em.is_empty() || !em.contains('@') {
        return Err(String::from("Alamat email tidak valid."));
    }
    if pw.len() < 8 {
        return Err(String::from("Password minimal 8 karakter."));
    }
    let r = worker_fetch(
        &base,
        "/api/auth/signup",
        Some(json!({ "email": em, "password": pw })),
        api_key,
        "",
        "",
        &[],
        10_000,
    )
    .await;
    if r.status == 200 || r.status == 201 {
        if let Some(mb) = parse_mailbox_response(&r, &pw) {
            return Ok(mb);
        }
    }
    Err(format!(
        "Gagal membuat mailbox {} di Server Tmail: {}",
        em,
        flows::api_msg(&r)
    ))
}

/// Login ke mailbox tersimpan via `POST /api/auth/login` (fallback `POST /api/v1/token`).
pub async fn worker_login_mailbox(
    worker_url: &str,
    api_key: &str,
    email: &str,
    password: &str,
) -> Result<String, String> {
    let base = normalize_worker_url(worker_url);
    let em = email.trim().to_lowercase();
    let r = worker_fetch(
        &base,
        "/api/auth/login",
        Some(json!({ "email": em, "password": password })),
        api_key,
        "",
        "",
        &[],
        10_000,
    )
    .await;
    if r.status == 200 {
        if let Some(tok) = r
            .json
            .as_ref()
            .and_then(|j| j.get("token"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Ok(tok.to_string());
        }
    }
    let r_v1 = worker_fetch(
        &base,
        "/api/v1/token",
        Some(json!({ "address": em, "password": password })),
        api_key,
        "",
        "",
        &[],
        10_000,
    )
    .await;
    if r_v1.status == 200 {
        if let Some(tok) = r_v1
            .json
            .as_ref()
            .and_then(|j| j.get("token"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Ok(tok.to_string());
        }
    }
    Err(format!("Login mailbox gagal: {}", flows::api_msg(&r)))
}

pub fn parse_mailbox_response(r: &ApiResp, fallback_pw: &str) -> Option<WorkerMailbox> {
    let j = r.json.as_ref()?;
    let email = j
        .get("email")
        .or_else(|| j.get("address"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let token = j
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let password = j
        .get("password")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_pw.to_string());
    if email.is_empty() || !email.contains('@') || token.is_empty() {
        return None;
    }
    Some(WorkerMailbox {
        email,
        password,
        token,
    })
}

pub fn parse_message_summary(recipient: &str, item: &Value) -> Option<InboxMessage> {
    let id = match item.get("id")? {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if id.is_empty() {
        return None;
    }
    let mut msg = InboxMessage {
        id,
        recipient: recipient.trim().to_lowercase(),
        sender: item
            .get("sender")
            .or_else(|| item.get("from"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        sender_name: item
            .get("sender_name")
            .or_else(|| item.get("from_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        subject: item
            .get("subject")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        preview: item
            .get("preview")
            .or_else(|| item.get("snippet"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        body_text: item
            .get("body_text")
            .or_else(|| item.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        body_html: item
            .get("body_html")
            .or_else(|| item.get("html"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        received_at: item
            .get("received_at")
            .or_else(|| item.get("created_at"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        otp_code: item
            .get("otp_code")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        verify_link: item
            .get("verify_link")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        zai_verify_link: item
            .get("zai_verify_link")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        ..Default::default()
    };
    msg.enrich();
    Some(msg)
}

async fn fetch_message_detail(
    base_url: &str,
    api_key: &str,
    recipient: &str,
    id: &str,
    token: &str,
    password: &str,
    use_v1: bool,
) -> Option<Value> {
    let cache_key = format!("{}|{}|{}", base_url, recipient, id);
    if let Some(v) = detail_cache().lock().unwrap().get(&cache_key).cloned() {
        return Some(v);
    }
    let path = if use_v1 {
        format!(
            "/api/v1/messages/{}?address={}",
            urlencode(id),
            urlencode(recipient)
        )
    } else {
        format!(
            "/api/emails/detail?recipient={}&id={}",
            urlencode(recipient),
            urlencode(id)
        )
    };
    let r = worker_fetch(base_url, &path, None, api_key, token, password, &[], 8_000).await;
    if r.status != 200 {
        return None;
    }
    let detail = r.json.and_then(|j| {
        j.get("email")
            .or_else(|| j.get("message"))
            .cloned()
            .or(Some(j))
    });
    if let Some(ref v) = detail {
        let mut c = detail_cache().lock().unwrap();
        if c.len() > 256 {
            c.clear();
        }
        c.insert(cache_key, v.clone());
    }
    detail
}

/// Ambil seluruh pesan inbox dari Cloudflare Tmail Worker lengkap dengan ekstraksi OTP & link verifikasi.
pub async fn worker_list_messages(
    worker_url: &str,
    api_key: &str,
    recipient: &str,
    token: &str,
    password: &str,
    max_details: usize,
) -> Result<Vec<InboxMessage>, String> {
    let base = normalize_worker_url(worker_url);
    if base.is_empty() {
        return Err(String::from("URL Server Tmail Worker belum diisi."));
    }
    let rec = recipient.trim().to_lowercase();
    let r = worker_fetch(
        &base,
        &format!("/api/emails/list?recipient={}", urlencode(&rec)),
        None,
        api_key,
        token,
        password,
        &[],
        10_000,
    )
    .await;

    let (items, use_v1) = if r.status == 200 {
        let arr = r
            .json
            .as_ref()
            .and_then(|j| {
                j.get("emails")
                    .or_else(|| j.get("messages"))
                    .and_then(|v| v.as_array())
            })
            .cloned()
            .unwrap_or_default();
        (arr, false)
    } else {
        let r_v1 = worker_fetch(
            &base,
            &format!("/api/v1/messages?address={}", urlencode(&rec)),
            None,
            api_key,
            token,
            password,
            &[],
            10_000,
        )
        .await;
        if r_v1.status != 200 {
            return Err(format!("Gagal membaca inbox Worker: {}", flows::api_msg(&r)));
        }
        let arr = r_v1
            .json
            .as_ref()
            .and_then(|j| {
                j.get("messages")
                    .or_else(|| j.get("emails"))
                    .and_then(|v| v.as_array())
            })
            .cloned()
            .unwrap_or_default();
        (arr, true)
    };

    let mut out = Vec::new();
    for (idx, it) in items.iter().enumerate() {
        let Some(mut msg) = parse_message_summary(&rec, it) else {
            continue;
        };
        // Jalur cepat Worker v2: bila zai_verify_link sudah tertanam di KV metadata,
        // LEWATI fetch_message_detail (/api/emails/detail -> kv.get) agar tidak kena
        // propagasi KV eventual consistency 30-60 dtk dan hemat 1 HTTP roundtrip!
        let need_detail = idx < max_details
            && msg.zai_verify_link.is_none()
            && msg.body_text.is_empty()
            && msg.body_html.is_empty();
        if need_detail {
            if let Some(det) =
                fetch_message_detail(&base, api_key, &rec, &msg.id, token, password, use_v1).await
            {
                if let Some(t) = det
                    .get("body_text")
                    .or_else(|| det.get("text"))
                    .and_then(|v| v.as_str())
                {
                    msg.body_text = t.to_string();
                }
                if let Some(h) = det
                    .get("body_html")
                    .or_else(|| det.get("html"))
                    .and_then(|v| v.as_str())
                {
                    msg.body_html = h.to_string();
                }
                msg.otp_code = None;
                msg.verify_link = None;
                msg.verify_label = None;
                msg.zai_verify_link = None;
                msg.enrich();
            }
        }
        out.push(msg);
    }
    Ok(out)
}

/// Ambil semua link verifikasi `chat.z.ai/auth/verify?...` dari Cloudflare Tmail Worker
/// (dedup per token, urut terbaru lebih dulu) — dipakai langsung oleh `flows::list_verify_links`.
pub async fn worker_list_verify_links(recipient: &str, token: &str) -> Vec<(String, String)> {
    let cfg = load_config();
    if !cfg.worker_ready() {
        return Vec::new();
    }
    let Ok(msgs) =
        worker_list_messages(&cfg.worker_url, &cfg.worker_api_key, recipient, token, "", 12).await
    else {
        return Vec::new();
    };
    extract_verify_links_from_messages(msgs)
}

fn extract_verify_links_from_messages(msgs: Vec<InboxMessage>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen_tokens = HashSet::new();
    for m in msgs {
        let Some(link) = m.zai_verify_link else {
            continue;
        };
        let tok = flows::parse_verify_link(&link)
            .map(|p| p.token)
            .unwrap_or_default();
        if tok.is_empty() || !seen_tokens.insert(tok) {
            continue;
        }
        out.push((link, m.subject));
    }
    out
}

/// Long-poll PUSH instan ke Worker v3 Durable Object (`/api/emails/wait?wait=...&want=verify`).
/// Begitu email Z.ai tiba di Cloudflare Email Routing, Durable Object langsung membangunkan
/// koneksi ini dalam <150ms (0ms delay KV & 0ms interval poll!).
/// Bila server masih Worker versi lama (HTTP 404), otomatis jatuh balik ke `worker_list_verify_links`.
pub async fn worker_wait_verify_links(
    recipient: &str,
    token: &str,
    wait_sec: u64,
    exclude_tokens: &[String],
) -> Vec<(String, String)> {
    let cfg = load_config();
    if !cfg.worker_ready() {
        return Vec::new();
    }
    let base = normalize_worker_url(&cfg.worker_url);
    if base.is_empty() {
        return Vec::new();
    }
    let rec = recipient.trim().to_lowercase();
    let wsec = wait_sec.clamp(2, 22);
    let mut path = format!(
        "/api/emails/wait?recipient={}&wait={}&want=verify",
        urlencode(&rec),
        wsec
    );
    if !exclude_tokens.is_empty() {
        let joined = exclude_tokens.join(",");
        path.push_str(&format!("&exclude={}", urlencode(&joined)));
    }
    let r = worker_fetch(
        &base,
        &path,
        None,
        &cfg.worker_api_key,
        token,
        "",
        &[],
        (wsec + 8) * 1000,
    )
    .await;
    if r.status == 404 {
        return worker_list_verify_links(recipient, token).await;
    }
    if r.status != 200 {
        return Vec::new();
    }
    let items = r
        .json
        .as_ref()
        .and_then(|j| {
            j.get("emails")
                .or_else(|| j.get("messages"))
                .and_then(|v| v.as_array())
        })
        .cloned()
        .unwrap_or_default();
    let mut msgs = Vec::new();
    for (idx, it) in items.iter().enumerate() {
        let Some(mut msg) = parse_message_summary(&rec, it) else {
            continue;
        };
        if idx < 6 && msg.zai_verify_link.is_none() && msg.body_text.is_empty() && msg.body_html.is_empty() {
            if let Some(det) =
                fetch_message_detail(&base, &cfg.worker_api_key, &rec, &msg.id, token, "", false).await
            {
                if let Some(t) = det.get("body_text").or_else(|| det.get("text")).and_then(|v| v.as_str()) {
                    msg.body_text = t.to_string();
                }
                if let Some(h) = det.get("body_html").or_else(|| det.get("html")).and_then(|v| v.as_str()) {
                    msg.body_html = h.to_string();
                }
                msg.zai_verify_link = None;
                msg.enrich();
            }
        }
        msgs.push(msg);
    }
    extract_verify_links_from_messages(msgs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tmailgo_and_v1_domain_lists() {
        let web_json = json!([
            { "domain_name": "alamsari.my.id", "is_verified": true, "admin_approval": "approved" },
            { "domain_name": "pending.test", "is_verified": false, "admin_approval": "approved" },
            { "domain_name": "lapakumah.com", "is_verified": true, "admin_approval": "approved" }
        ]);
        assert_eq!(
            parse_domains_response(&web_json),
            vec!["alamsari.my.id", "lapakumah.com"]
        );

        let v1_json = json!({
            "domains": [
                { "id": "1", "domain": "alamsari.my.id" },
                { "id": "2", "domain": "lapakumah.com" }
            ]
        });
        assert_eq!(
            parse_domains_response(&v1_json),
            vec!["alamsari.my.id", "lapakumah.com"]
        );
    }

    #[test]
    fn parses_mailbox_and_enriches_otp_and_zai_link() {
        let resp = ApiResp {
            status: 200,
            json: Some(json!({
                "status": "complete",
                "email": "andi.wijaya42@alamsari.my.id",
                "password": "Strong*Password99",
                "token": "tok_worker_session_123"
            })),
            text: String::new(),
            set_cookie: None,
        };
        let mb = parse_mailbox_response(&resp, "").unwrap();
        assert_eq!(mb.email, "andi.wijaya42@alamsari.my.id");
        assert_eq!(mb.token, "tok_worker_session_123");

        let raw_msg = json!({
            "id": "m-1",
            "sender": "noreply@z.ai",
            "subject": "Verify your Z.ai account — OTP 583921",
            "body_text": "Your verification code is 583921. Link: https://chat.z.ai/auth/verify?token=tok_WORKER123&email=andi.wijaya42%40alamsari.my.id",
            "received_at": "2026-12-20T06:00:00Z"
        });
        let parsed = parse_message_summary(&mb.email, &raw_msg).unwrap();
        assert_eq!(parsed.otp_code, Some("583921".to_string()));
        assert_eq!(
            parsed.zai_verify_link,
            Some("https://chat.z.ai/auth/verify?token=tok_WORKER123&email=andi.wijaya42%40alamsari.my.id".to_string())
        );

        // Metadata-only summary dari Worker v2 (tanpa body_text/body_html) langsung punya link & OTP
        let meta_only = json!({
            "id": "m-2",
            "sender": "noreply@z.ai",
            "subject": "Verify your email",
            "preview": "Click to verify",
            "zai_verify_link": "https://chat.z.ai/auth/verify?token=tok_INSTANT99&email=andi.wijaya42%40alamsari.my.id",
            "otp_code": "654321",
            "received_at": "2026-12-20T06:01:00Z"
        });
        let p2 = parse_message_summary(&mb.email, &meta_only).unwrap();
        assert_eq!(p2.otp_code, Some("654321".to_string()));
        assert_eq!(
            p2.zai_verify_link,
            Some("https://chat.z.ai/auth/verify?token=tok_INSTANT99&email=andi.wijaya42%40alamsari.my.id".to_string())
        );
    }
}
