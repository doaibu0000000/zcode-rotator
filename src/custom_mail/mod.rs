// custom_mail/mod.rs — Manajemen domain sendiri (multi-domain), konfigurasi penerima email
// (Cloudflare Tmail Worker / IMAP catch-all), pemilihan domain, & generator alamat email.
pub mod cf_api;
pub mod cf_worker_template;
pub mod cli;
pub mod dns;
pub mod imap;
pub mod mailboxes;
pub mod otp;
pub mod worker_api;

pub use cli::cmd_domain;
pub use dns::{cached_mx_result, check_domain_mx};
pub use imap::{imap_list_verify_links, test_imap_connection};

use crate::cfg;
use crate::crypt;
use crate::logging;
use crate::store;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomainMode {
    /// Prioritaskan domain sendiri; pakai tmailgo.com hanya jika semua domain sendiri sedang jeda 1 minggu.
    CustomFirst,
    /// Hanya pakai domain sendiri (nonaktifkan tmailgo.com).
    CustomOnly,
    /// Gabungkan acak domain sendiri dan tmailgo.com yang tidak diblokir.
    Combined,
    /// Hanya pakai tmailgo.com.
    TmailOnly,
}

impl DomainMode {
    pub fn as_str(self) -> &'static str {
        match self {
            DomainMode::CustomFirst => "custom_first",
            DomainMode::CustomOnly => "custom_only",
            DomainMode::Combined => "combined",
            DomainMode::TmailOnly => "tmail_only",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "custom_only" | "custom-only" | "only" => DomainMode::CustomOnly,
            "combined" | "mix" | "all" => DomainMode::Combined,
            "tmail_only" | "tmail-only" | "tmail" => DomainMode::TmailOnly,
            _ => DomainMode::CustomFirst,
        }
    }

    pub fn to_ui_index(self) -> i32 {
        match self {
            DomainMode::CustomFirst => 0,
            DomainMode::CustomOnly => 1,
            DomainMode::Combined => 2,
            DomainMode::TmailOnly => 3,
        }
    }

    pub fn from_ui_index(idx: i32) -> Self {
        match idx {
            1 => DomainMode::CustomOnly,
            2 => DomainMode::Combined,
            3 => DomainMode::TmailOnly,
            _ => DomainMode::CustomFirst,
        }
    }

    #[allow(dead_code)]
    pub fn label_id(self) -> &'static str {
        match self {
            DomainMode::CustomFirst => "Domain Sendiri Dulu",
            DomainMode::CustomOnly => "Hanya Domain Sendiri",
            DomainMode::Combined => "Gabung Acak",
            DomainMode::TmailOnly => "Hanya tmailgo.com",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverBackend {
    /// Pilih otomatis: pakai Server Tmail Worker (Cloudflare) bila sudah diatur, selain itu IMAP.
    Auto,
    /// Pakai Server Tmail Worker (Cloudflare Email Routing — API identik tmailgo.com).
    WorkerApi,
    /// Pakai Inbox IMAP catch-all (TLS 993).
    Imap,
}

impl ReceiverBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            ReceiverBackend::Auto => "auto",
            ReceiverBackend::WorkerApi => "worker_api",
            ReceiverBackend::Imap => "imap",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "worker" | "worker_api" | "worker-api" | "cloudflare" | "api" => {
                ReceiverBackend::WorkerApi
            }
            "imap" | "imaps" => ReceiverBackend::Imap,
            _ => ReceiverBackend::Auto,
        }
    }

    #[allow(dead_code)]
    pub fn label_id(self) -> &'static str {
        match self {
            ReceiverBackend::Auto => "Otomatis (Worker → IMAP)",
            ReceiverBackend::WorkerApi => "Server Tmail (Cloudflare Worker)",
            ReceiverBackend::Imap => "Inbox IMAP (TLS 993)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CustomMailConfig {
    pub domains: Vec<String>,
    pub mode: DomainMode,
    pub receiver_backend: ReceiverBackend,
    pub worker_url: String,
    pub worker_api_key: String,
    pub cf_api_token: String,
    pub cf_account_id: String,
    pub cf_worker_name: String,
    pub cf_nameservers: Vec<String>,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_user: String,
    pub imap_password: String,
}

