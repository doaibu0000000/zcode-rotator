// flows/mod.rs — Modul OAuth CLI, API chat.z.ai & tmailgo.com
mod chat_auth;
mod oauth;
mod tmail;

pub use chat_auth::*;
pub use oauth::*;
pub use tmail::*;
#[cfg(test)]
use tmail::uuid_v4;

use crate::crypt;
use crate::logging::{self, outln};
use crate::net::{self, ApiResp, ReqSpec};
use crate::store::{self, AppError};
use serde_json::{json, Map, Value};
use url::form_urlencoded;

pub const CHAT_ZAI: &str = "https://chat.z.ai";

#[derive(Default, Clone)]
pub struct OauthParams {
    pub client_id: String,
    pub redirect_uri: String,
    pub state: String,
}

/// Ambil JWT (diawali eyJ...) dari tempelan bebas: "Bearer x", kutip, spasi, JSON, dsb.
pub fn extract_jwt(input: &str) -> Option<String> {
    let re = regex::Regex::new(r"eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap();
    re.find(input).map(|m| m.as_str().to_string())
}

pub fn extract_code_from_url(u: &str) -> Option<String> {
    url::Url::parse(u)
        .or_else(|_| url::Url::parse(&format!("https://chat.z.ai{}", u)))
        .ok()
        .and_then(|parsed| parsed.query_pairs().find(|(k, _)| k == "code").map(|(_, v)| v.to_string()))
}

/// Ekstrak `(token, user_profile)` dari respons auth `chat.z.ai` — mendukung:
/// 1. Format terbaru `session_mode=token_v2` (HAR chat.z.ai 2026-12-20 entry 20):
///    `{"code":200,"message":"success","data":{"token":"eyJ...","expires_in":3600,"session_mode":"token_v2","session_expires_at":...,"user":{"id":...,"email":...}}}`
/// 2. Format lama `finish_signup`: `{"user":{"token":"eyJ...","id":...,"email":...}}`
/// 3. Format lama `signin`: `{"token":"eyJ...","id":...,"email":...}`
pub fn extract_auth_token_and_user(r: &ApiResp) -> (String, Option<Value>) {
    let tok = r
        .json
        .as_ref()
        .and_then(|j| {
            j.get("data")
                .and_then(|d| {
                    d.get("token")
                        .and_then(|v| v.as_str())
                        .or_else(|| d.get("user").and_then(|u| u.get("token")).and_then(|v| v.as_str()))
                })
                .or_else(|| j.get("token").and_then(|v| v.as_str()))
                .or_else(|| j.get("user").and_then(|u| u.get("token")).and_then(|v| v.as_str()))
        })
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| extract_jwt(&r.text))
        .unwrap_or_default();

    let is_valid_user = |u: &Value| {
        u.get("id").is_some()
            && u.get("email")
                .and_then(|x| x.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false)
    };
    let user = r.json.as_ref().and_then(|j| {
        j.get("data")
            .and_then(|d| d.get("user"))
            .filter(|u| is_valid_user(u))
            .or_else(|| j.get("user").filter(|u| is_valid_user(u)))
            .or_else(|| if is_valid_user(j) { Some(j) } else { None })
            .cloned()
    });
    (tok, user)
}

/// Apakah JWT sesi chat.z.ai memakai protokol `session_mode=token_v2`
/// (`session_version >= 2` atau memiliki klaim `sid` — HAR chat.z.ai 2026-12-20)?
pub fn is_token_v2_jwt(token: &str) -> bool {
    let Some(p) = crypt::jwt_payload(token) else {
        return false;
    };
    p.get("session_version").and_then(|v| v.as_i64()).unwrap_or(0) >= 2
        || p.get("sid").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false)
}

/// Apakah JWT sudah kedaluwarsa atau akan kedaluwarsa dalam `leeway_sec` detik?
/// Return false bila JWT tidak membawa klaim `exp` (format legacy).
pub fn is_jwt_expired_or_near(token: &str, leeway_sec: i64) -> bool {
    let Some(exp) = crypt::jwt_payload(token).and_then(|p| p.get("exp").and_then(|v| v.as_i64())) else {
        return false;
    };
    let now_sec = logging::now_ms() / 1000;
    now_sec + leeway_sec >= exp
}


