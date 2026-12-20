// custom_mail/mailboxes.rs — Vault mailbox sementara lokal terenkripsi + pembuat akun & inbox live
// Memberikan pengalaman identik https://tmailgo.com/login?signup=true langsung untuk domain sendiri.
#![allow(dead_code)]

use super::otp::InboxMessage;
use super::{
    decrypt_secret, generate_custom_email, imap, load_config, normalize_domain, normalize_username,
    worker_api, ReceiverBackend,
};
use crate::cfg;
use crate::crypt;
use crate::flows;
use crate::logging;
use crate::store;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const MAX_SAVED_MAILBOXES: usize = 60;

#[derive(Clone, Debug)]
pub struct SavedMailbox {
    pub email: String,
    pub password: String,
    pub token: String,
    /// "worker" | "imap" | "tmailgo"
    pub source: String,
    pub created_at: String,
}

fn vault_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

pub fn vault_path() -> PathBuf {
    cfg::store_dir().join("custom-mailboxes.json")
}

pub fn load_mailboxes() -> Vec<SavedMailbox> {
    let _g = vault_lock().lock().unwrap();
    load_mailboxes_unlocked()
}

fn load_mailboxes_unlocked() -> Vec<SavedMailbox> {
    let Ok(raw) = std::fs::read_to_string(vault_path()) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(arr) = val.get("mailboxes").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for it in arr {
        let email = it
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if email.is_empty() || !email.contains('@') {
            continue;
        }
        let password = it
            .get("passwordEnc")
            .or_else(|| it.get("password"))
            .and_then(|v| v.as_str())
            .map(decrypt_secret)
            .unwrap_or_default();
        let token = it
            .get("tokenEnc")
            .or_else(|| it.get("token"))
            .and_then(|v| v.as_str())
            .map(decrypt_secret)
            .unwrap_or_default();
        let source = it
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("worker")
            .to_string();
        let created_at = it
            .get("createdAt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out.push(SavedMailbox {
            email,
            password,
            token,
            source,
            created_at,
        });
    }
    out
}

fn save_mailboxes_unlocked(list: &[SavedMailbox]) -> Result<(), String> {
    logging::ensure_dirs();
    let arr: Vec<Value> = list
        .iter()
        .take(MAX_SAVED_MAILBOXES)
        .map(|m| {
            let pw_enc = if m.password.trim().is_empty() {
                String::new()
            } else {
                crypt::encrypt_value(m.password.trim())
            };
            let tok_enc = if m.token.trim().is_empty() {
                String::new()
            } else {
                crypt::encrypt_value(m.token.trim())
            };
            json!({
                "email": m.email.trim().to_lowercase(),
                "passwordEnc": pw_enc,
                "tokenEnc": tok_enc,
                "source": m.source,
                "createdAt": m.created_at,
            })
        })
        .collect();
    let raw = serde_json::to_string_pretty(&json!({ "mailboxes": arr }))
        .map_err(|e| e.to_string())?;
    store::atomic_write(&vault_path(), &raw).map_err(|e| e.msg)
}

pub fn upsert_mailbox(mb: SavedMailbox) -> Result<(), String> {
    let _g = vault_lock().lock().unwrap();
    let mut list = load_mailboxes_unlocked();
    list.retain(|x| !x.email.eq_ignore_ascii_case(&mb.email));
    list.insert(0, mb);
    if list.len() > MAX_SAVED_MAILBOXES {
        list.truncate(MAX_SAVED_MAILBOXES);
    }
    save_mailboxes_unlocked(&list)
}

pub fn remove_mailbox(email: &str) -> Result<bool, String> {
    let target = email.trim().to_lowercase();
    let _g = vault_lock().lock().unwrap();
    let mut list = load_mailboxes_unlocked();
    let before = list.len();
    list.retain(|x| !x.email.eq_ignore_ascii_case(&target));
    let removed = list.len() != before;
    if removed {
        save_mailboxes_unlocked(&list)?;
    }
    Ok(removed)
}

pub fn find_mailbox(email: &str) -> Option<SavedMailbox> {
    let target = email.trim().to_lowercase();
    load_mailboxes()
        .into_iter()
        .find(|m| m.email.eq_ignore_ascii_case(&target))
}

