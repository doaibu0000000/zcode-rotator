// custom_mail/imap.rs — Native Async Rust IMAPS Client (TLS 993), MIME parser & shared polling hub
use super::otp::InboxMessage;
use super::{load_config, CustomMailConfig};
use crate::flows;
use crate::logging;
use base64::Engine as _;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const MAX_IMAP_LITERAL: usize = 10 * 1024 * 1024;
const IMAP_IO_TIMEOUT_SECS: u64 = 12;
const IMAP_MIN_POLL_INTERVAL_MS: i64 = 2_500;

fn build_imap_tls_config() -> Arc<rustls::ClientConfig> {
    static TLS_CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    TLS_CFG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            let native = rustls_native_certs::load_native_certs();
            for cert in &native.certs {
                let _ = roots.add(cert.clone());
            }
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(cfg)
        })
        .clone()
}

fn imap_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        if ch != '\r' && ch != '\n' {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

/// Gmail menampilkan App Password dengan spasi (4x4 huruf: `abcd efgh ijkl mnop`).
/// Otomatis rapikan spasi khusus untuk host Gmail bila formatnya persis 16 huruf ASCII.
fn normalize_imap_password(host: &str, pw: &str) -> String {
    let trimmed = pw.trim();
    let low_host = host.trim().to_lowercase();
    if low_host.contains("gmail.com") || low_host.contains("googlemail.com") {
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.len() == 16 && compact.bytes().all(|b| b.is_ascii_alphabetic()) {
            return compact;
        }
    }
    trimmed.to_string()
}

struct ImapResp {
    ok: bool,
    status_line: String,
    lines: Vec<String>,
    literals: Vec<Vec<u8>>,
}

struct ImapClient {
    reader: BufReader<tokio_rustls::client::TlsStream<TcpStream>>,
    tag_seq: u32,
}

fn parse_literal_len(line_trimmed: &str) -> Option<usize> {
    if !line_trimmed.ends_with('}') {
        return None;
    }
    let open = line_trimmed.rfind('{')?;
    let inside = &line_trimmed[open + 1..line_trimmed.len() - 1];
    let digits = inside.strip_suffix('+').unwrap_or(inside);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

impl ImapClient {
    async fn connect(host: &str, port: u16) -> Result<Self, String> {
        let host_clean = host.trim().to_string();
        if host_clean.is_empty() {
            return Err(String::from("IMAP host kosong."));
        }
        let tcp = tokio::time::timeout(
            Duration::from_secs(IMAP_IO_TIMEOUT_SECS),
            TcpStream::connect((host_clean.as_str(), port)),
        )
        .await
        .map_err(|_| format!("Timeout menghubungi {}:{}", host_clean, port))?
        .map_err(|e| format!("Gagal konek ke {}:{} ({})", host_clean, port, e))?;

        let server_name = rustls_pki_types::ServerName::try_from(host_clean.clone())
            .map_err(|_| format!("Nama host TLS tidak valid: {}", host_clean))?;
        let connector = TlsConnector::from(build_imap_tls_config());
        let tls = tokio::time::timeout(
            Duration::from_secs(IMAP_IO_TIMEOUT_SECS),
            connector.connect(server_name, tcp),
        )
        .await
        .map_err(|_| format!("Timeout handshake TLS ke {}:{}", host_clean, port))?
        .map_err(|e| format!("Handshake TLS gagal ke {}:{} ({})", host_clean, port, e))?;

        let mut client = Self {
            reader: BufReader::new(tls),
            tag_seq: 0,
        };
        let mut greeting = String::new();
        tokio::time::timeout(
            Duration::from_secs(IMAP_IO_TIMEOUT_SECS),
            client.reader.read_line(&mut greeting),
        )
        .await
        .map_err(|_| String::from("Timeout menunggu greeting server IMAP."))?
        .map_err(|e| format!("Gagal membaca greeting IMAP: {}", e))?;
        if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
            return Err(format!(
                "Greeting IMAP tidak dikenali: {}",
                greeting.trim().chars().take(120).collect::<String>()
            ));
        }
        Ok(client)
    }

    async fn cmd(&mut self, command: &str) -> Result<ImapResp, String> {
        self.tag_seq += 1;
        let tag = format!("A{:04}", self.tag_seq);
        let wire = format!("{} {}\r\n", tag, command);
        tokio::time::timeout(
            Duration::from_secs(IMAP_IO_TIMEOUT_SECS),
            self.reader.get_mut().write_all(wire.as_bytes()),
        )
        .await
        .map_err(|_| String::from("Timeout mengirim perintah IMAP."))?
        .map_err(|e| format!("Gagal menulis perintah IMAP: {}", e))?;
        let _ = self.reader.get_mut().flush().await;

        let mut lines = Vec::new();
        let mut literals = Vec::new();
        let tag_prefix = format!("{} ", tag);

        loop {
            let mut raw_line = Vec::new();
            let n = tokio::time::timeout(
                Duration::from_secs(IMAP_IO_TIMEOUT_SECS),
                self.reader.read_until(b'\n', &mut raw_line),
            )
            .await
            .map_err(|_| String::from("Timeout membaca respons IMAP."))?
            .map_err(|e| format!("Koneksi IMAP terputus: {}", e))?;
            if n == 0 {
                return Err(String::from("Server IMAP menutup koneksi sebelum selesai."));
            }
            let line_str = String::from_utf8_lossy(&raw_line).into_owned();
            let trimmed = line_str.trim_end_matches(['\r', '\n']);

            if trimmed.starts_with(&tag_prefix) {
                let rest = trimmed[tag_prefix.len()..].trim();
                let ok = rest.len() >= 2 && rest[..2].eq_ignore_ascii_case("OK");
                return Ok(ImapResp {
                    ok,
                    status_line: rest.to_string(),
                    lines,
                    literals,
                });
            }

            if let Some(lit_len) = parse_literal_len(trimmed) {
                if lit_len > MAX_IMAP_LITERAL {
                    return Err(format!("Email IMAP terlalu besar ({} byte).", lit_len));
                }
                let mut buf = vec![0u8; lit_len];
                tokio::time::timeout(
                    Duration::from_secs(IMAP_IO_TIMEOUT_SECS),
                    self.reader.read_exact(&mut buf),
                )
                .await
                .map_err(|_| String::from("Timeout membaca isi email IMAP."))?
                .map_err(|e| format!("Gagal membaca isi email IMAP: {}", e))?;
                literals.push(buf);
            }
            lines.push(trimmed.to_string());
        }
    }

    async fn login(&mut self, host: &str, user: &str, password: &str) -> Result<(), String> {
        let pw = normalize_imap_password(host, password);
        let r = self
            .cmd(&format!("LOGIN {} {}", imap_quote(user.trim()), imap_quote(&pw)))
            .await?;
        if r.ok {
            Ok(())
        } else {
            let low = r.status_line.to_lowercase();
            if low.contains("application-specific")
                || low.contains("app password")
                || low.contains("web login required")
                || ((host.to_lowercase().contains("gmail.com"))
                    && low.contains("invalid credentials"))
            {
                Err(format!(
                    "Login Gmail ditolak ({}) — wajib pakai App Password 16 huruf (aktifkan 2FA di akun Google → App Passwords), bukan password Gmail biasa.",
                    r.status_line
                ))
            } else {
                Err(format!("Login IMAP ditolak: {}", r.status_line))
            }
        }
    }

    async fn examine(&mut self, mailbox: &str) -> Result<u32, String> {
        let r = self.cmd(&format!("EXAMINE {}", imap_quote(mailbox))).await?;
        if !r.ok {
            return Err(format!("Gagal membuka folder {}: {}", mailbox, r.status_line));
        }
        let mut exists = 0u32;
        for line in &r.lines {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 && parts[0] == "*" && parts[2].eq_ignore_ascii_case("EXISTS") {
                if let Ok(n) = parts[1].parse::<u32>() {
                    exists = n;
                }
            }
        }
        Ok(exists)
    }

    async fn logout(mut self) {
        let _ = self.cmd("LOGOUT").await;
    }
}

/// Uji koneksi + login IMAP untuk tombol "Tes IMAP" di UI & CLI.
pub async fn test_imap_connection(cfg: &CustomMailConfig) -> Result<String, String> {
    if cfg.imap_host.trim().is_empty() {
        return Err(String::from("IMAP Host belum diisi."));
    }
    if cfg.imap_user.trim().is_empty() || cfg.imap_password.trim().is_empty() {
        return Err(String::from("Email inbox dan App Password IMAP harus diisi."));
    }
    let mut cli = ImapClient::connect(&cfg.imap_host, cfg.imap_port).await?;
    cli.login(&cfg.imap_host, &cfg.imap_user, &cfg.imap_password)
        .await?;
    let exists = cli.examine("INBOX").await?;
    cli.logout().await;
    Ok(format!(
        "Terhubung ke {}:{} ({} pesan di INBOX)",
        cfg.imap_host.trim(),
        cfg.imap_port,
        exists
    ))
}

// ===========================================================================
// MIME & RFC822 Parsing (Plain, HTML, Quoted-Printable, Base64, Multipart)
// ===========================================================================

pub fn decode_quoted_printable(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < bytes.len() {
                if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h1 << 4) | h2);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn split_headers_body(raw: &str) -> (&str, &str) {
    if let Some(pos) = raw.find("\r\n\r\n") {
        (&raw[..pos], &raw[pos + 4..])
    } else if let Some(pos) = raw.find("\n\n") {
        (&raw[..pos], &raw[pos + 2..])
    } else {
        (raw, "")
    }
}

pub(super) fn unfold_headers(header_block: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in header_block.lines() {
        let line = line.trim_end_matches('\r');
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_lowercase(), v.trim().to_string()));
        }
    }
    out
}

