// custom_mail/mod.rs — Manajemen domain sendiri (multi-domain), konfigurasi penerima email
// (Cloudflare Tmail Worker / IMAP catch-all), pemilihan domain, & generator alamat email.
pub mod cli;
pub mod dns;
pub mod imap;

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

    pub fn label_id(self) -> &'static str {
        match self {
            DomainMode::CustomFirst => "Domain Sendiri Dulu",
            DomainMode::CustomOnly => "Hanya Domain Sendiri",
            DomainMode::Combined => "Gabung Acak",
            DomainMode::TmailOnly => "Hanya tmailgo.com",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CustomMailConfig {
    pub domains: Vec<String>,
    pub mode: DomainMode,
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
            imap_host: String::from("imap.gmail.com"),
            imap_port: 993,
            imap_user: String::new(),
            imap_password: String::new(),
        }
    }
}

impl CustomMailConfig {
    pub fn imap_ready(&self) -> bool {
        !self.imap_host.trim().is_empty()
            && self.imap_port > 0
            && !self.imap_user.trim().is_empty()
            && !self.imap_password.trim().is_empty()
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
    let val = json!({
        "domains": c.domains,
        "mode": c.mode.as_str(),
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

/// Pilih domain sendiri berikutnya secara round-robin dari domain yang TIDAK sedang diblokir.
pub fn pick_next_custom_domain(blocked: &[String]) -> Option<String> {
    static RR: AtomicUsize = AtomicUsize::new(0);
    let cfg = load_config();
    if cfg.domains.is_empty() {
        return None;
    }
    let avail: Vec<String> = cfg
        .domains
        .into_iter()
        .filter(|d| !blocked.iter().any(|b| b.eq_ignore_ascii_case(d)))
        .collect();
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
}