impl Default for CustomMailConfig {
    fn default() -> Self {
        Self {
            domains: Vec::new(),
            mode: DomainMode::CustomFirst,
            receiver_backend: ReceiverBackend::Auto,
            worker_url: String::new(),
            worker_api_key: String::new(),
            cf_api_token: String::new(),
            cf_account_id: String::new(),
            cf_worker_name: String::from("zcode-tmail"),
            cf_nameservers: Vec::new(),
            imap_host: String::from("imap.gmail.com"),
            imap_port: 993,
            imap_user: String::new(),
            imap_password: String::new(),
        }
    }
}

/// Normalisasi URL endpoint Cloudflare Tmail Worker (pastikan skema https:// & tanpa slash akhir).
pub fn normalize_worker_url(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    let with_scheme = if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else {
        format!("https://{}", t)
    };
    with_scheme.trim_end_matches('/').to_string()
}

/// Sanitasi username lokal email (selaras aturan signup tmailgo.com: lowercase alfanumerik + `.`/`_`/`-`).
pub fn normalize_username(raw: &str) -> String {
    let base = raw.trim().split('@').next().unwrap_or("").to_lowercase();
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        .collect();
    cleaned
        .trim_matches(|c| matches!(c, '.' | '_' | '-'))
        .chars()
        .take(48)
        .collect()
}

impl CustomMailConfig {
    pub fn worker_ready(&self) -> bool {
        let u = normalize_worker_url(&self.worker_url);
        u.starts_with("https://") || u.starts_with("http://")
    }

    #[allow(dead_code)]
    pub fn cf_ready(&self) -> bool {
        !self.cf_api_token.trim().is_empty()
    }

    #[allow(dead_code)]
    pub fn cf_worker_name_or_default(&self) -> String {
        let cleaned: String = self
            .cf_worker_name
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect();
        let trimmed = cleaned.trim_matches('-');
        if trimmed.len() >= 3 {
            trimmed.to_string()
        } else {
            String::from("zcode-tmail")
        }
    }

    pub fn imap_ready(&self) -> bool {
        !self.imap_host.trim().is_empty()
            && self.imap_port > 0
            && !self.imap_user.trim().is_empty()
            && !self.imap_password.trim().is_empty()
    }

    /// Tentukan backend penerima aktif berdasarkan preferensi user & kesiapan konfigurasi.
    pub fn active_backend(&self) -> Option<ReceiverBackend> {
        match self.receiver_backend {
            ReceiverBackend::WorkerApi => {
                if self.worker_ready() {
                    Some(ReceiverBackend::WorkerApi)
                } else {
                    None
                }
            }
            ReceiverBackend::Imap => {
                if self.imap_ready() {
                    Some(ReceiverBackend::Imap)
                } else {
                    None
                }
            }
            ReceiverBackend::Auto => {
                if self.worker_ready() {
                    Some(ReceiverBackend::WorkerApi)
                } else if self.imap_ready() {
                    Some(ReceiverBackend::Imap)
                } else {
                    None
                }
            }
        }
    }

    /// True bila minimal satu backend penerima (Cloudflare Tmail Worker atau IMAP) siap dipakai.
    pub fn custom_ready(&self) -> bool {
        self.active_backend().is_some()
    }
}

pub(super) fn config_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

pub fn config_path() -> PathBuf {
    cfg::store_dir().join("custom-domains.json")
}

/// Normalisasi satu nama domain dari input bebas (boleh berawalan `@`, `https://`, path, spasi).
pub fn normalize_domain(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(after_scheme) = s.split("://").nth(1) {
        s = after_scheme.to_string();
    }
    if let Some(after_at) = s.rsplit('@').next() {
        s = after_at.to_string();
    }
    if let Some(before_slash) = s.split('/').next() {
        s = before_slash.to_string();
    }
    if let Some(before_colon) = s.split(':').next() {
        s = before_colon.to_string();
    }
    let s = s.trim_matches('.').trim().to_string();
    if s.len() < 4 || s.len() > 253 || !s.contains('.') || s.contains("..") {
        return None;
    }
    let labels: Vec<&str> = s.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    let tld = labels.last().copied().unwrap_or("");
    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    Some(s)
}

