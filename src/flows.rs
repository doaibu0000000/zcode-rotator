// flows.rs — OAuth CLI flow, API chat.z.ai, tmail.pk, dan finishTokenLogin
// (port dari zcode-rotator.js)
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
// Poll flow CLI
// ---------------------------------------------------------------------------

pub enum PollResult {
    Pending,
    Dead(String),
    Data(Value),
}

/// Satu tick poll flow CLI.
pub async fn poll_cli_once(flow_id: &str, tokens: &[String]) -> PollResult {
    let mut res: Option<ApiResp> = None;
    for tok in tokens {
        match net::api_get(
            &format!("https://zcode.z.ai/api/v1/oauth/cli/poll/{}", urlencoding_escape(flow_id)),
            tok,
            12000,
        )
        .await
        {
            r => {
                if r.status == 401 || r.status == 403 {
                    continue; // coba token lain
                }
                res = Some(r);
                break;
            }
        }
    }
    let Some(res) = res else { return PollResult::Pending };
    let Some(j) = res.json else { return PollResult::Pending };
    if j.get("code").and_then(|v| v.as_i64()).unwrap_or(-1) != 0 {
        let msg = j.get("msg").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let re_pending = regex::Regex::new(r"(?i)pending|waiting|awaiting|not yet|belum").unwrap();
        let re_dead = regex::Regex::new(r"(?i)expired|invalid|not found").unwrap();
        if re_pending.is_match(&msg) {
            return PollResult::Pending;
        }
        if re_dead.is_match(&msg) {
            return PollResult::Dead(msg);
        }
        return PollResult::Pending;
    }
    let data = j.get("data").cloned().unwrap_or_else(|| json!({}));
    let st = data
        .get("status")
        .or_else(|| data.get("phase"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let re_pending = regex::Regex::new(r"(?i)pending|awaiting|waiting").unwrap();
    if re_pending.is_match(&st) {
        return PollResult::Pending;
    }
    PollResult::Data(data)
}

fn urlencoding_escape(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Loop poll sampai flow OAuth CLI disetujui server. Return data, atau None bila habis/gagal.
/// `redeliver` = (params, code) untuk PENYERAHAN ULANG code bila flow lama
/// tidak dikomit — dulu penyerahan gagal diam-diam di jaringan flaky dan
/// polling berjalan sampai kedaluwarsa (deretan titik yang sangat lama).
pub async fn wait_for_cli_approval(
    flow_id: &str,
    tokens: &[String],
    interval_ms: u64,
    expires_at: i64,
    redeliver: Option<(&OauthParams, &str)>,
) -> Option<Value> {
    // interval server bisa besar — clamp supaya komit terdeteksi cepat;
    // poll GET murah dan aman di kecepatan ini
    let interval = interval_ms.clamp(150, 700);
    let mut pending_ticks = 0usize;
    let mut flaky_reset_at = 0i64;
    let mut last_redeliver = 0i64;
    let mut said_redeliver = false;
    while logging::now_ms() < expires_at {
        // poll DULU baru jeda: pemanggil selusai bertukar callback — data
        // biasanya sudah siap di server, jangan bayar satu interval penuh
        // (±2 dtk) sebelum cek pertama. Jeda awal dibuat rapat agar ketika
        // server baru komit sesaat setelah callback, tidak tertahan 2 dtk.
        let r = poll_cli_once(flow_id, tokens).await;
        match r {
            PollResult::Dead(dead) => {
                outln(&format!("\n[x] Flow berakhir: {}", dead));
                return None;
            }
            PollResult::Pending => {
                logging::out_raw(".");
                let fast_delays = [25u64, 50, 80, 120, 180];
                let wait_ms = fast_delays
                    .get(pending_ticks)
                    .copied()
                    .map(|d| d.min(interval))
                    .unwrap_or(interval);
                pending_ticks += 1;
                // pending berkepanjangan = jalur ke zcode.z.ai tersendat
                // (blip jaringan / sisa rute IP lama) — reset cache DNS/pin
                // secara berkala supaya percobaan berikutnya lewat jalur segar
                if pending_ticks % 12 == 0 && logging::now_ms() - flaky_reset_at > 15_000 {
                    flaky_reset_at = logging::now_ms();
                    net::reset_network_state();
                }
                // flow tidak dikomit juga bila penyerahan code gagal — serahkan
                // ulang tiap ±10 dtk (idempoten di sisi server; yang sudah
                // dikomit cukup menunggu)
                if pending_ticks >= 10 {
                    if let Some((params, code)) = redeliver {
                        if logging::now_ms() - last_redeliver > 10_000 {
                            last_redeliver = logging::now_ms();
                            if !said_redeliver {
                                said_redeliver = true;
                                outln("\n    [i] flow belum dikomit server — code diserahkan ulang (pemulihan jaringan) ...");
                            }
                            let _ = fetch_callback(params, code).await;
                        }
                    }
                }
                crate::zproc::sleep_ms(wait_ms).await;
                continue;
            }
            PollResult::Data(d) => {
                if pending_ticks > 0 {
                    outln("");
                }
                return Some(d);
            }
        }
    }
    None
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

/// Tukar token mentah z.ai menjadi token bisnis (persis seperti yang dilakukan aplikasi).
pub async fn exchange_business_token(raw_zai: &str) -> Result<String, String> {
    let spec = ReqSpec::post("https://api.z.ai/api/auth/z/login")
        .header("Content-Type", "application/json")
        .body(json!({ "token": raw_zai }).to_string());
    let res = match net::smart_fetch_direct_first(spec).await {
        Ok(r) => r,
        Err(e) => return Err(format!("gagal menukar token bisnis: {}", e.msg)),
    };
    let j: Option<Value> = serde_json::from_str(&res.text).ok();
    let code = j.as_ref().and_then(|x| x.get("code")).and_then(|v| {
        if let Some(n) = v.as_i64() {
            Some(n.to_string())
        } else {
            v.as_str().map(|s| s.to_string())
        }
    });
    let ok = code.is_none() || code.as_deref() == Some("0") || code.as_deref() == Some("200");
    let success_false = j.as_ref().and_then(|x| x.get("success")).and_then(|v| v.as_bool()) == Some(false);
    if !ok || success_false {
        return Err(String::from(
            "server menolak penukaran token (token mungkin kedaluwarsa — ulangi dari awal)",
        ));
    }
    let tok = j
        .as_ref()
        .and_then(|x| x.get("data"))
        .map(|d| {
            d.get("access_token")
                .or_else(|| d.get("accessToken"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
        })
        .unwrap_or("")
        .trim()
        .to_string();
    if tok.is_empty() {
        return Err(String::from("respons penukaran tidak berisi access_token"));
    }
    Ok(tok)
}

pub struct PollTokens {
    pub raw_zai: Option<String>,
    pub jwt: Option<String>,
    pub user_raw: Option<String>,
    pub refresh: Option<String>,
}

// ---------------------------------------------------------------------------
// Flow OAuth CLI — init bersama (dipakai finish_token_login & pemulihan sesi)
// ---------------------------------------------------------------------------

pub struct CliFlowInit {
    pub flow_id: String,
    pub tokens: Vec<String>,
    pub interval_ms: u64,
    pub expires_at_server: Option<i64>,
    pub params: OauthParams,
}

/// Mulai flow OAuth CLI (POST zcode.z.ai/api/v1/oauth/cli/init) dengan
/// percobaan ulang jaringan. Err = dump respons server (sudah dipendekkan 400
/// karakter) — pemanggil mencetak pesannya sendiri.
pub async fn init_cli_flow() -> Result<CliFlowInit, String> {
    let init_bearer = crypt::random_hex(32);
    // koneksi ke zcode.z.ai kadang gagal level jaringan (DNS/reset edge) —
    // coba ulang sebelum menyerah, akun chat.z.ai-nya sudah jadi
    let mut init_res = None;
    for attempt in 0..3 {
        let r = net::api_post(
            "https://zcode.z.ai/api/v1/oauth/cli/init",
            &init_bearer,
            &json!({ "provider": "zai" }),
        )
        .await;
        let connected = r.status != 0;
        init_res = Some(r);
        if connected || attempt == 2 {
            break;
        }
        outln(&format!("    [i] Koneksi ke zcode.z.ai gagal — mencoba ulang ({}/3) ...", attempt + 2));
        crate::zproc::sleep_ms(2500).await;
    }
    let init_res = init_res.unwrap();
    let d = match &init_res.json {
        Some(j) if j.get("code").and_then(|v| v.as_i64()) == Some(0) && j.get("data").is_some() => {
            j.get("data").cloned().unwrap()
        }
        _ => {
            let dump = init_res
                .json
                .as_ref()
                .map(|j| serde_json::to_string(j).unwrap_or_default())
                .unwrap_or_else(|| init_res.text.clone());
            return Err(dump.chars().take(400).collect());
        }
    };
    let flow_id = d.get("flow_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let poll_token = d
        .get("poll_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| init_bearer.clone());
    let interval_ms = (d
        .get("poll_interval_sec")
        .and_then(|v| v.as_f64())
        .map(|f| f as u64)
        .filter(|v| *v >= 1))
    .unwrap_or(2)
        * 1000;
    let expires_at_server = d
        .get("expires_at")
        .and_then(|v| v.as_f64())
        .map(|f| f as i64 * 1000)
        .filter(|v| *v > 0);
    let params = params_from_authorize_url(d.get("authorize_url").and_then(|v| v.as_str()).unwrap_or(""));
    Ok(CliFlowInit {
        flow_id,
        tokens: vec![poll_token, init_bearer],
        interval_ms,
        expires_at_server,
        params,
    })
}

fn looks_jwt(v: &str) -> bool {
    v.split('.').count() == 3 && v.len() > 40
}

/// Kumpulkan kandidat token dari bentuk respons apa pun (kunci nested diberi awalan jalur).
pub fn extract_poll_tokens(data: &Value) -> PollTokens {
    let mut strings: Vec<(String, String)> = Vec::new();
    fn walk(o: &Value, prefix: &str, out: &mut Vec<(String, String)>) {
        let Some(obj) = o.as_object() else { return };
        for (k, v) in obj {
            let p = if prefix.is_empty() { k.clone() } else { format!("{}.{}", prefix, k) };
            match v {
                Value::String(s) => out.push((p.to_lowercase(), s.clone())),
                Value::Object(_) => walk(v, &p, out),
                _ => {}
            }
        }
    }
    walk(data, "", &mut strings);

    let get = |names: &[&str]| -> Option<String> {
        for want in names {
            for (k, v) in &strings {
                if k == want || k.ends_with(&format!(".{}", want)) {
                    return Some(v.clone());
                }
            }
        }
        None
    };

    // data.token -> zcodejwttoken; data.zai.access_token -> token mentah z.ai; data.user -> profil
    let mut jwt = get(&["token", "zcode_jwt", "zcodejwttoken", "jwt_token", "jwt"]);
    if let Some(j) = &jwt {
        if !looks_jwt(j) {
            let alt = strings.iter().find(|(k, v)| looks_jwt(v) && !k.contains("refresh") && !k.contains("zai."));
            jwt = alt.map(|(_, v)| v.clone());
        }
    }
    let raw_zai = get(&["zai.access_token", "access_token", "accesstoken"]);
    let user_raw = {
        let uo = data
            .get("user")
            .or_else(|| data.get("user_info"))
            .or_else(|| data.get("userInfo"));
        match uo {
            Some(u) if u.is_object() => serde_json::to_string(u).ok(),
            _ => get(&["user_info", "userinfo"]),
        }
    };
    let refresh = get(&["refresh_token", "refreshtoken"]);
    PollTokens { raw_zai, jwt, user_raw, refresh }
}

pub async fn build_credentials_from_oauth(data: &Value) -> Result<Map<String, Value>, String> {
    let t = extract_poll_tokens(data);
    if t.raw_zai.is_none() && t.jwt.is_none() {
        return Err(String::from("respons poll tidak berisi token yang dikenali"));
    }
    let Some(chat_token) = t.raw_zai.clone() else {
        return Err(String::from("respons poll tidak berisi data.zai.access_token"));
    };
    // FORMAT APLIKASI RESMI (terverifikasi dari file credentials buatan
    // aplikasi): oauth:zai:access_token = token sesi api.z.ai hasil penukaran
    // (JWT HS512, TANPA exp). BUKAN token OAuth chat.z.ai (JWT ber-exp ±1 jam,
    // iss user-service) — token itu membuat aplikasi menolak sesi dan
    // menampilkan tombol Connect setelah kedaluwarsa.
    // Sekaligus memicu grant Start Plan (fetch_account_balance_raw_with_mid)
    // secara paralel sehingga tampilkan_status_plan selesai instan dari cache RAM.
    let jwt_for_bal = t.jwt.clone().unwrap_or_default();
    let mid_for_bal = crate::device::active_device_mid().unwrap_or_default();
    let (business_res, _) = tokio::join!(
        exchange_business_token(&chat_token),
        async {
            if !jwt_for_bal.is_empty() {
                let (_, raw1) = net::fetch_account_balance_raw_with_mid(&jwt_for_bal, &mid_for_bal).await;
                let has_plan = raw1
                    .as_ref()
                    .and_then(|j| {
                        j.get("data")
                            .and_then(|d| d.get("plans"))
                            .or_else(|| j.get("plans"))
                    })
                    .and_then(|v| v.as_array())
                    .map(|a| !a.is_empty())
                    .unwrap_or(false);
                if !has_plan {
                    crate::zproc::sleep_ms(70).await;
                    let _ = net::fetch_account_balance_raw_with_mid(&jwt_for_bal, &mid_for_bal).await;
                }
            }
        }
    );
    let business = business_res?;
    let mut cred = Map::new();
    cred.insert(String::from("oauth:zai:access_token"), Value::String(crypt::encrypt_value(&business)));
    match &t.jwt {
        Some(jwt) => {
            cred.insert(String::from("zcodejwttoken"), Value::String(crypt::encrypt_value(jwt)));
        }
        None => outln("[!] Peringatan: respons tidak berisi zcode JWT (data.token) — akun ini mungkin tetap diminta login ulang oleh aplikasi."),
    }
    if let Some(refresh) = &t.refresh {
        cred.insert(String::from("oauth:zai:refresh_token"), Value::String(crypt::encrypt_value(refresh)));
    }
    let user_raw = t.user_raw.unwrap_or_else(|| String::from("{}"));
    cred.insert(String::from("oauth:zai:user_info"), Value::String(crypt::encrypt_value(&user_raw)));
    cred.insert(
        // PENTING (temuan app.asar): aplikasi membaca "oauth:active_provider"
        // (konstanta Qt) — BUKAN "oauth:zai:active_provider". Nama salah membuat
        // restoreCachedSession menjawab "no active provider" dan UI menampilkan
        // tombol Connect meski token lengkap.
        String::from("oauth:active_provider"),
        Value::String(crypt::encrypt_value("zai")),
    );
    Ok(cred)
}

/// Bangun credentials dari data poll, tolak bila akun sudah tersimpan, simpan snapshot.
pub async fn save_flow_account(data: &Value, name_arg: Option<&str>, source: &str) -> store::AResult<Value> {
    let built = build_credentials_from_oauth(data)
        .await
        .map_err(AppError::new)?;
    let identity = store::account_identity(&built);
    let email = identity
        .as_ref()
        .and_then(|i| i.info.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let local = if email.contains('@') { email.split('@').next().unwrap_or("").to_string() } else { String::new() };
    // akun yang sama (fingerprint atau email sama) sudah tersimpan -> tolak
    let names = store::list_account_names();
    let mut dup: Option<String> = None;
    let want_fp = identity.as_ref().map(|i| i.fingerprint.as_str()).unwrap_or("");
    if !want_fp.is_empty() {
        for n in &names {
            let m = store::load_account_meta_only(n);
            if let Some(fp) = m.get("fingerprint").and_then(|v| v.as_str()) {
                if !fp.is_empty() {
                    if fp == want_fp {
                        dup = Some(n.clone());
                        break;
                    }
                    continue;
                }
            }
            let hit = (|| -> Option<bool> {
                let acc = store::load_account(n).ok()?;
                let id = store::account_identity(&acc.cred_obj)?;
                Some(id.fingerprint == want_fp)
            })();
            if hit == Some(true) {
                dup = Some(n.clone());
                break;
            }
        }
    }
    if dup.is_none() {
        dup = store::find_saved_by_email(&email);
    }
    if let Some(d) = dup {
        return Err(store::dup_account_error(&email, &d));
    }
    let name = name_arg
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if !local.is_empty() {
                local
            } else {
                format!("akun-{}", names.len() + 1)
            }
        });
    let mut extra = Map::new();
    extra.insert(String::from("source"), Value::String(source.to_string()));
    let meta = store::save_account(&name, &serde_json::to_string_pretty(&Value::Object(built))?, Some(extra))?;
    Ok(meta)
}

// ---------------------------------------------------------------------------
// finishTokenLogin — rantai lengkap atau lanjutan dari login terbantu
// ---------------------------------------------------------------------------

/// auto_switch: Some(true) = langsung ganti+restart, Some(false) = tidak, None = tanya.
pub async fn finish_token_login(
    token: Option<&str>,
    me: Option<&Value>,
    name_arg: Option<&str>,
    auto_switch: Option<bool>,
    source: &str,
    pre_data: Option<Value>,
) -> Option<Value> {
    finish_token_login_with_init(token, me, name_arg, auto_switch, source, pre_data, None).await
}

pub async fn finish_token_login_with_init(
    token: Option<&str>,
    me: Option<&Value>,
    name_arg: Option<&str>,
    auto_switch: Option<bool>,
    source: &str,
    pre_data: Option<Value>,
    pre_init: Option<CliFlowInit>,
) -> Option<Value> {
    let _ = me;
    logging::log_step(
        "finish-entry",
        &format!("source={} preData={}", if source.is_empty() { "token" } else { source }, pre_data.is_some()),
    );
    let mut data = pre_data;
    if data.is_none() {
        let token = token?;
        let init = match pre_init {
            Some(i) => i,
            None => match init_cli_flow().await {
                Ok(i) => i,
                Err(dump) => {
                    outln(&format!("    [x] Gagal memulai flow login: {}", dump));
                    logging::set_exit_code(1);
                    return None;
                }
            },
        };
        let CliFlowInit { flow_id, tokens, interval_ms, expires_at_server, params } = init;

        let code = match chat_zai_authorize(token, &params).await {
            Ok(c) => c,
            Err(e) => {
                outln(&format!("[x] {}", e));
                logging::set_exit_code(1);
                return None;
            }
        };

        // sama seperti redirect browser: serahkan code ke callback ZCode.
        // Kegagalan transport kini diulang 3x — dan bila tetap gagal, code
        // diserahkan ulang otomatis selama polling (lihat wait_for_cli_approval)
        if !fetch_callback(&params, &code).await {
            outln("    [!] Penyerahan code ke ZCode gagal (jaringan) — diulang otomatis selama menunggu ...");
        }

        let expires_at = expires_at_server.unwrap_or(logging::now_ms() + 2 * 60 * 1000);
        data = wait_for_cli_approval(&flow_id, &tokens, interval_ms, expires_at, Some((&params, &code))).await;
        if data.is_none() {
            outln("\n    [x] Flow tidak selesai (token mungkin kedaluwarsa). Ulangi dari awal.");
            logging::set_exit_code(1);
            return None;
        }
    }
    let data = data.unwrap();
    let meta = match save_flow_account(&data, name_arg, source).await {
        Ok(m) => {
            logging::log_step("saved", &format!("nama={}", m.get("name").and_then(|v| v.as_str()).unwrap_or("")));
            m
        }
        Err(e) => {
            logging::log_step("save-failed", &e.msg.chars().take(150).collect::<String>());
            if e.dup {
                outln(&format!("    [x] {}", e.msg));
            } else {
                outln(&format!("    [x] Gagal menyimpan: {}", e.msg));
                outln("    Alternatif: menu [2] (email + password), atau login di aplikasi ZCode lalu jalankan: zr capture");
            }
            logging::set_exit_code(1);
            return None;
        }
    };

    let mut do_switch = auto_switch;
    if do_switch.is_none() {
        let y = logging::prompt("  Langsung jadikan akun aktif + restart ZCode? [Y/n]: ");
        do_switch = Some(logging::yes_no(&y, true));
    }
    if do_switch == Some(false) {
        return Some(meta);
    }
    let name = meta.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if let Err(e) = crate::zproc::perform_switch(&name, crate::zproc::SwitchMode::Restart, true).await {
        outln(&format!(
            "    [x] Ganti akun gagal: {} (snapshot tetap tersimpan, coba: zr switch {})",
            e.msg, name
        ));
        logging::set_exit_code(1);
    }
    Some(meta)
}

/// Hasil pemulihan sesi.
pub enum RefreshOutcome {
    /// Token akun masih diterima server — tidak ada yang perlu diubah.
    Healthy,
    /// Pemulihan selesai — snapshot credentials akun sudah diperbarui.
    Refreshed,
}

/// PEMULIHAN SESI TANPA BROWSER — selesaikan ulang flow OAuth CLI memakai
/// token sesi chat.z.ai yang tersimpan di meta akun (JWT ES256 tanpa exp,
/// direkam saat akun ditambahkan lewat menu [2]/[4]/addmail). Otorisasi
/// dilakukan via API (chat_zai_authorize), bukan halaman web — captcha tidak
/// ada di jalur ini. Snapshot akun ditimpa dengan token baru dari server;
/// meta lain (deviceProfile, mailbox, dsb.) dipertahankan.
///
/// Akun yang tokennya masih diterima server dikembalikan sebagai Healthy —
/// sesi yang valid tidak disentuh (tidak ada penerbitan token baru sia-sia).
///
/// Fungsi ini TANPA prompt — aman dipanggil dari daemon.
pub async fn refresh_account_session(name: &str) -> Result<RefreshOutcome, String> {
    refresh_account_session_ext(name, false).await
}

/// Versi `refresh_account_session` dengan saklar paksa: `force = true`
/// menerbitkan token BARU walau token lama masih diterima server — dipakai
/// pergantian akun mode tutup-buka ZCode (menu [1] opsi 1) supaya akun yang
/// dipasang selalu membawa token segar dari server, bukan token lama yang
/// tersimpan sejak akun ditangkap/dipulihkan terakhir kali.
pub async fn refresh_account_session_ext(name: &str, force: bool) -> Result<RefreshOutcome, String> {
    let acc = store::load_account(name).map_err(|e| e.msg)?;
    // Pertahankan sesi yang masih valid: cek token saat ini ke server lebih
    // dulu — KECUALI mode paksa: token baru selalu diterbitkan agar berganti.
    if !force {
        let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
        if !jwt.is_empty() {
            let (status, _) = net::fetch_account_balance_ex(&jwt).await;
            if status == 200 {
                return Ok(RefreshOutcome::Healthy);
            }
        }
    }
    let Some(mut sess) = store::load_chat_session_token(&acc.meta) else {
        return Err(String::from(
            "akun ini tidak punya token sesi tersimpan — pulihkan sekali lewat menu [2] (captcha sekali) supaya berikutnya bisa dipulihkan otomatis",
        ));
    };
    let saved_cookie = store::load_chat_session_cookie(&acc.meta);
    // Untuk session_mode=token_v2 (JWT TTL 1 jam, masa sesi 30 hari via cookie
    // refresh): bila JWT sudah/hampir habis dan cookie refresh tersedia, segarkan
    // dulu via POST /api/v1/auths/refresh sebelum whoami/authorize.
    if is_jwt_expired_or_near(&sess, 60) {
        if let Some(ref ck) = saved_cookie {
            if let Ok((fresh_tok, new_ck)) = chat_zai_refresh_token(&sess, ck).await {
                sess = fresh_tok;
                store::save_chat_session_token(name, &sess);
                if let Some(c) = new_ck {
                    store::save_chat_session_cookie(name, &c);
                }
                logging::log_step("refresh", &format!("akun={} token_v2-refreshed", name));
            }
        }
    }
    // token sesi masih diakui server? bila sudah dicabut, coba segarkan sekali
    // memakai refresh cookie (token_v2) sebelum menyerah ke login ulang (captcha).
    // Jalankan paralel dengan init_cli_flow (host berbeda: chat.z.ai vs zcode.z.ai).
    let (mut me, init_res) = tokio::join!(chat_zai_whoami(&sess), init_cli_flow());
    if session_is_valid(&me).is_none() {
        if let Some(ref ck) = saved_cookie {
            if let Ok((fresh_tok, new_ck)) = chat_zai_refresh_token(&sess, ck).await {
                sess = fresh_tok;
                store::save_chat_session_token(name, &sess);
                if let Some(c) = new_ck {
                    store::save_chat_session_cookie(name, &c);
                }
                me = chat_zai_whoami(&sess).await;
            }
        }
    }
    let Some((_me, email)) = session_is_valid(&me) else {
        return Err(String::from(
            "token sesi chat sudah tidak diakui server — satu-satunya jalan: login ulang (menu [2], captcha sekali)",
        ));
    };
    logging::log_step("refresh", &format!("akun={} sesi-valid email={}", name, email));

    let init = init_res?;
    let CliFlowInit { flow_id, tokens, interval_ms, expires_at_server, params } = init;
    let expires_at = expires_at_server.unwrap_or(logging::now_ms() + 2 * 60 * 1000);

    let code = chat_zai_authorize(&sess, &params).await?;
    // sama seperti redirect browser: serahkan code ke callback ZCode
    let _ = fetch_callback(&params, &code).await;

    let data = wait_for_cli_approval(&flow_id, &tokens, interval_ms, expires_at, Some((&params, &code))).await;
    let Some(data) = data else {
        return Err(String::from(
            "flow tidak selesai dalam waktu wajar — server tidak menyetujui; ulangi: zr refresh",
        ));
    };
    let mid = crate::device::ensure_for_account(name, &acc.meta).device_mid;
    let new_jwt = extract_poll_tokens(&data).jwt.unwrap_or_default();
    let (built_res, _) = tokio::join!(
        build_credentials_from_oauth(&data),
        async {
            if !new_jwt.is_empty() {
                let _ = net::fetch_account_balance_raw_with_mid(&new_jwt, &mid).await;
            }
        }
    );
    let built = built_res?;
    let raw = serde_json::to_string_pretty(&Value::Object(built)).map_err(|e| e.to_string())?;
    store::update_account_credentials(name, &raw).map_err(|e| e.msg)?;
    logging::log_step("refresh-ok", &format!("akun={}", name));
    Ok(RefreshOutcome::Refreshed)
}

pub fn params_from_authorize_url(authorize_url: &str) -> OauthParams {
    let au = url::Url::parse(authorize_url).ok();
    let g = |k: &str| {
        au.as_ref()
            .and_then(|u| u.query_pairs().find(|(kk, _)| kk == k).map(|(_, v)| v.to_string()))
            .unwrap_or_default()
    };
    OauthParams { client_id: g("client_id"), redirect_uri: g("redirect_uri"), state: g("state") }
}

/// Serahkan code ke callback ZCode (redirect manual, 20 dtk; hasil diabaikan).
/// Serahkan code ke callback ZCode (persis redirect browser). Return true
/// bila server MENJAWAB (status apa pun = tersampaikan); false = transport
/// gagal terus. DULU hasilnya diabaikan total — kegagalan sekali di jaringan
/// flaky membuat flow tidak pernah dikomit dan polling berjalan sampai
/// kedaluwarsa (dulu terlihat sebagai deretan titik yang sangat lama).
pub async fn fetch_callback(params: &OauthParams, code: &str) -> bool {
    for attempt in 0..3 {
        let mut cb = match url::Url::parse(&params.redirect_uri) {
            Ok(u) => u,
            Err(_) => return false,
        };
        cb.query_pairs_mut().append_pair("code", code);
        cb.query_pairs_mut().append_pair("state", &params.state);
        let spec = ReqSpec::get(cb.to_string()).timeout(12000).no_redirect();
        match net::smart_fetch_direct_first(spec).await {
            Ok(_) => return true,
            Err(_) => {
                if attempt + 1 < 3 {
                    net::reset_network_state();
                    crate::zproc::sleep_ms(1500).await;
                }
            }
        }
    }
    false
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

// ---------------------------------------------------------------------------
// tmailgo.com — email sementara untuk pembuatan akun otomatis (HAR 2026-12-03)
// ---------------------------------------------------------------------------

pub const TMAIL: &str = "https://tmailgo.com";
pub const TMAIL_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";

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
/// mendukung domain sendiri (catch-all IMAP) & tmailgo.com sesuai mode pilihan user,
/// dan SELALU melewati domain yang sedang dalam masa jeda blokir 1 minggu.
pub async fn create_signup_mailbox(desired_pw: &str) -> Result<TmailMailbox, String> {
    use crate::custom_mail::{self, DomainMode};

    let cfg = custom_mail::load_config();
    let blocked = crate::cmds_buat::blocked_mail_domains();
    let has_custom_domains = !cfg.domains.is_empty();
    let imap_ok = cfg.imap_ready();

    let make_custom = |dom: String| TmailMailbox {
        email: custom_mail::generate_custom_email(&dom),
        password: desired_pw.to_string(),
        token: String::new(),
        source: MailSource::CustomImap,
    };

    match cfg.mode {
        DomainMode::CustomOnly => {
            if !has_custom_domains {
                return Err(String::from(
                    "CUSTOM_CONFIG_ERROR: Mode 'Hanya Domain Sendiri' aktif tetapi daftar domain sendiri masih kosong. Tambahkan domain di tombol Kelola Domain.",
                ));
            }
            if !imap_ok {
                return Err(String::from(
                    "CUSTOM_CONFIG_ERROR: Inbox IMAP belum diatur (Email & App Password). Atur dulu di tombol Kelola Domain → tab Inbox IMAP agar link verifikasi bisa dibaca otomatis.",
                ));
            }
            if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                return Ok(make_custom(dom));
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
            if has_custom_domains && imap_ok {
                if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                    return Ok(make_custom(dom));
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
                if has_custom_domains && !imap_ok {
                    static WARNED_IMAP: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !WARNED_IMAP.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        outln("  [!] Domain sendiri sudah diisi tetapi Inbox IMAP belum diatur — memakai tmailgo.com sementara (atur IMAP di tombol Kelola Domain).");
                    }
                }
                tmail_create_mailbox_ex(desired_pw, &blocked).await
            }
        }
        DomainMode::Combined => {
            let custom_avail: Vec<String> = if has_custom_domains && imap_ok {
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
                    return Ok(make_custom(dom));
                }
            }
            if !tmail_avail.is_empty() {
                if let Ok(mb) = tmail_create_mailbox_ex(desired_pw, &blocked).await {
                    return Ok(mb);
                }
            }
            if let Some(dom) = custom_mail::pick_next_custom_domain(&blocked) {
                return Ok(make_custom(dom));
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
    let custom_active: Vec<String> = if !cfg.domains.is_empty() && cfg.imap_ready() {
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
            if !cfg.imap_ready() {
                return Err(String::from(
                    "Inbox IMAP belum diatur. Buka Kelola Domain → tab Inbox IMAP lalu isi Email & App Password IMAP terlebih dahulu.",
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

/// Cek daftar link verifikasi sesuai sumber mailbox (tmailgo API vs IMAP catch-all).
pub async fn list_verify_links(source: MailSource, recipient: &str, token: &str) -> Vec<(String, String)> {
    match source {
        MailSource::Tmailgo => tmail_list_verify_links(recipient, token).await,
        MailSource::CustomImap => crate::custom_mail::imap_list_verify_links(recipient).await,
    }
}

/// Cek inbox sekali sesuai sumber mailbox.
pub async fn check_verify_once(source: MailSource, recipient: &str, token: &str) -> Option<(String, String)> {
    list_verify_links(source, recipient, token).await.into_iter().next()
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