/// Buat email sementara dengan username + domain + password pilihan sendiri
/// (identik form `https://tmailgo.com/login?signup=true`) lalu simpan ke vault lokal.
pub async fn create_interactive_mailbox(
    username_raw: &str,
    domain_raw: &str,
    password_raw: &str,
) -> Result<SavedMailbox, String> {
    let cfg = load_config();
    let dom = normalize_domain(domain_raw)
        .or_else(|| cfg.domains.first().cloned())
        .ok_or_else(|| {
            String::from("Pilih atau tambahkan minimal satu domain sendiri terlebih dahulu.")
        })?;

    let local = normalize_username(username_raw);
    let email = if local.is_empty() {
        generate_custom_email(&dom)
    } else {
        format!("{}@{}", local, dom)
    };
    let password = if password_raw.trim().len() >= 8 {
        password_raw.trim().to_string()
    } else {
        flows::random_strong_password()
    };

    let now_iso = chrono::Local::now().format("%d/%m %H:%M").to_string();

    let saved = match cfg.active_backend() {
        Some(ReceiverBackend::WorkerApi) => {
            let mb = worker_api::worker_signup_mailbox(
                &cfg.worker_url,
                &cfg.worker_api_key,
                &email,
                &password,
            )
            .await?;
            SavedMailbox {
                email: mb.email,
                password: mb.password,
                token: mb.token,
                source: String::from("worker"),
                created_at: now_iso,
            }
        }
        Some(ReceiverBackend::Imap) => SavedMailbox {
            email,
            password,
            token: String::new(),
            source: String::from("imap"),
            created_at: now_iso,
        },
        _ => {
            return Err(String::from(
                "Atur dulu Server Tmail (Cloudflare) atau Inbox IMAP agar alamat email bisa menerima OTP otomatis.",
            ));
        }
    };

    let _ = upsert_mailbox(saved.clone());
    Ok(saved)
}

/// Buat 1 alamat email sementara acak 1-klik (seperti tombol "Regenerate Email" di tmailgo.com).
pub async fn generate_quick_mailbox(domain_opt: Option<&str>) -> Result<SavedMailbox, String> {
    let cfg = load_config();
    let blocked = crate::cmds_buat::blocked_mail_domains();
    let dom = domain_opt
        .and_then(normalize_domain)
        .or_else(|| super::pick_next_custom_domain(&blocked))
        .or_else(|| cfg.domains.first().cloned())
        .ok_or_else(|| {
            String::from("Belum ada domain sendiri. Tambahkan domain di tab Domain Sendiri.")
        })?;

    let now_iso = chrono::Local::now().format("%d/%m %H:%M").to_string();
    let default_pw = flows::random_strong_password();

    let saved = match cfg.active_backend() {
        Some(ReceiverBackend::WorkerApi) => {
            let mb = worker_api::worker_generate_mailbox(
                &cfg.worker_url,
                &cfg.worker_api_key,
                &[dom],
                &default_pw,
            )
            .await?;
            SavedMailbox {
                email: mb.email,
                password: mb.password,
                token: mb.token,
                source: String::from("worker"),
                created_at: now_iso,
            }
        }
        Some(ReceiverBackend::Imap) => SavedMailbox {
            email: generate_custom_email(&dom),
            password: default_pw,
            token: String::new(),
            source: String::from("imap"),
            created_at: now_iso,
        },
        _ => {
            return Err(String::from(
                "Atur dulu Server Tmail (Cloudflare) atau Inbox IMAP sebelum membuat email sementara.",
            ));
        }
    };

    let _ = upsert_mailbox(saved.clone());
    Ok(saved)
}

/// Baca seluruh pesan masuk + OTP + link verifikasi untuk satu `SavedMailbox`.
pub async fn fetch_mailbox_inbox(mb: &SavedMailbox) -> Result<Vec<InboxMessage>, String> {
    let cfg = load_config();
    if mb.source == "worker" || (mb.source != "imap" && cfg.worker_ready()) {
        if !cfg.worker_ready() {
            return Err(String::from("URL Server Tmail Worker belum diatur."));
        }
        let mut token = mb.token.clone();
        let res = worker_api::worker_list_messages(
            &cfg.worker_url,
            &cfg.worker_api_key,
            &mb.email,
            &token,
            &mb.password,
            15,
        )
        .await;
        if res.is_ok() {
            return res;
        }
        // Coba login ulang bila token kedaluwarsa dan password tersedia
        if !mb.password.is_empty() {
            if let Ok(fresh) = worker_api::worker_login_mailbox(
                &cfg.worker_url,
                &cfg.worker_api_key,
                &mb.email,
                &mb.password,
            )
            .await
            {
                token = fresh.clone();
                let mut updated = mb.clone();
                updated.token = fresh;
                let _ = upsert_mailbox(updated);
                return worker_api::worker_list_messages(
                    &cfg.worker_url,
                    &cfg.worker_api_key,
                    &mb.email,
                    &token,
                    &mb.password,
                    15,
                )
                .await;
            }
        }
        res
    } else if mb.source == "imap" || cfg.imap_ready() {
        imap::imap_list_messages(&mb.email).await
    } else {
        Err(String::from(
            "Belum ada penerima email aktif (Server Tmail Worker maupun Inbox IMAP).",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_mailbox_struct_preserves_fields() {
        let mb = SavedMailbox {
            email: String::from("user1@alamsari.my.id"),
            password: String::from("Pass*123456"),
            token: String::from("tmw_abc123"),
            source: String::from("worker"),
            created_at: String::from("20/12 13:00"),
        };
        assert_eq!(mb.email, "user1@alamsari.my.id");
        assert_eq!(mb.source, "worker");
    }
}