/// Pecah input multi-domain (dipisah koma, titik koma, spasi, atau baris baru).
pub fn parse_domain_list(raw: &str) -> (Vec<String>, Vec<String>) {
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    let mut seen = HashSet::new();
    for tok in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        match normalize_domain(t) {
            Some(d) => {
                if seen.insert(d.clone()) {
                    valid.push(d);
                }
            }
            None => invalid.push(t.to_string()),
        }
    }
    (valid, invalid)
}

pub(super) fn decrypt_secret(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with("enc:v1:") || t.starts_with("enc:v2:") {
        crypt::decrypt_value(t).unwrap_or_default()
    } else {
        t.to_string()
    }
}

pub fn load_config() -> CustomMailConfig {
    let _g = config_lock().lock().unwrap();
    load_config_unlocked()
}

pub(super) fn load_config_unlocked() -> CustomMailConfig {
    let mut c = CustomMailConfig::default();
    let p = config_path();
    let Ok(text) = std::fs::read_to_string(&p) else {
        return c;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return c;
    };
    if let Some(arr) = v.get("domains").and_then(|x| x.as_array()) {
        let mut seen = HashSet::new();
        for it in arr {
            if let Some(d) = it.as_str().and_then(normalize_domain) {
                if seen.insert(d.clone()) {
                    c.domains.push(d);
                }
            }
        }
    }
    if let Some(m) = v.get("mode").and_then(|x| x.as_str()) {
        c.mode = DomainMode::from_str(m);
    }
    if let Some(rb) = v.get("receiverBackend").and_then(|x| x.as_str()) {
        c.receiver_backend = ReceiverBackend::from_str(rb);
    }
    if let Some(wu) = v.get("workerUrl").and_then(|x| x.as_str()) {
        c.worker_url = normalize_worker_url(wu);
    }
    if let Some(wk) = v.get("workerApiKeyEnc").and_then(|x| x.as_str()) {
        c.worker_api_key = decrypt_secret(wk);
    } else if let Some(wk) = v.get("workerApiKey").and_then(|x| x.as_str()) {
        c.worker_api_key = decrypt_secret(wk);
    }
    if let Some(tok) = v.get("cfApiTokenEnc").and_then(|x| x.as_str()) {
        c.cf_api_token = decrypt_secret(tok);
    } else if let Some(tok) = v.get("cfApiToken").and_then(|x| x.as_str()) {
        c.cf_api_token = decrypt_secret(tok);
    }
    if let Some(aid) = v.get("cfAccountId").and_then(|x| x.as_str()) {
        c.cf_account_id = aid.trim().to_string();
    }
    if let Some(wn) = v.get("cfWorkerName").and_then(|x| x.as_str()) {
        if !wn.trim().is_empty() {
            c.cf_worker_name = wn.trim().to_string();
        }
    }
    if let Some(arr) = v.get("cfNameservers").and_then(|x| x.as_array()) {
        for it in arr {
            if let Some(ns) = it.as_str().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
                if !c.cf_nameservers.contains(&ns) {
                    c.cf_nameservers.push(ns);
                }
            }
        }
    }
    if let Some(h) = v.get("imapHost").and_then(|x| x.as_str()) {
        let h = h.trim();
        if !h.is_empty() {
            c.imap_host = h.to_string();
        }
    }
    if let Some(port) = v.get("imapPort").and_then(|x| x.as_u64()) {
        if (1..=65535).contains(&port) {
            c.imap_port = port as u16;
        }
    }
    if let Some(u) = v.get("imapUser").and_then(|x| x.as_str()) {
        c.imap_user = u.trim().to_string();
    }
    if let Some(pw) = v.get("imapPasswordEnc").and_then(|x| x.as_str()) {
        c.imap_password = decrypt_secret(pw);
    } else if let Some(pw) = v.get("imapPassword").and_then(|x| x.as_str()) {
        c.imap_password = decrypt_secret(pw);
    }
    c
}

