// custom_mail/cf_api.rs — Auto-Provisioner Cloudflare API v4 (1-klik tanpa buka dash.cloudflare.com)
// Otomatis: verifikasi token -> deteksi Account ID & subdomain *.workers.dev -> buat/pakai TMAIL_KV
// -> upload & deploy worker.js ES Module terbaru -> aktifkan *.workers.dev.
#![allow(dead_code)]

use super::{cf_worker_template, normalize_worker_url, save_cf_settings, update_cf_cache};
use crate::net::{self, Method, ReqSpec};
use serde_json::{json, Value};

pub const CF_API_BASE: &str = "https://api.cloudflare.com/client/v4";
pub const CF_TOKEN_CREATE_URL: &str = "https://dash.cloudflare.com/profile/api-tokens";
pub const DEFAULT_KV_TITLE: &str = "TMAIL_KV";

#[derive(Clone, Debug)]
pub struct CfAccountInfo {
    pub account_id: String,
    pub account_name: String,
    pub workers_subdomain: String,
}

#[derive(Clone, Debug)]
pub struct WorkerDeployResult {
    pub account_id: String,
    pub account_name: String,
    pub worker_name: String,
    pub kv_id: String,
    pub kv_created: bool,
    pub worker_url: String,
}

pub(crate) fn format_cf_error(status: u16, json_opt: Option<&Value>, raw_text: &str) -> String {
    if let Some(j) = json_opt {
        if let Some(errs) = j.get("errors").and_then(|v| v.as_array()) {
            let parts: Vec<String> = errs
                .iter()
                .filter_map(|e| {
                    let msg = e.get("message").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if msg.is_empty() {
                        return None;
                    }
                    let code = e.get("code").and_then(|v| v.as_i64());
                    Some(match code {
                        Some(c) => format!("[{}] {}", c, msg),
                        None => msg.to_string(),
                    })
                })
                .collect();
            if !parts.is_empty() {
                return parts.join("; ");
            }
        }
        if let Some(m) = j.get("message").and_then(|v| v.as_str()) {
            if !m.trim().is_empty() {
                return m.trim().to_string();
            }
        }
    }
    let snippet: String = raw_text.trim().chars().take(160).collect();
    if snippet.is_empty() {
        format!("Cloudflare API HTTP {}", status)
    } else {
        format!("HTTP {} — {}", status, snippet)
    }
}

