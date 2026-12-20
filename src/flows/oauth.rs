// flows/oauth.rs — OAuth CLI flow (zcode.z.ai), tukar token bisnis & pemulihan sesi
use super::*;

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

pub(super) fn urlencoding_escape(s: &str) -> String {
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