pub(super) fn save_config_unlocked(c: &CustomMailConfig) -> Result<(), String> {
    logging::ensure_dirs();
    let pw_enc = if c.imap_password.trim().is_empty() {
        String::new()
    } else {
        crypt::encrypt_value(c.imap_password.trim())
    };
    let wk_enc = if c.worker_api_key.trim().is_empty() {
        String::new()
    } else {
        crypt::encrypt_value(c.worker_api_key.trim())
    };
    let cf_tok_enc = if c.cf_api_token.trim().is_empty() {
        String::new()
    } else {
        crypt::encrypt_value(c.cf_api_token.trim())
    };
    let val = json!({
        "domains": c.domains,
        "mode": c.mode.as_str(),
        "receiverBackend": c.receiver_backend.as_str(),
        "workerUrl": normalize_worker_url(&c.worker_url),
        "workerApiKeyEnc": wk_enc,
        "cfApiTokenEnc": cf_tok_enc,
        "cfAccountId": c.cf_account_id.trim(),
        "cfWorkerName": c.cf_worker_name_or_default(),
        "cfNameservers": c.cf_nameservers,
        "imapHost": c.imap_host.trim(),
        "imapPort": c.imap_port,
        "imapUser": c.imap_user.trim(),
        "imapPasswordEnc": pw_enc,
    });
    let raw = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?;
    store::atomic_write(&config_path(), &raw).map_err(|e| e.msg)
}

/// Tambah satu atau beberapa domain sendiri sekaligus. Return `(ditambahkan, sudah_ada, tidak_valid)`.
pub fn add_domains(raw_input: &str) -> Result<(Vec<String>, Vec<String>, Vec<String>), String> {
    let (valid, invalid) = parse_domain_list(raw_input);
    if valid.is_empty() {
        if !invalid.is_empty() {
            return Err(format!("Format domain tidak valid: {}", invalid.join(", ")));
        }
        return Err(String::from(
            "Masukkan minimal satu nama domain (contoh: alamsari.my.id).",
        ));
    }
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    let mut added = Vec::new();
    let mut existing = Vec::new();
    for d in valid {
        if cfg.domains.iter().any(|x| x.eq_ignore_ascii_case(&d)) {
            existing.push(d);
        } else {
            cfg.domains.push(d.clone());
            added.push(d);
        }
    }
    if !added.is_empty() {
        save_config_unlocked(&cfg)?;
    }
    Ok((added, existing, invalid))
}

pub fn remove_domain(domain: &str) -> Result<bool, String> {
    let target = domain.trim().to_lowercase();
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    let before = cfg.domains.len();
    cfg.domains.retain(|d| !d.eq_ignore_ascii_case(&target));
    let removed = cfg.domains.len() != before;
    if removed {
        save_config_unlocked(&cfg)?;
        dns::remove_cached_mx(&target);
    }
    Ok(removed)
}

pub fn set_mode(mode: DomainMode) -> Result<(), String> {
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    cfg.mode = mode;
    save_config_unlocked(&cfg)
}

pub fn save_imap_settings(host: &str, port: u16, user: &str, password: &str) -> Result<(), String> {
    let host_clean = host.trim().to_string();
    let user_clean = user.trim().to_string();
    let port_clean = if port == 0 { 993 } else { port };
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    cfg.imap_host = if host_clean.is_empty() {
        String::from("imap.gmail.com")
    } else {
        host_clean
    };
    cfg.imap_port = port_clean;
    cfg.imap_user = user_clean;
    cfg.imap_password = password.trim().to_string();
    save_config_unlocked(&cfg)
}

#[allow(dead_code)]
pub fn save_worker_settings(url: &str, api_key: &str) -> Result<(), String> {
    let clean_url = normalize_worker_url(url);
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    cfg.worker_url = clean_url;
    cfg.worker_api_key = api_key.trim().to_string();
    save_config_unlocked(&cfg)
}