pub(crate) async fn cf_request(
    token: &str,
    method: Method,
    path: &str,
    body: Option<String>,
    content_type: Option<&str>,
    timeout_ms: u64,
) -> Result<Value, String> {
    let tok = token.trim();
    if tok.is_empty() {
        return Err(String::from("Cloudflare API Token belum diisi."));
    }
    let url = if path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else {
        format!("{}{}", CF_API_BASE, path)
    };
    let mut spec = ReqSpec {
        method,
        url,
        headers: vec![
            (String::from("Authorization"), format!("Bearer {}", tok)),
            (String::from("Accept"), String::from("application/json")),
            (String::from("User-Agent"), String::from("zcode-rotator/4.2")),
        ],
        body: None,
        timeout_ms,
        no_redirect: false,
    };
    if let Some(ct) = content_type {
        spec.headers
            .push((String::from("Content-Type"), ct.to_string()));
    } else if body.is_some() {
        spec.headers.push((
            String::from("Content-Type"),
            String::from("application/json"),
        ));
    }
    spec.body = body;

    let resp = net::smart_fetch_direct_first(spec)
        .await
        .map_err(|e| format!("Gagal menghubungi Cloudflare API: {}", e.msg))?;
    let parsed: Option<Value> = serde_json::from_str(&resp.text).ok();
    let ok_flag = parsed
        .as_ref()
        .and_then(|j| j.get("success"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if (200..300).contains(&resp.status) && ok_flag {
        return Ok(parsed.unwrap_or(Value::Null));
    }
    Err(format_cf_error(resp.status, parsed.as_ref(), &resp.text))
}

pub(crate) fn parse_first_account(v: &Value) -> Option<(String, String)> {
    let arr = v.get("result").and_then(|r| r.as_array())?;
    for it in arr {
        let id = it
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !id.is_empty() {
            let name = it
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("Cloudflare")
                .trim()
                .to_string();
            return Some((id, name));
        }
    }
    None
}

/// Verifikasi Cloudflare API Token & otomatis deteksi Account ID + subdomain `*.workers.dev`.
pub async fn verify_and_get_account(token: &str) -> Result<CfAccountInfo, String> {
    let ver = cf_request(token, Method::GET, "/user/tokens/verify", None, None, 12_000).await?;
    let st = ver
        .get("result")
        .and_then(|r| r.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("");
    if !st.eq_ignore_ascii_case("active") {
        return Err(format!("Cloudflare API Token tidak aktif (status: {}).", st));
    }

    let acc_v = cf_request(token, Method::GET, "/accounts?per_page=20", None, None, 12_000)
        .await
        .map_err(|e| {
            format!(
                "Token aktif, tetapi gagal membaca daftar akun (pastikan izin Account Settings:Read aktif): {}",
                e
            )
        })?;
    let (account_id, account_name) = parse_first_account(&acc_v).ok_or_else(|| {
        String::from("Tidak ada akun Cloudflare ditemukan untuk API Token ini.")
    })?;

    let sub_path = format!("/accounts/{}/workers/subdomain", account_id);
    let workers_subdomain = match cf_request(token, Method::GET, &sub_path, None, None, 10_000).await
    {
        Ok(v) => v
            .get("result")
            .and_then(|r| r.get("subdomain"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase(),
        Err(_) => String::new(),
    };

    Ok(CfAccountInfo {
        account_id,
        account_name,
        workers_subdomain,
    })
}

/// Cari KV namespace bernama `title` (default `TMAIL_KV`); bila belum ada, buat otomatis.
pub async fn ensure_kv_namespace(
    token: &str,
    account_id: &str,
    title: &str,
) -> Result<(String, bool), String> {
    let want = if title.trim().is_empty() {
        DEFAULT_KV_TITLE
    } else {
        title.trim()
    };
    let list_path = format!(
        "/accounts/{}/storage/kv/namespaces?per_page=100",
        account_id
    );
    let listed = cf_request(token, Method::GET, &list_path, None, None, 12_000)
        .await
        .map_err(|e| format!("Gagal membaca KV Namespace (butuh izin Workers KV Storage:Edit): {}", e))?;
    if let Some(arr) = listed.get("result").and_then(|r| r.as_array()) {
        for item in arr {
            let t = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if t.eq_ignore_ascii_case(want) && !id.is_empty() {
                return Ok((id.to_string(), false));
            }
        }
    }

    let create_path = format!("/accounts/{}/storage/kv/namespaces", account_id);
    let created = cf_request(
        token,
        Method::POST,
        &create_path,
        Some(json!({ "title": want }).to_string()),
        None,
        15_000,
    )
    .await
    .map_err(|e| format!("Gagal membuat KV Namespace {}: {}", want, e))?;
    let id = created
        .get("result")
        .and_then(|r| r.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if id.is_empty() {
        return Err(String::from("Cloudflare tidak mengembalikan ID KV Namespace baru."));
    }
    Ok((id, true))
}

/// Bangun payload `multipart/form-data` untuk upload ES Module Worker + binding `TMAIL_KV` & `DOMAINS`.
pub(crate) fn build_worker_multipart_body(
    boundary: &str,
    kv_id: &str,
    domains: &[String],
    worker_api_key: &str,
    worker_js: &str,
) -> String {
    let mut bindings = vec![
        json!({
            "type": "kv_namespace",
            "name": "TMAIL_KV",
            "namespace_id": kv_id,
        }),
        json!({
            "type": "plain_text",
            "name": "DOMAINS",
            "text": domains.join(","),
        }),
    ];
    let key_clean = worker_api_key.trim();
    if !key_clean.is_empty() {
        bindings.push(json!({
            "type": "secret_text",
            "name": "API_KEY",
            "text": key_clean,
        }));
    }
    let metadata = json!({
        "main_module": "worker.js",
        "compatibility_date": "2024-12-01",
        "bindings": bindings,
    })
    .to_string();

    let mut body = String::with_capacity(worker_js.len() + metadata.len() + 512);
    body.push_str(&format!("--{}\r\n", boundary));
    body.push_str("Content-Disposition: form-data; name=\"metadata\"\r\n");
    body.push_str("Content-Type: application/json\r\n\r\n");
    body.push_str(&metadata);
    body.push_str("\r\n");

    body.push_str(&format!("--{}\r\n", boundary));
    body.push_str("Content-Disposition: form-data; name=\"worker.js\"; filename=\"worker.js\"\r\n");
    body.push_str("Content-Type: application/javascript+module\r\n\r\n");
    body.push_str(worker_js);
    body.push_str("\r\n");

    body.push_str(&format!("--{}--\r\n", boundary));
    body
}

/// Upload & deploy `worker.js` tertanam (versi terbaru tanpa delay KV 60 dtk) + aktifkan route `*.workers.dev`.
pub async fn deploy_tmail_worker(
    token: &str,
    account_id: &str,
    worker_name: &str,
    kv_id: &str,
    domains: &[String],
    worker_api_key: &str,
) -> Result<(), String> {
    let boundary = "----ZCodeRotatorWorkerBoundary7f9a3e2c";
    let body = build_worker_multipart_body(
        boundary,
        kv_id,
        domains,
        worker_api_key,
        cf_worker_template::WORKER_JS,
    );
    let ct = format!("multipart/form-data; boundary={}", boundary);
    let script_path = format!("/accounts/{}/workers/scripts/{}", account_id, worker_name);
    cf_request(
        token,
        Method::PUT,
        &script_path,
        Some(body),
        Some(&ct),
        25_000,
    )
    .await
    .map_err(|e| format!("Gagal deploy Worker '{}' (butuh izin Workers Scripts:Edit): {}", worker_name, e))?;

    // Aktifkan URL publik `https://<worker>.<subdomain>.workers.dev`
    let sub_enable_path = format!(
        "/accounts/{}/workers/scripts/{}/subdomain",
        account_id, worker_name
    );
    let _ = cf_request(
        token,
        Method::POST,
        &sub_enable_path,
        Some(json!({ "enabled": true }).to_string()),
        None,
        12_000,
    )
    .await;

    Ok(())
}

/// Alur 1-klik: verifikasi token -> pastikan `TMAIL_KV` ada -> deploy `worker.js` terbaru -> simpan konfigurasi lokal.
pub async fn provision_worker_one_click(
    token: &str,
    worker_name: &str,
    domains: &[String],
    worker_api_key: &str,
) -> Result<WorkerDeployResult, String> {
    let acc = verify_and_get_account(token).await?;
    let wname = if worker_name.trim().is_empty() {
        "zcode-tmail"
    } else {
        worker_name.trim()
    };
    let (kv_id, kv_created) = ensure_kv_namespace(token, &acc.account_id, DEFAULT_KV_TITLE).await?;
    deploy_tmail_worker(
        token,
        &acc.account_id,
        wname,
        &kv_id,
        domains,
        worker_api_key,
    )
    .await?;

    let worker_url = if !acc.workers_subdomain.is_empty() {
        normalize_worker_url(&format!("https://{}.{}.workers.dev", wname, acc.workers_subdomain))
    } else {
        super::load_config().worker_url
    };

    let _ = save_cf_settings(token, Some(&acc.account_id), Some(wname), None);
    let _ = update_cf_cache(
        Some(&acc.account_id),
        if worker_url.is_empty() {
            None
        } else {
            Some(worker_url.as_str())
        },
        None,
    );

    Ok(WorkerDeployResult {
        account_id: acc.account_id,
        account_name: acc.account_name,
        worker_name: wname.to_string(),
        kv_id,
        kv_created,
        worker_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_es_module_multipart_payload() {
        let body = build_worker_multipart_body(
            "BOUND123",
            "kv_id_abc",
            &[String::from("lapakumah.com"), String::from("alamsari.my.id")],
            "secret_99",
            "export default { async fetch() { return new Response('ok'); } };",
        );
        assert!(body.contains("--BOUND123\r\n"));
        assert!(body.contains("name=\"metadata\""));
        assert!(body.contains("\"main_module\":\"worker.js\""));
        assert!(body.contains("\"namespace_id\":\"kv_id_abc\""));
        assert!(body.contains("\"text\":\"lapakumah.com,alamsari.my.id\""));
        assert!(body.contains("\"name\":\"API_KEY\""));
        assert!(body.contains("Content-Type: application/javascript+module"));
        assert!(body.contains("export default"));
        assert!(body.ends_with("--BOUND123--\r\n"));
    }

    #[test]
    fn parses_cf_accounts_and_errors() {
        let acc = json!({
            "success": true,
            "result": [{ "id": "89bdd25a37b4f06ad661d3a2d4c8903e", "name": "Default account" }]
        });
        assert_eq!(
            parse_first_account(&acc),
            Some((
                String::from("89bdd25a37b4f06ad661d3a2d4c8903e"),
                String::from("Default account")
            ))
        );

        let err = json!({
            "success": false,
            "errors": [{ "code": 10000, "message": "Authentication error" }]
        });
        assert_eq!(
            format_cf_error(403, Some(&err), ""),
            "[10000] Authentication error"
        );
    }
}