pub fn api_msg(r: &ApiResp) -> String {
    if r.status == 0 {
        // Status 0 = request gagal di level transport (DNS/TCP/TLS/timeout) —
        // bukan server yang menjawab. r.text berisi pesan error aslinya;
        // "HTTP 0" telanjang tidak bisa didiagnosis siapa pun.
        let t = r.text.trim();
        if !t.is_empty() {
            return t.chars().take(200).collect();
        }
        return String::from("HTTP 0 (koneksi gagal — tidak ada respons)");
    }
    if let Some(j) = &r.json {
        if let Some(d) = j.get("detail") {
            if let Some(s) = d.as_str().filter(|s| !s.trim().is_empty()) {
                return s.to_string();
            }
            if let Some(s) = d
                .get("code")
                .or_else(|| d.get("message"))
                .or_else(|| d.get("msg"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                return s.to_string();
            }
        }
        if let Some(s) = j
            .get("message")
            .or_else(|| j.get("msg"))
            .or_else(|| j.get("error"))
            .or_else(|| j.get("code"))
            .and_then(|v| v.as_str())
        {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
        if let Some(arr) = j.get("detail").and_then(|v| v.as_array()) {
            if let Some(first) = arr.first() {
                if let Some(s) = first.get("msg").and_then(|v| v.as_str()) {
                    return s.to_string();
                }
            }
        }
    }
    format!("HTTP {}", r.status)
}

/// Sesi valid? kembalikan (me, email) bila bukan tamu.
pub fn session_is_valid(me: &Option<Value>) -> Option<(Value, String)> {
    let me = me.as_ref()?;
    let email = me.get("email").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let role = me.get("role").and_then(|v| v.as_str()).unwrap_or("");
    let re_guest = regex::Regex::new(r"(?i)@guest\.com$").unwrap();
    if role == "guest" || re_guest.is_match(&email) {
        return None;
    }
    Some((me.clone(), email))
}

#[cfg(test)]
mod tests {
    use super::tmail_create_mailbox;

    /// Diagnosa jaringan: buat mailbox nyata persis jalur menu [4].
    /// Jalankan: cargo test --release tmail_mailbox -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "butuh jaringan (membuat mailbox nyata di tmail.pk)"]
    async fn tmail_mailbox_nyata_bisa_dibuat() {
        match tmail_create_mailbox("ZrDiag-1234!").await {
            Ok(m) => {
                println!("OK mailbox: {} / {}", m.email, m.password);
            }
            Err(e) => panic!("mailbox GAGAL: {}", e),
        }
    }

    /// Status 0 = transport gagal: pesan error ASLI (tersimpan di text) harus
    /// tampil, bukan "HTTP 0" telanjang yang tidak bisa didiagnosis.
    #[test]
    fn api_msg_status_nol_menampilkan_penyebab_transport() {
        let r = super::ApiResp {
            status: 0,
            json: None,
            text: String::from("request timeout setelah 20000 ms: POST https://chat.z.ai/api/v1/auths/verify_email"),
            set_cookie: None,
        };
        assert_eq!(
            super::api_msg(&r),
            "request timeout setelah 20000 ms: POST https://chat.z.ai/api/v1/auths/verify_email"
        );
        let kosong = super::ApiResp { status: 0, json: None, text: String::new(), set_cookie: None };
        assert!(super::api_msg(&kosong).contains("koneksi gagal"));
        // respons HTTP tetap seperti semula
        let ok = super::ApiResp {
            status: 400,
            json: Some(serde_json::json!({"detail": "invalid verification token"})),
            text: String::new(),
            set_cookie: None,
        };
        assert_eq!(super::api_msg(&ok), "invalid verification token");
        let tanpa_json = super::ApiResp { status: 502, json: None, text: String::new(), set_cookie: None };
        assert_eq!(super::api_msg(&tanpa_json), "HTTP 502");
    }

    #[test]
    fn extract_auth_token_and_user_supports_token_v2_and_legacy() {
        // Bentuk terbaru session_mode=token_v2 (HAR chat.z.ai 2026-12-20 entry 20)
        let v2_jwt = format!(
            "{}.{}.sig2026",
            crate::crypt::b64url(br#"{"alg":"ES256","typ":"JWT"}"#),
            crate::crypt::b64url(
                br#"{"aud":"web","cli":"web","email":"lalfinana@rynro.com","exp":1797733339,"iat":1797729739,"id":"4805897c-0149-488e-910e-17bfd0f9f73d","iss":"user-service","region":"global","session_version":2,"sid":"eb013af27d104ee49999eaae182031be"}"#
            )
        );
        let v2_json = serde_json::json!({
            "code": 200,
            "message": "success",
            "data": {
                "user": {
                    "id": "4805897c-0149-488e-910e-17bfd0f9f73d",
                    "email": "lalfinana@rynro.com",
                    "name": "lalfinana",
                    "role": "user",
                    "idp": "z.ai",
                    "session_mode": "token_v2",
                    "session_expires_at": 1800321739
                },
                "token": v2_jwt,
                "token_type": "Bearer",
                "expires_at": 1797733339,
                "expires_in": 3600,
                "session_mode": "token_v2",
                "session_expires_at": 1800321739
            }
        });
        let r_v2 = super::ApiResp {
            status: 200,
            text: v2_json.to_string(),
            json: Some(v2_json),
            set_cookie: Some(String::from("refresh_token=abc123")),
        };
        let (tok_v2, user_v2) = super::extract_auth_token_and_user(&r_v2);
        assert_eq!(tok_v2, v2_jwt);
        assert!(super::is_token_v2_jwt(&tok_v2));
        assert_eq!(
            user_v2.as_ref().and_then(|u| u.get("email")).and_then(|v| v.as_str()),
            Some("lalfinana@rynro.com")
        );

        // Bentuk lama finish_signup: { "user": { "id": ..., "email": ..., "token": ... } }
        let old_jwt = format!(
            "{}.{}.sigold",
            crate::crypt::b64url(br#"{"alg":"ES256","typ":"JWT"}"#),
            crate::crypt::b64url(br#"{"id":"u-1","email":"old@mevday.com","region":"global","cli":"web"}"#)
        );
        let old_json = serde_json::json!({
            "user": {
                "id": "u-1",
                "email": "old@mevday.com",
                "role": "user",
                "token": old_jwt
            }
        });
        let r_old = super::ApiResp {
            status: 200,
            text: old_json.to_string(),
            json: Some(old_json),
            set_cookie: None,
        };
        let (tok_old, user_old) = super::extract_auth_token_and_user(&r_old);
        assert_eq!(tok_old, old_jwt);
        assert!(!super::is_token_v2_jwt(&tok_old));
        assert!(!super::is_jwt_expired_or_near(&tok_old, 60));
        assert_eq!(
            user_old.as_ref().and_then(|u| u.get("email")).and_then(|v| v.as_str()),
            Some("old@mevday.com")
        );

        // Penggabungan cookie refresh token_v2
        let merged = crate::store::merge_cookie_headers(
            Some("a=1; refresh=old"),
            "refresh=new; acw_tc=xyz",
        );
        assert_eq!(merged, "a=1; refresh=new; acw_tc=xyz");

        // UUID v4 format untuk header x-generation-request-id tmailgo.com
        let id = super::uuid_v4();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");

        // Validasi kekuatan password (cegah PASSWORD_TOO_WEAK)
        assert!(!super::is_strong_password("shota_yamada@googlve.com"));
        assert!(super::is_strong_password("Subang22*Subang22*"));
        assert!(super::is_strong_password(&super::random_strong_password()));
        assert!(super::is_strong_password(&super::default_zai_password(None)));
    }
}