#[allow(dead_code)]
pub fn save_cf_settings(
    api_token: &str,
    account_id: Option<&str>,
    worker_name: Option<&str>,
    nameservers: Option<&[String]>,
) -> Result<(), String> {
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    cfg.cf_api_token = api_token.trim().to_string();
    if let Some(aid) = account_id {
        if !aid.trim().is_empty() {
            cfg.cf_account_id = aid.trim().to_string();
        }
    }
    if let Some(wn) = worker_name {
        if !wn.trim().is_empty() {
            cfg.cf_worker_name = wn.trim().to_string();
        }
    }
    if let Some(nss) = nameservers {
        if !nss.is_empty() {
            cfg.cf_nameservers = nss
                .iter()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    save_config_unlocked(&cfg)
}

#[allow(dead_code)]
pub fn update_cf_cache(
    account_id: Option<&str>,
    worker_url: Option<&str>,
    nameservers: Option<&[String]>,
) -> Result<(), String> {
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    if let Some(aid) = account_id.filter(|s| !s.trim().is_empty()) {
        cfg.cf_account_id = aid.trim().to_string();
    }
    if let Some(wu) = worker_url.map(normalize_worker_url).filter(|s| !s.is_empty()) {
        cfg.worker_url = wu;
    }
    if let Some(nss) = nameservers.filter(|n| !n.is_empty()) {
        cfg.cf_nameservers = nss
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
    }
    save_config_unlocked(&cfg)
}

#[allow(dead_code)]
pub fn set_receiver_backend(backend: ReceiverBackend) -> Result<(), String> {
    let _g = config_lock().lock().unwrap();
    let mut cfg = load_config_unlocked();
    cfg.receiver_backend = backend;
    save_config_unlocked(&cfg)
}

pub fn is_custom_domain(domain: &str) -> bool {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return false;
    }
    load_config()
        .domains
        .iter()
        .any(|x| x.eq_ignore_ascii_case(&d))
}

pub(crate) fn select_domain_candidates<F>(
    domains: &[String],
    blocked: &[String],
    is_known_unready: F,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let unblocked: Vec<String> = domains
        .iter()
        .filter(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)))
        .cloned()
        .collect();
    let ready: Vec<String> = unblocked
        .iter()
        .filter(|d| !is_known_unready(d))
        .cloned()
        .collect();
    if !ready.is_empty() {
        ready
    } else {
        unblocked
    }
}

/// Pilih domain sendiri berikutnya secara round-robin dari domain yang TIDAK sedang diblokir,
/// dengan memprioritaskan domain yang siap MX & mendapat Start Plan (otomatis melewati domain
/// yang belum terhubung MX atau terbukti berulang kali tidak diberi Start Plan oleh server ZCode).
pub fn pick_next_custom_domain(blocked: &[String]) -> Option<String> {
    static RR: AtomicUsize = AtomicUsize::new(0);
    let cfg = load_config();
    if cfg.domains.is_empty() {
        return None;
    }
    let avail = select_domain_candidates(&cfg.domains, blocked, |d| {
        cached_mx_result(d).map(|r| !r.ok).unwrap_or(false)
            || crate::cmds_buat::is_domain_known_no_plan(d)
    });
    if avail.is_empty() {
        return None;
    }
    let idx = RR.fetch_add(1, Ordering::Relaxed) % avail.len();
    Some(avail[idx].clone())
}

