// flows/chat_auth.rs — API auth chat.z.ai (token_v2, captcha signup/signin, verify & authorize)
use super::*;

/// Pemilik token sesi chat.z.ai (HAR chat.z.ai 2026-12-20 entry 1:
/// GET /api/v1/auths/ dengan header `x-region: overseas`, `Accept`, `Content-Type`).
/// Return objek user atau None.
pub async fn chat_zai_whoami(token: &str) -> Option<Value> {
    let mut spec = ReqSpec::get(format!("{}/api/v1/auths/", CHAT_ZAI))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("x-region", "overseas")
        .timeout(12000);
    if !token.is_empty() {
        spec = spec.header("Authorization", format!("Bearer {}", token));
    }
    let j = match net::smart_fetch_direct_first(spec).await {
        Ok(r) => serde_json::from_str::<Value>(&r.text).ok()?,
        Err(_) => return None,
    };
    if let Some(u) = j.get("data").and_then(|d| d.get("user")).filter(|u| u.get("id").is_some()) {
        return Some(u.clone());
    }
    if let Some(u) = j.get("user").filter(|u| u.get("id").is_some()) {
        return Some(u.clone());
    }
    if j.get("id").is_some() {
        Some(j)
    } else {
        None
    }
}

/// Segarkan access token `session_mode=token_v2` (TTL 1 jam, masa sesi 30 hari)
/// via `POST /api/v1/auths/refresh` memakai cookie refresh + header `x-webui-csrf: 1`
/// dan `x-region: overseas` (sesuai bundle frontend chat.z.ai `prod-fe-1.2.106`).
/// Return `Ok((token_baru, cookie_tergabung_opsional))`.
pub async fn chat_zai_refresh_token(
    current_token: &str,
    cookie: &str,
) -> Result<(String, Option<String>), String> {
    let mut spec = ReqSpec::post(format!("{}/api/v1/auths/refresh", CHAT_ZAI))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Origin", CHAT_ZAI)
        .header("x-region", "overseas")
        .header("x-webui-csrf", "1")
        .timeout(12000)
        .body("{}");
    if !current_token.is_empty() {
        spec = spec.header("Authorization", format!("Bearer {}", current_token));
    }
    if !cookie.trim().is_empty() {
        spec = spec.header("Cookie", cookie.trim());
    }
    let res = net::smart_fetch_direct_first(spec)
        .await
        .map_err(|e| format!("gagal menyegarkan sesi chat.z.ai: {}", e.msg))?;
    let incoming_cookie = res.set_cookie_header();
    let api = ApiResp {
        status: res.status,
        json: serde_json::from_str(&res.text).ok(),
        text: res.text,
        set_cookie: incoming_cookie.clone(),
    };
    if api.status != 200 {
        return Err(format!("refresh sesi ditolak: {}", api_msg(&api)));
    }
    let (tok, _) = extract_auth_token_and_user(&api);
    if tok.is_empty() {
        return Err(String::from("respons /api/v1/auths/refresh tidak berisi token baru"));
    }
    let merged_cookie = incoming_cookie.map(|inc| {
        let base = if cookie.trim().is_empty() { None } else { Some(cookie.trim()) };
        store::merge_cookie_headers(base, &inc)
    });
    Ok((tok, merged_cookie))
}

fn qs(pairs: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().map(|(k, v)| (*k, *v)))
        .finish()
}