fn extract_boundary(content_type: &str) -> Option<String> {
    static RE_B: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE_B.get_or_init(|| {
        regex::Regex::new(r#"(?i)boundary\s*=\s*(?:"([^"]+)"|([^\s;]+))"#).unwrap()
    });
    let caps = re.captures(content_type)?;
    caps.get(1)
        .or_else(|| caps.get(2))
        .map(|m| m.as_str().trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(super) fn decode_mime_part_recursive(raw: &str, depth: u8, out: &mut Vec<String>) {
    if depth > 5 {
        return;
    }
    let (hdr_raw, body) = split_headers_body(raw);
    let hdrs = unfold_headers(hdr_raw);
    let ct = hdrs
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let cte = hdrs
        .iter()
        .find(|(k, _)| k == "content-transfer-encoding")
        .map(|(_, v)| v.to_lowercase())
        .unwrap_or_default();

    if ct.to_lowercase().contains("multipart/") {
        if let Some(boundary) = extract_boundary(ct) {
            let delim = format!("--{}", boundary);
            for part in body.split(&delim).skip(1) {
                if part.starts_with("--") {
                    break;
                }
                let trimmed = part.trim_start_matches(['\r', '\n']);
                if !trimmed.is_empty() {
                    decode_mime_part_recursive(trimmed, depth + 1, out);
                }
            }
            return;
        }
    }

    if cte.contains("base64") {
        let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(compact.as_bytes()))
        {
            out.push(String::from_utf8_lossy(&decoded).into_owned());
            return;
        }
    }
    if cte.contains("quoted-printable") {
        out.push(decode_quoted_printable(body));
        return;
    }
    out.push(body.to_string());
}

fn extract_emails_from_text(s: &str) -> Vec<String> {
    static RE_EMAIL: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE_EMAIL.get_or_init(|| {
        regex::Regex::new(r"(?i)[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}").unwrap()
    });
    let mut out = Vec::new();
    for m in re.find_iter(s) {
        let e = m.as_str().to_lowercase();
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

#[derive(Clone, Debug)]
struct CachedVerifyEntry {
    link: String,
    subject: String,
    token: String,
    targets: Vec<String>,
}

/// Ekstrak semua link verifikasi `chat.z.ai/auth/verify?...` + target email penerima dari
/// satu pesan RFC822 mentah (sudah menangani multipart, Quoted-Printable, Base64, &amp;).
fn parse_rfc822_verify_entries(raw: &str) -> Vec<CachedVerifyEntry> {
    let (hdr_raw, _) = split_headers_body(raw);
    let hdrs = unfold_headers(hdr_raw);
    let subject = hdrs
        .iter()
        .find(|(k, _)| k == "subject")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();

    let mut header_targets = Vec::new();
    for (k, v) in &hdrs {
        if matches!(
            k.as_str(),
            "to" | "delivered-to" | "x-original-to" | "x-forwarded-to" | "envelope-to" | "resent-to"
        ) {
            for em in extract_emails_from_text(v) {
                if !header_targets.contains(&em) {
                    header_targets.push(em);
                }
            }
        }
    }

    let mut bodies = Vec::new();
    decode_mime_part_recursive(raw, 0, &mut bodies);
    let mut combined = bodies.join("\n");
    combined.push('\n');
    combined.push_str(&decode_quoted_printable(raw));

    static RE_VERIFY: OnceLock<regex::Regex> = OnceLock::new();
    let re_verify = RE_VERIFY.get_or_init(|| {
        regex::Regex::new(r#"(?i)https://chat\.z\.ai/auth/verify[^\s"'<>\\)]+"#).unwrap()
    });

    let mut out = Vec::new();
    let mut seen_toks = HashSet::new();
    for m in re_verify.find_iter(&combined) {
        let cleaned = m
            .as_str()
            .replace("&amp;", "&")
            .trim_end_matches(['.', ',', ';', ']', ')'])
            .to_string();
        let Some(parsed) = flows::parse_verify_link(&cleaned) else {
            continue;
        };
        if parsed.token.is_empty() || !seen_toks.insert(parsed.token.clone()) {
            continue;
        }
        let mut targets = header_targets.clone();
        if !parsed.email.is_empty() {
            let pe = parsed.email.trim().to_lowercase();
            if !targets.contains(&pe) {
                targets.push(pe);
            }
        }
        out.push(CachedVerifyEntry {
            link: cleaned,
            subject: subject.clone(),
            token: parsed.token,
            targets,
        });
    }
    out
}

fn parse_uid_from_fetch_line(line: &str) -> Option<u32> {
    static RE_UID: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE_UID.get_or_init(|| regex::Regex::new(r"(?i)\bUID\s+(\d+)").unwrap());
    re.captures(line)?.get(1)?.as_str().parse::<u32>().ok()
}

/// Parse pasangan `(uid, header_text)` dari satu respons `FETCH start:end (UID BODY.PEEK[HEADER.FIELDS (...)])`.
/// Mendukung urutan Dovecot (`UID` sebelum literal) maupun urutan Gmail (`UID` sesudah literal).
fn parse_header_fetch_items(resp: &ImapResp) -> Vec<(u32, String)> {
    let mut items = Vec::new();
    let mut lit_idx = 0usize;
    for (i, line) in resp.lines.iter().enumerate() {
        if parse_literal_len(line).is_some() {
            let body = resp
                .literals
                .get(lit_idx)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            lit_idx += 1;
            let mut uid = parse_uid_from_fetch_line(line);
            if uid.is_none() {
                if let Some(next_line) = resp.lines.get(i + 1) {
                    if !next_line.starts_with("* ") {
                        uid = parse_uid_from_fetch_line(next_line);
                    }
                }
            }
            if let Some(u) = uid {
                items.push((u, body));
            }
        }
    }
    items
}

struct ImapHubState {
    cache_key: String,
    last_poll_ms: i64,
    poll_count: u64,
    seen_uids: HashMap<String, Vec<CachedVerifyEntry>>,
    last_error_log_ms: i64,
}

impl ImapHubState {
    fn new() -> Self {
        Self {
            cache_key: String::new(),
            last_poll_ms: 0,
            poll_count: 0,
            seen_uids: HashMap::new(),
            last_error_log_ms: 0,
        }
    }

    fn matches_for(&self, recipient: &str) -> Vec<(String, String)> {
        let want = recipient.trim().to_lowercase();
        let mut by_uid: Vec<(u32, &CachedVerifyEntry)> = Vec::new();
        for (k, entries) in &self.seen_uids {
            let uid_num = k
                .rsplit(':')
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            for e in entries {
                if e.targets.iter().any(|t| t == &want) {
                    by_uid.push((uid_num, e));
                }
            }
        }
        by_uid.sort_by(|a, b| b.0.cmp(&a.0));
        let mut seen_tok = HashSet::new();
        let mut out = Vec::new();
        for (_, e) in by_uid {
            if seen_tok.insert(e.token.clone()) {
                out.push((e.link.clone(), e.subject.clone()));
            }
        }
        out
    }
}

fn imap_hub() -> &'static tokio::sync::Mutex<ImapHubState> {
    static HUB: OnceLock<tokio::sync::Mutex<ImapHubState>> = OnceLock::new();
    HUB.get_or_init(|| tokio::sync::Mutex::new(ImapHubState::new()))
}

async fn poll_imap_folder(
    cli: &mut ImapClient,
    folder: &str,
    max_recent: u32,
    custom_domains: &[String],
    seen: &mut HashMap<String, Vec<CachedVerifyEntry>>,
) {
    let Ok(exists) = cli.examine(folder).await else {
        return;
    };
    if exists == 0 {
        return;
    }
    let start = exists.saturating_sub(max_recent.saturating_sub(1)).max(1);
    let fetch_cmd = format!(
        "FETCH {}:{} (UID BODY.PEEK[HEADER.FIELDS (FROM TO DELIVERED-TO X-ORIGINAL-TO X-FORWARDED-TO SUBJECT)])",
        start, exists
    );
    let Ok(hdr_resp) = cli.cmd(&fetch_cmd).await else {
        return;
    };
    if !hdr_resp.ok {
        return;
    }
    let hdr_items = parse_header_fetch_items(&hdr_resp);
    for (uid, hdr_text) in hdr_items.into_iter().rev() {
        let key = format!("{}:{}", folder, uid);
        if seen.contains_key(&key) {
            continue;
        }
        let low = hdr_text.to_lowercase();
        let looks_relevant = low.contains("z.ai")
            || low.contains("zcode")
            || low.contains("verify")
            || low.contains("verification")
            || custom_domains.iter().any(|d| low.contains(&format!("@{}", d)));
        if !looks_relevant {
            seen.insert(key, Vec::new());
            continue;
        }
        if let Ok(body_resp) = cli.cmd(&format!("UID FETCH {} (BODY.PEEK[])", uid)).await {
            if body_resp.ok {
                if let Some(raw_bytes) = body_resp.literals.first() {
                    let raw = String::from_utf8_lossy(raw_bytes);
                    let entries = parse_rfc822_verify_entries(&raw);
                    seen.insert(key, entries);
                    continue;
                }
            }
        }
        seen.insert(key, Vec::new());
    }
    if seen.len() > 600 {
        seen.retain(|_, v| !v.is_empty());
    }
}

/// Ambil semua link verifikasi `chat.z.ai` yang ditujukan ke `recipient` lewat IMAP catch-all.
/// Aman dipanggil bersamaan oleh hingga 5 slot signup paralel: semua panggilan di-serialize &
/// di-coalesce ke satu koneksi IMAP per 2,5 detik sehingga tidak pernah menabrak batas koneksi Gmail.
pub async fn imap_list_verify_links(recipient: &str) -> Vec<(String, String)> {
    let cfg = load_config();
    if !cfg.imap_ready() {
        return Vec::new();
    }
    let mut hub = imap_hub().lock().await;
    let key_now = format!("{}:{}:{}", cfg.imap_host, cfg.imap_port, cfg.imap_user);
    if hub.cache_key != key_now {
        hub.cache_key = key_now;
        hub.seen_uids.clear();
        hub.last_poll_ms = 0;
        hub.poll_count = 0;
    }

    let now = logging::now_ms();
    let cached = hub.matches_for(recipient);
    if !cached.is_empty() && now - hub.last_poll_ms < IMAP_MIN_POLL_INTERVAL_MS {
        return cached;
    }
    if now - hub.last_poll_ms < IMAP_MIN_POLL_INTERVAL_MS && hub.last_poll_ms > 0 {
        return cached;
    }

    match ImapClient::connect(&cfg.imap_host, cfg.imap_port).await {
        Ok(mut cli) => {
            if let Err(e) = cli
                .login(&cfg.imap_host, &cfg.imap_user, &cfg.imap_password)
                .await
            {
                if now - hub.last_error_log_ms > 20_000 {
                    hub.last_error_log_ms = now;
                    logging::outln(&format!("  [!] IMAP: {}", e));
                }
            } else {
                poll_imap_folder(&mut cli, "INBOX", 25, &cfg.domains, &mut hub.seen_uids).await;
                if hub.poll_count % 3 == 2 {
                    for spam_dir in ["[Gmail]/Spam", "Spam", "Junk"] {
                        if cli.examine(spam_dir).await.is_ok() {
                            poll_imap_folder(
                                &mut cli,
                                spam_dir,
                                10,
                                &cfg.domains,
                                &mut hub.seen_uids,
                            )
                            .await;
                            break;
                        }
                    }
                }
                cli.logout().await;
            }
        }
        Err(e) => {
            if now - hub.last_error_log_ms > 20_000 {
                hub.last_error_log_ms = now;
                logging::outln(&format!("  [!] IMAP: {}", e));
            }
        }
    }
    hub.last_poll_ms = logging::now_ms();
    hub.poll_count = hub.poll_count.wrapping_add(1);
    hub.matches_for(recipient)
}

/// Konversi satu pesan RFC822 mentah ke `InboxMessage` ter-enrichment (OTP & link verifikasi)
/// bila pesan tersebut ditujukan ke `recipient` (atau bila `recipient` kosong).
#[allow(dead_code)]
pub fn parse_rfc822_inbox_message(uid: u32, raw: &str, recipient_filter: &str) -> Option<InboxMessage> {
    let (hdr_raw, _) = split_headers_body(raw);
    let hdrs = unfold_headers(hdr_raw);
    let want = recipient_filter.trim().to_lowercase();

    let mut targets = Vec::new();
    for (k, v) in &hdrs {
        if matches!(
            k.as_str(),
            "to" | "delivered-to" | "x-original-to" | "x-forwarded-to" | "envelope-to" | "resent-to"
        ) {
            for em in extract_emails_from_text(v) {
                if !targets.contains(&em) {
                    targets.push(em);
                }
            }
        }
    }

    let mut bodies = Vec::new();
    decode_mime_part_recursive(raw, 0, &mut bodies);
    let mut text_parts = Vec::new();
    let mut html_parts = Vec::new();
    for b in &bodies {
        let low = b.to_lowercase();
        if low.contains("<html") || low.contains("<body") || low.contains("<div") || low.contains("<a ") {
            html_parts.push(b.clone());
        } else {
            text_parts.push(b.clone());
        }
    }
    let body_text = text_parts.join("\n");
    let body_html = html_parts.join("\n");

    if !want.is_empty() {
        let in_hdr = targets.iter().any(|t| t == &want);
        let in_body = body_text.to_lowercase().contains(&want)
            || body_html.to_lowercase().contains(&want)
            || raw.to_lowercase().contains(&want);
        if !in_hdr && !in_body {
            return None;
        }
    }

    let subject = hdrs
        .iter()
        .find(|(k, _)| k == "subject")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| String::from("(Tanpa Subjek)"));
    let from_raw = hdrs
        .iter()
        .find(|(k, _)| k == "from")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let date_raw = hdrs
        .iter()
        .find(|(k, _)| k == "date")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let sender = extract_emails_from_text(&from_raw)
        .into_iter()
        .next()
        .unwrap_or_else(|| from_raw.clone());

    let mut msg = InboxMessage {
        id: format!("imap-{}", uid),
        recipient: if want.is_empty() {
            targets.first().cloned().unwrap_or_default()
        } else {
            want
        },
        sender,
        sender_name: from_raw,
        subject,
        preview: String::new(),
        body_text,
        body_html,
        received_at: date_raw,
        ..Default::default()
    };
    msg.enrich();
    Some(msg)
}

/// Ambil daftar pesan inbox terbaru (termasuk OTP & link verifikasi umum) untuk satu alamat
/// email domain sendiri melalui IMAP catch-all.
#[allow(dead_code)]
pub async fn imap_list_messages(recipient: &str) -> Result<Vec<InboxMessage>, String> {
    let cfg = load_config();
    if !cfg.imap_ready() {
        return Err(String::from(
            "Inbox IMAP belum diatur. Buka tab Inbox IMAP atau gunakan Server Tmail (Cloudflare).",
        ));
    }
    let rec = recipient.trim().to_lowercase();
    let mut cli = ImapClient::connect(&cfg.imap_host, cfg.imap_port).await?;
    cli.login(&cfg.imap_host, &cfg.imap_user, &cfg.imap_password)
        .await?;
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();

    for folder in ["INBOX", "[Gmail]/Spam", "Spam", "Junk"] {
        let Ok(exists) = cli.examine(folder).await else {
            continue;
        };
        if exists == 0 {
            if folder != "INBOX" {
                break;
            }
            continue;
        }
        let max_recent = if folder == "INBOX" { 25u32 } else { 10u32 };
        let start = exists.saturating_sub(max_recent.saturating_sub(1)).max(1);
        let fetch_cmd = format!(
            "FETCH {}:{} (UID BODY.PEEK[HEADER.FIELDS (FROM TO DELIVERED-TO X-ORIGINAL-TO X-FORWARDED-TO SUBJECT DATE)])",
            start, exists
        );
        let Ok(hdr_resp) = cli.cmd(&fetch_cmd).await else {
            continue;
        };
        if !hdr_resp.ok {
            continue;
        }
        let hdr_items = parse_header_fetch_items(&hdr_resp);
        let dom_part = rec.split('@').nth(1).unwrap_or("");
        for (uid, hdr_text) in hdr_items.into_iter().rev() {
            let low = hdr_text.to_lowercase();
            let may_match = rec.is_empty()
                || low.contains(&rec)
                || (!dom_part.is_empty() && low.contains(&format!("@{}", dom_part)))
                || low.contains("verify")
                || low.contains("otp")
                || low.contains("code")
                || low.contains("z.ai");
            if !may_match {
                continue;
            }
            if let Ok(body_resp) = cli.cmd(&format!("UID FETCH {} (BODY.PEEK[])", uid)).await {
                if body_resp.ok {
                    if let Some(raw_bytes) = body_resp.literals.first() {
                        let raw = String::from_utf8_lossy(raw_bytes);
                        if let Some(msg) = parse_rfc822_inbox_message(uid, &raw, &rec) {
                            let dedup = format!("{}:{}", folder, uid);
                            if seen_ids.insert(dedup) {
                                out.push(msg);
                            }
                        }
                    }
                }
            }
            if out.len() >= 20 {
                break;
            }
        }
        if folder != "INBOX" {
            break;
        }
    }
    cli.logout().await;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_app_password_strips_spaces_only_for_16_letters() {
        assert_eq!(
            normalize_imap_password("imap.gmail.com", "abcd efgh ijkl mnop"),
            "abcdefghijklmnop"
        );
        assert_eq!(
            normalize_imap_password("imap.zoho.com", "abcd efgh ijkl mnop"),
            "abcd efgh ijkl mnop"
        );
        assert_eq!(
            normalize_imap_password("imap.gmail.com", "My Pass 123!"),
            "My Pass 123!"
        );
    }

    #[test]
    fn parse_quoted_printable_and_multipart_zai_verification_email() {
        let raw_qp = concat!(
            "From: Z.ai <noreply@z.ai>\r\n",
            "To: andi.pratama42@alamsari.my.id\r\n",
            "Subject: Verify your email\r\n",
            "Content-Type: multipart/alternative; boundary=\"bnd123\"\r\n",
            "\r\n",
            "--bnd123\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n",
            "\r\n",
            "<a href=3D\"https://chat.z.ai/auth/verify?token=3Dtok_ABC123456=\r\n",
            "789&amp;email=3Dandi.pratama42%40alamsari.my.id&amp;username=3Dandi\">Verify</a>\r\n",
            "--bnd123--\r\n"
        );
        let entries = parse_rfc822_verify_entries(raw_qp);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].token, "tok_ABC123456789");
        assert!(entries[0]
            .targets
            .contains(&"andi.pratama42@alamsari.my.id".to_string()));
        assert!(entries[0].link.contains("token=tok_ABC123456789"));
    }

    #[test]
    fn parse_base64_zai_verification_email() {
        let html = r#"<p>Click https://chat.z.ai/auth/verify?token=b64Tok_99887766&email=siti_rahma12%40lapakumah.com</p>"#;
        let encoded = base64::engine::general_purpose::STANDARD.encode(html.as_bytes());
        let raw = format!(
            "From: noreply@z.ai\r\nDelivered-To: siti_rahma12@lapakumah.com\r\nSubject: Verify\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            encoded
        );
        let entries = parse_rfc822_verify_entries(&raw);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].token, "b64Tok_99887766");
        assert!(entries[0]
            .targets
            .contains(&"siti_rahma12@lapakumah.com".to_string()));
    }

    #[test]
    fn literal_len_parser_handles_standard_and_literal_plus() {
        assert_eq!(
            parse_literal_len("* 12 FETCH (UID 1042 BODY[] {8452}"),
            Some(8452)
        );
        assert_eq!(
            parse_literal_len("* 1 FETCH (UID 5 BODY[HEADER] {120+}"),
            Some(120)
        );
        assert_eq!(parse_literal_len("A001 OK Success"), None);
    }

    #[test]
    fn parse_header_fetch_items_handles_dovecot_and_gmail_uid_order() {
        let resp = ImapResp {
            ok: true,
            status_line: String::from("OK FETCH completed"),
            lines: vec![
                String::from("* 1 FETCH (UID 101 BODY[HEADER.FIELDS (FROM TO)] {25}"),
                String::from(")"),
                String::from("* 2 FETCH (BODY[HEADER.FIELDS (FROM TO)] {28}"),
                String::from(" UID 102)"),
            ],
            literals: vec![
                b"From: a@z.ai\r\nTo: u1@d.com".to_vec(),
                b"From: b@z.ai\r\nTo: u2@d.com\r\n".to_vec(),
            ],
        };
        let parsed = parse_header_fetch_items(&resp);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, 101);
        assert!(parsed[0].1.contains("u1@d.com"));
        assert_eq!(parsed[1].0, 102);
        assert!(parsed[1].1.contains("u2@d.com"));
    }

    #[test]
    fn parse_rfc822_inbox_message_extracts_otp_and_matches_recipient() {
        let raw = concat!(
            "From: App Auth <no-reply@example.com>\r\n",
            "To: agung99@alamsari.my.id\r\n",
            "Subject: Kode Verifikasi OTP\r\n",
            "Date: Sun, 20 Dec 2026 06:00:00 +0000\r\n",
            "\r\n",
            "Kode verifikasi Anda adalah: 849201. Berlaku 5 menit.\r\n"
        );
        let msg = parse_rfc822_inbox_message(77, raw, "agung99@alamsari.my.id").unwrap();
        assert_eq!(msg.id, "imap-77");
        assert_eq!(msg.otp_code, Some("849201".to_string()));
        assert!(parse_rfc822_inbox_message(77, raw, "other@alamsari.my.id").is_none());
    }
}