/// Buat alamat email natural & unik untuk domain sendiri (tidak bentrok akun tersimpan).
pub fn generate_custom_email(domain: &str) -> String {
    use rand::Rng;
    const FIRST: &[&str] = &[
        "adi", "agung", "alif", "amelia", "andi", "anisa", "arif", "ayu", "bagas", "bayu",
        "bima", "budi", "citra", "clara", "dani", "dewi", "dimas", "dina", "eko", "elsa",
        "fajar", "farah", "fikri", "galih", "gita", "hadi", "hana", "hendra", "ilham", "indah",
        "intan", "irfan", "jaya", "kartika", "kevin", "lina", "maya", "nabila", "nadia", "nanda",
        "putra", "putri", "rafi", "rahma", "rendi", "reza", "rina", "rizky", "sari", "siti",
        "tari", "tiara", "wahyu", "wulan", "yoga", "yusuf", "zahra", "zaki",
    ];
    const LAST: &[&str] = &[
        "pratama", "saputra", "wijaya", "kusuma", "santoso", "hidayat", "nugroho", "ramadhan",
        "lestari", "permata", "utama", "maulana", "setiawan", "kurniawan", "wibowo", "firmansyah",
        "rahmawati", "handayani", "anggraini", "purnama", "hakim", "fauzi", "gunawan", "siregar",
        "nasution", "hartono", "sutanto", "prasetyo", "utami", "safitri", "amalia", "kartini",
    ];
    let dom = domain.trim().to_lowercase();
    let mut rng = rand::thread_rng();
    for _ in 0..24 {
        let f = FIRST[rng.gen_range(0..FIRST.len())];
        let l = LAST[rng.gen_range(0..LAST.len())];
        let sep = match rng.gen_range(0..3) {
            0 => ".",
            1 => "_",
            _ => "",
        };
        let num: u16 = rng.gen_range(12..998);
        let email = format!("{}{}{}{}@{}", f, sep, l, num, dom);
        if store::find_saved_by_email(&email).is_none() {
            return email;
        }
    }
    format!(
        "user.{}{}@{}",
        crypt::random_hex(3),
        rng.gen_range(10..99),
        dom
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_parse_multiple_domains() {
        assert_eq!(
            normalize_domain("alamsari.my.id"),
            Some("alamsari.my.id".to_string())
        );
        assert_eq!(
            normalize_domain("  @LapakUmah.COM "),
            Some("lapakumah.com".to_string())
        );
        assert_eq!(
            normalize_domain("https://siphp-peni.com/test"),
            Some("siphp-peni.com".to_string())
        );
        assert_eq!(
            normalize_domain("user@mukundoteknologi.com"),
            Some("mukundoteknologi.com".to_string())
        );
        assert_eq!(normalize_domain("invalid"), None);
        assert_eq!(normalize_domain("bad..domain.com"), None);
        assert_eq!(normalize_domain("-bad.com"), None);

        let (valid, invalid) = parse_domain_list(
            "alamsari.my.id, lapakumah.com\nmukundoteknologi.com; siphp-peni.com, lapakumah.com, tidakvalid",
        );
        assert_eq!(
            valid,
            vec![
                "alamsari.my.id",
                "lapakumah.com",
                "mukundoteknologi.com",
                "siphp-peni.com"
            ]
        );
        assert_eq!(invalid, vec!["tidakvalid"]);
    }

    #[test]
    fn worker_url_and_username_normalization() {
        assert_eq!(
            normalize_worker_url("  tmail-ku.workers.dev/// "),
            "https://tmail-ku.workers.dev"
        );
        assert_eq!(
            normalize_worker_url("http://127.0.0.1:8787/"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(normalize_worker_url("   "), "");

        assert_eq!(normalize_username("  Agung.Setia!@alamsari.my.id "), "agung.setia");
        assert_eq!(normalize_username(".._user-01_.."), "user-01");
    }

    #[test]
    fn active_backend_respects_auto_worker_and_imap_modes() {
        let mut cfg = CustomMailConfig::default();
        assert_eq!(cfg.active_backend(), None);
        assert!(!cfg.custom_ready());

        cfg.imap_user = String::from("catchall@gmail.com");
        cfg.imap_password = String::from("abcdefghijklmnop");
        assert_eq!(cfg.active_backend(), Some(ReceiverBackend::Imap));
        assert!(cfg.custom_ready());

        cfg.worker_url = String::from("https://tmail.workers.dev");
        assert_eq!(cfg.active_backend(), Some(ReceiverBackend::WorkerApi));

        cfg.receiver_backend = ReceiverBackend::Imap;
        assert_eq!(cfg.active_backend(), Some(ReceiverBackend::Imap));

        cfg.receiver_backend = ReceiverBackend::WorkerApi;
        cfg.worker_url.clear();
        assert_eq!(cfg.active_backend(), None);
    }

    #[test]
    fn cf_config_helpers_and_defaults() {
        let mut cfg = CustomMailConfig::default();
        assert!(!cfg.cf_ready());
        assert_eq!(cfg.cf_worker_name_or_default(), "zcode-tmail");

        cfg.cf_api_token = String::from("cf_tok_123456");
        cfg.cf_worker_name = String::from("  My_Mail-Worker!! ");
        assert!(cfg.cf_ready());
        assert_eq!(cfg.cf_worker_name_or_default(), "mymail-worker");

        cfg.cf_worker_name = String::from("--");
        assert_eq!(cfg.cf_worker_name_or_default(), "zcode-tmail");
    }

    #[test]
    fn skips_unconnected_domains_when_ready_domain_exists() {
        let doms = vec![
            String::from("lapakumah.com"),
            String::from("alamsari.my.id"),
        ];
        let picked = select_domain_candidates(&doms, &[], |d| d == "alamsari.my.id");
        assert_eq!(picked, vec![String::from("lapakumah.com")]);

        // Jika semua belum terhubung, tetap kembalikan yang tidak diblokir sebagai fallback
        let fallback = select_domain_candidates(&doms, &[String::from("lapakumah.com")], |_| true);
        assert_eq!(fallback, vec![String::from("alamsari.my.id")]);
    }
}