/// Minta code otorisasi untuk flow CLI memakai token sesi — tanpa browser.
/// Mengikuti `AuthOauthAuthorizePage` chat.z.ai terbaru (`prod-fe-1.2.106`):
/// kirim `Authorization: Bearer <token>` + `Origin` + `x-region: overseas`
/// TANPA menggandakan `Cookie: token=<token>` (mencegah `AUTH_CREDENTIAL_CONFLICT`
/// pada `session_mode=token_v2`). Fallback `Cookie: token=` hanya dipakai bila
/// token bukan `token_v2` (legacy) dan jalur Bearer-only ditolak.
pub async fn chat_zai_authorize(token: &str, params: &OauthParams) -> Result<String, String> {
    let token_v2 = is_token_v2_jwt(token);
    let approve = |response_type: &'static str, with_legacy_cookie: bool| {
        let token = token.to_string();
        let params = params.clone();
        async move {
            let body = qs(&[
                ("client_id", &params.client_id),
                ("redirect_uri", &params.redirect_uri),
                ("state", &params.state),
                ("response_type", response_type),
                ("action", "approve"),
            ]);
            let mut spec = ReqSpec::post(format!("{}/api/oauth/authorize", CHAT_ZAI))
                .header("Authorization", format!("Bearer {}", token))
                .header("Origin", CHAT_ZAI)
                .header("x-region", "overseas")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body)
                .no_redirect();
            if with_legacy_cookie {
                spec = spec.header("Cookie", format!("token={}", token));
            }
            match net::smart_fetch_direct_first(spec).await {
                Ok(ap) => {
                    let mut locs: Vec<String> = Vec::new();
                    if let Some(l) = ap.header("location") {
                        locs.push(l);
                    }
                    if locs.is_empty() {
                        let j2: Option<Value> = serde_json::from_str(&ap.text).ok();
                        if let Some(j2) = j2 {
                            if let Some(ru) = j2.get("redirect_url").and_then(|v| v.as_str()) {
                                locs.push(ru.to_string());
                            } else if let Some(c) = j2.get("code").and_then(|v| v.as_str()) {
                                return Ok::<String, String>(c.to_string());
                            }
                        }
                    }
                    for loc in &locs {
                        if let Some(code) = extract_code_from_url(loc) {
                            return Ok(code);
                        }
                    }
                    Err(format!("server menolak persetujuan otomatis (HTTP {})", ap.status))
                }
                Err(e) => Err(format!("gagal menghubungi server: {}", e.msg)),
            }
        }
    };
    // Fast-path 1 roundtrip: langsung POST approve response_type=code (akun baru selalu butuh consent)
    if let Ok(code) = approve("code", false).await {
        return Ok(code);
    }
    if !token_v2 {
        if let Ok(code) = approve("code", true).await {
            return Ok(code);
        }
    }
    let q = qs(&[
        ("response_type", "json"),
        ("client_id", &params.client_id),
        ("redirect_uri", &params.redirect_uri),
        ("state", &params.state),
    ]);
    let spec_get = ReqSpec::get(format!("{}/api/oauth/authorize?{}", CHAT_ZAI, q))
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/json")
        .header("x-region", "overseas")
        .timeout(12000);
    let j = match net::smart_fetch_direct_first(spec_get).await {
        Ok(r) => serde_json::from_str::<Value>(&r.text).unwrap_or_else(|_| json!({})),
        Err(_) => json!({}),
    };
    let status = j.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status == "success" {
        if let Some(code) = j.get("code").and_then(|v| v.as_str()) {
            return Ok(code.to_string());
        }
    }
    if status == "consent_required" {
        let first = approve("json", false).await;
        if first.is_ok() || token_v2 {
            return first;
        }
        return approve("json", true).await;
    }
    if status == "login_required" {
        return Err(String::from("token sesi tidak valid / kedaluwarsa — ambil token baru dari chat.z.ai"));
    }
    let dump = serde_json::to_string(&j).unwrap_or_default();
    Err(format!(
        "respons authorize tidak dikenali: {}",
        dump.chars().take(300).collect::<String>()
    ))
}

// ---------------------------------------------------------------------------
// Penukaran token & pembentukan credentials
// ---------------------------------------------------------------------------

