// custom_mail/cf_worker_template.rs — Bundel Cloudflare Tmail Worker tertanam di binary zr.exe
// Memungkinkan ekspor 1-klik folder deploy siap pakai (worker.js, wrangler.toml, README.md)
// dengan daftar domain user otomatis terisi.
#![allow(dead_code)]

use crate::cfg;
use std::path::{Path, PathBuf};

pub const WORKER_VERSION: u64 = 3;
pub const WORKER_JS: &str = include_str!("../../cloudflare-tmail-worker/worker.js");
pub const WRANGLER_TOML: &str = include_str!("../../cloudflare-tmail-worker/wrangler.toml");
pub const WORKER_README: &str = include_str!("../../cloudflare-tmail-worker/README.md");

/// Lokasi default ekspor bundel Worker (di sebelah `zr.exe`).
pub fn default_export_dir() -> PathBuf {
    cfg::app_dir().join("cloudflare-tmail-worker")
}

/// Bangun isi `wrangler.toml` dengan `DOMAINS` otomatis diisi domain milik user.
pub fn render_wrangler_toml(domains: &[String]) -> String {
    let dom_val = if domains.is_empty() {
        String::from("alamsari.my.id,lapakumah.com")
    } else {
        domains.join(",")
    };
    WRANGLER_TOML.replace(
        "DOMAINS = \"alamsari.my.id,lapakumah.com\"",
        &format!("DOMAINS = \"{}\"", dom_val),
    )
}

/// Ekspor bundel siap deploy (`worker.js`, `wrangler.toml`, `README.md`) ke `dest_dir`.
pub fn export_worker_bundle(dest_dir: &Path, domains: &[String]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Gagal membuat folder {}: {}", dest_dir.display(), e))?;
    std::fs::write(dest_dir.join("worker.js"), WORKER_JS)
        .map_err(|e| format!("Gagal menulis worker.js: {}", e))?;
    std::fs::write(dest_dir.join("wrangler.toml"), render_wrangler_toml(domains))
        .map_err(|e| format!("Gagal menulis wrangler.toml: {}", e))?;
    std::fs::write(dest_dir.join("README.md"), WORKER_README)
        .map_err(|e| format!("Gagal menulis README.md: {}", e))?;
    Ok(dest_dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_worker_implements_tmailgo_contract() {
        assert!(WORKER_JS.contains("async email(message, env"));
        assert!(WORKER_JS.contains("/api/domains/list"));
        assert!(WORKER_JS.contains("/api/mailbox/generate"));
        assert!(WORKER_JS.contains("/api/auth/signup"));
        assert!(WORKER_JS.contains("/api/emails/list"));
        assert!(WORKER_JS.contains("/api/emails/detail"));
        assert!(WORKER_JS.contains("/api/v1/messages"));
        assert!(WORKER_JS.contains("kv.list("));
        assert!(WORKER_JS.contains("metadata: summary"));
        assert!(WORKER_JS.contains("const WORKER_VERSION = 3;"));
        assert!(WORKER_JS.contains("export class InboxDO"));
        assert!(WORKER_JS.contains("/api/emails/wait"));
        assert!(WORKER_JS.contains("zai_verify_link"));
        assert!(WORKER_JS.contains("fitKvMetadata"));
    }

    #[test]
    fn render_wrangler_injects_user_domains() {
        let toml = render_wrangler_toml(&[
            String::from("toko-ku.id"),
            String::from("mailku.com"),
        ]);
        assert!(toml.contains("DOMAINS = \"toko-ku.id,mailku.com\""));
    }
}