/// SIGNIN VIA HTTP MURNI — POST /api/v1/auths/signin tanpa jendela browser.
/// Terbukti dari eksperimen server (2026-10-19): endpoint memvalidasi captcha
/// PERTAMA sebelum kredensial; tanpa captcha_verify_param yang sah selalu
/// dijawab 400 {"detail":"The captcha verification failed."}. Disimpan sebagai
/// helper terverifikasi: bila z.ai kelak melonggarkan captcha, panggilan ini
/// langsung memberi login 100% request. Saat ini tidak dipakai alur manapun.
#[allow(dead_code)]
pub async fn chat_signin_http(email: &str, password: &str) -> Result<String, String> {
    let r = post_chat_zai_resilient(
        "/api/v1/auths/signin?session_mode=token_v2",
        json!({ "email": email, "password": password }).to_string(),
        true,
        5,
    )
    .await;
    if r.status == 200 {
        let (tok, user) = extract_auth_token_and_user(&r);
        let role = user
            .as_ref()
            .and_then(|u| u.get("role"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !tok.is_empty() && role != "guest" {
            return Ok(tok);
        }
        return Err(String::from("respons 200 tanpa token sesi user (role tamu?)"));
    }
    Err(api_msg(&r))
}


// ---------------------------------------------------------------------------
// Jalur email — verifikasi + sesi lewat API email (akun masih PENDING)
// ---------------------------------------------------------------------------

pub struct VerifyLink {
    pub token: String,
    pub email: String,
    pub username: String,
}

/// Ambil {token,email,username} dari link verifikasi yang di-paste (atau token mentah).
pub fn parse_verify_link(input: &str) -> Option<VerifyLink> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let candidate = if s.contains("://") { s.to_string() } else { format!("https://chat.z.ai/auth/verify?{}", s) };
    if let Ok(u) = url::Url::parse(&candidate) {
        let q = |k: &str| u.query_pairs().find(|(kk, _)| kk == k).map(|(_, v)| v.to_string());
        if let Some(token) = q("token") {
            return Some(VerifyLink {
                token,
                email: q("email").unwrap_or_default(),
                username: q("username").unwrap_or_default(),
            });
        }
    }
    static RE_TOK1: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static RE_TOK2: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE_TOK1.get_or_init(|| regex::Regex::new(r"(?i)token[=:]\s*([A-Za-z0-9_\-]{8,})").unwrap());
    if let Some(c) = re.captures(s) {
        return Some(VerifyLink { token: c[1].to_string(), email: String::new(), username: String::new() });
    }
    let re2 = RE_TOK2.get_or_init(|| regex::Regex::new(r"^[A-Za-z0-9_\-]{8,}$").unwrap());
    if re2.is_match(s) {
        return Some(VerifyLink { token: s.to_string(), email: String::new(), username: String::new() });
    }
    None
}

pub fn fallback_proxy_candidates(orig_proxy: &str) -> Vec<String> {
    let pool: Vec<String> = crate::cmds_proxy::load_pool()
        .into_iter()
        .filter(|p| !p.contains("38.154.185.97") && p != orig_proxy)
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut exclude: Vec<String> = if orig_proxy.is_empty() {
        Vec::new()
    } else {
        vec![orig_proxy.to_string()]
    };
    while let Some(next) = crate::cmds_proxy::pick_ready_from(&pool, &exclude) {
        exclude.push(next.clone());
        if !out.contains(&next) {
            out.push(next);
        }
    }
    for p in pool {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    if !orig_proxy.is_empty() {
        out.push(String::new());
    }
    out
}

fn last_waf_bypass_proxy() -> &'static std::sync::Mutex<Option<(i64, String)>> {
    static W: std::sync::OnceLock<std::sync::Mutex<Option<(i64, String)>>> =
        std::sync::OnceLock::new();
    W.get_or_init(|| std::sync::Mutex::new(None))
}

async fn post_chat_zai_resilient(
    path: &str,
    body: String,
    send_csrf: bool,
    max_attempts: usize,
) -> ApiResp {
    let orig_proxy = logging::get_active_proxy();
    let mut routes: Vec<String> = Vec::new();
    if orig_proxy.is_empty() {
        if let Some((at, p)) = last_waf_bypass_proxy().lock().unwrap().clone() {
            if !p.is_empty() && logging::now_ms() - at < 90_000 {
                routes.push(p);
            }
        }
    }
    if !routes.contains(&orig_proxy) {
        routes.push(orig_proxy.clone());
    }
    for cand in fallback_proxy_candidates(&orig_proxy) {
        if routes.len() >= max_attempts.max(2) {
            break;
        }
        if !routes.contains(&cand) {
            routes.push(cand);
        }
    }
    let mut last = ApiResp { status: 0, json: None, text: String::new(), set_cookie: None };
    for (idx, route) in routes.iter().enumerate() {
        let mut spec = ReqSpec::post(format!("{}{}", CHAT_ZAI, path))
            .header("Content-Type", "application/json")
            .header("Origin", CHAT_ZAI)
            .header("x-region", "overseas")
            .timeout(6500)
            .body(body.clone());
        if send_csrf {
            spec = spec.header("x-webui-csrf", "1");
        }
        last = match net::smart_fetch_via(spec, Some(route.as_str())).await {
            Ok(r) => {
                let set_cookie = r.set_cookie_header();
                ApiResp { status: r.status, json: serde_json::from_str(&r.text).ok(), text: r.text, set_cookie }
            }
            Err(e) => ApiResp { status: 0, json: None, text: e.msg, set_cookie: None },
        };
        let reached_origin = last.status == 200
            || (last.status != 0
                && last.status != 405
                && last.status != 403
                && last.status < 500
                && last.json.is_some());
        if reached_origin {
            if orig_proxy.is_empty() {
                if route.is_empty() {
                    *last_waf_bypass_proxy().lock().unwrap() = None;
                } else {
                    *last_waf_bypass_proxy().lock().unwrap() = Some((logging::now_ms(), route.clone()));
                }
            }
            if last.status != 200 {
                logging::log_info_quiet(&format!(
                    "[chat.z.ai{}] HTTP {} body={}",
                    path,
                    last.status,
                    last.text.chars().take(180).collect::<String>()
                ));
            }
            return last;
        }
        let r_name = if route.is_empty() {
            String::from("direct")
        } else {
            net::mask_proxy(route)
        };
        logging::log_info_quiet(&format!(
            "[chat.z.ai{}] edge/WAF/transport HTTP {} pada jalur '{}' — beralih ke kandidat {}/{}",
            path,
            last.status,
            r_name,
            idx + 2,
            routes.len()
        ));
        if route.is_empty() {
            net::reset_network_state();
        }
    }
    last
}

async fn post_chat_zai_json(path: &str, body: Value) -> ApiResp {
    post_chat_zai_resilient(path, body.to_string(), false, 5).await
}

async fn post_chat_zai_json_retry(path: &str, body: Value, attempts: u8) -> ApiResp {
    post_chat_zai_resilient(path, body.to_string(), false, (attempts as usize).max(5)).await
}

pub async fn resend_verification_email(email: &str, name: &str) -> ApiResp {
    post_chat_zai_json(
        "/api/v1/auths/resend_email",
        json!({ "name": name, "email": email, "sso_redirect": "" }),
    )
    .await
}

/// Validasi token verifikasi (langkah 1 halaman /auth/verify_email).
pub async fn verify_signup_email(token: &str, email: &str, username: &str) -> ApiResp {
    post_chat_zai_json_retry(
        "/api/v1/auths/verify_email",
        json!({ "username": username, "email": email, "token": token }),
        5,
    )
    .await
}

/// Selesaikan pendaftaran memakai token email verifikasi (sesuai frontend
/// chat.z.ai terbaru `prod-fe-1.2.106` & HAR 2026-12-20):
/// `POST /api/v1/auths/finish_signup?session_mode=token_v2` dengan header
/// `x-region: overseas` & `x-webui-csrf: 1` (fallback ke legacy bila 404/405).
pub async fn finish_signup_with_token(token: &str, email: &str, username: &str, password: &str) -> ApiResp {
    let body = json!({
        "username": username,
        "email": email,
        "token": token,
        "password": password,
        "profile_image_url": "/user.png",
        "sso_redirect": serde_json::Value::Null
    })
    .to_string();
    let r = post_chat_zai_resilient(
        "/api/v1/auths/finish_signup?session_mode=token_v2",
        body.clone(),
        true,
        5,
    )
    .await;
    if r.status == 404 || r.status == 405 {
        return post_chat_zai_resilient("/api/v1/auths/finish_signup", body, false, 5).await;
    }
    r
}

/// SIGNUP VIA API dengan captcha (HAR chat.z.ai 2026-12-20 entry 14):
/// POST /api/v1/auths/signup membawa captcha_verify_param hasil geseran
/// manusia + header `x-region: overseas` & `Origin: https://chat.z.ai` persis
/// halaman web (tanpa `x-webui-csrf`). Respons sukses: `{"success":true}`;
/// akun menunggu verifikasi email (lanjut verify_email + finish_signup).
pub async fn signup_with_captcha(
    name: &str,
    email: &str,
    password: &str,
    captcha_param: &str,
) -> ApiResp {
    let body = json!({
        "name": name,
        "email": email,
        "password": password,
        "profile_image_url": "/user.png",
        "sso_redirect": serde_json::Value::Null,
        "captcha_verify_param": captcha_param.trim()
    })
    .to_string();
    post_chat_zai_resilient("/api/v1/auths/signup", body, false, 6).await
}

/// SIGNIN VIA API dengan captcha (HAR chat.z.ai 2026-12-20 entry 20):
/// POST /api/v1/auths/signin?session_mode=token_v2 membawa email + password +
/// captcha_verify_param + header `x-region: overseas` & `x-webui-csrf: 1`.
/// Respons sukses (HTTP 200):
/// `{"code":200,"message":"success","data":{"token":"eyJ...","expires_in":3600,"session_mode":"token_v2","session_expires_at":...,"user":{...}}}`.
pub async fn signin_with_captcha(
    email: &str,
    password: &str,
    captcha_param: &str,
) -> ApiResp {
    let body = json!({
        "email": email,
        "password": password,
        "captcha_verify_param": captcha_param.trim()
    })
    .to_string();
    let r = post_chat_zai_resilient(
        "/api/v1/auths/signin?session_mode=token_v2",
        body.clone(),
        true,
        6,
    )
    .await;
    if r.status == 404 || r.status == 405 {
        return post_chat_zai_resilient("/api/v1/auths/signin", body, false, 6).await;
    }
    r
}

