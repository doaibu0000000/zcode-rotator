// cmds_login.rs — login terbantu (CDP), add via browser, addmail via email
// (port cmdLogin/cmdAdd/cmdAddMail/addMailSend/addMailFinish dari zcode-rotator.js)
use crate::browser;
use crate::crypt;
use crate::flows;
use crate::logging::{self, outln};
use crate::net;
use crate::store::{self, AResult};
use crate::zproc;
use serde_json::{json, Value};

pub struct AddFastFlags {
    pub positional: Vec<String>,
    pub password: Option<String>,
    pub switch_flag: bool,
    pub http_only: bool,
    pub token: Option<String>,
    pub device: Option<String>,
}

pub fn parse_add_fast_flags(rest: &[String]) -> AddFastFlags {
    let mut out = AddFastFlags { positional: Vec::new(), password: None, switch_flag: false, http_only: false, token: None, device: None };
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "--list" || a == "--pick" || a == "--manual" {
            if a == "--pick" || a == "--manual" {
                i += 1; // nilai flag dilewati (kompatibilitas bentuk lama)
            }
        } else if a == "--password" {
            out.password = rest.get(i + 1).cloned();
            i += 1;
        } else if a == "--device" {
            // device pra-dibuat menu (JSON DeviceProfile) — sudah tampil di layar
            out.device = rest.get(i + 1).cloned();
            i += 1;
        } else if a == "--switch" {
            out.switch_flag = true;
        } else if a == "--no-switch" {
            out.switch_flag = false;
        } else if a == "--http" {
            out.http_only = true;
        } else if a == "--token" {
            out.token = rest.get(i + 1).cloned();
            i += 1;
        } else if !a.starts_with("--") {
            out.positional.push(a.clone());
        }
        i += 1;
    }
    out
}

/// Selesaikan login dari token sesi chat.z.ai yang SUDAH VALID (mis. dari HAR,
/// localStorage, atau PC lain) — murni HTTP: whoami → flow OAuth CLI → approve
/// → poll → tukar business token → simpan akun + rekam token sesi untuk
/// pemulihan berikutnya. Tidak ada browser di jalur ini.
/// Return Some(meta akun) bila tersimpan.
async fn complete_http_login(
    sess: &str,
    expect_email: &str,
    name_arg: &str,
    switch_flag: bool,
    source: &str,
) -> Option<Value> {
    let me = flows::chat_zai_whoami(sess).await;
    match flows::session_is_valid(&me) {
        Some((me, me_email)) if me_email.eq_ignore_ascii_case(expect_email) => {
            outln(&format!("  [HTTP] [OK] Sesi valid untuk {} — menyelesaikan via API (tanpa browser) ...", me_email));
            logging::log_step("http-login-ok", &format!("{} src={}", me_email, source));
            let meta = flows::finish_token_login(Some(sess), Some(&me), Some(name_arg), Some(switch_flag), source, None).await;
            if let Some(m) = &meta {
                if let Some(mname) = m.get("name").and_then(|v| v.as_str()) {
                    store::save_chat_session_token(mname, sess);
                }
            }
            meta
        }
        Some((_, other)) => {
            outln(&format!("  [HTTP] [!] Token sesi milik email lain ({}) — dibatalkan.", other));
            logging::set_exit_code(1);
            None
        }
        None => {
            outln("  [HTTP] [!] Token sesi tidak valid / ditolak server (atau akun tamu).");
            logging::set_exit_code(1);
            None
        }
    }
}

fn email_valid(email: &str) -> bool {
    !email.is_empty() && email.contains('@')
}

/// Akun dengan email ini sudah tersimpan: cek kesehatan tokennya ke server.
/// Bila token DITOLAK server (401/403) dan token sesi chat tersimpan, tawarkan
/// pemulihan otomatis tanpa browser. Return true bila alur berakhir di sini
/// (pemulihan selesai / pengguna memilih jalan ini).
async fn try_recover_saved_account(name: &str) -> bool {
    let Ok(acc) = store::load_account(name) else { return false };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return false;
    }
    outln(&format!(
        "    [i] Email ini sudah tersimpan sebagai \"{}\" — mengecek kesehatan tokennya ...",
        name
    ));
    let (status, _) = net::fetch_account_balance_ex(&jwt).await;
    match status {
        200 => {
            outln("    [i] Token akun itu masih SEHAT — tidak ada yang perlu dilakukan (lihat `zr list`).");
            false
        }
        401 | 403 => {
            if store::load_chat_session_token(&acc.meta).is_none() {
                outln("    [!] Token akun itu DITOLAK server dan tidak ada token sesi tersimpan.");
                outln("        Pilihan: hapus dulu (menu [3]) lalu tambahkan ulang di sini, atau");
                outln("        login akun itu di aplikasi ZCode lalu: zr capture");
                return false;
            }
            outln("    [!] Token akun itu DITOLAK server (kedaluwarsa/dicabut).");
            let y = logging::prompt("    Pulihkan sesi otomatis TANPA browser (pakai token sesi tersimpan)? [Y/n]: ");
            if !logging::yes_no(&y, true) {
                return false;
            }
            match flows::refresh_account_session(name).await {
                Ok(flows::RefreshOutcome::Refreshed) => {
                    outln(&format!("    [OK] Sesi akun \"{}\" dipulihkan tanpa browser.", name));
                    let y2 = logging::prompt("    Langsung jadikan akun aktif + restart ZCode? [Y/n]: ");
                    if logging::yes_no(&y2, true) {
                        if let Err(e) = crate::zproc::perform_switch(name, crate::zproc::SwitchMode::Restart, true).await {
                            outln(&format!(
                                "    [x] Ganti akun gagal: {} (snapshot tetap pulih, coba: zr switch {})",
                                e.msg, name
                            ));
                            logging::set_exit_code(1);
                        }
                    }
                    true
                }
                Ok(flows::RefreshOutcome::Healthy) => {
                    outln("    [i] Token akun ternyata masih diterima server — tidak ada yang perlu dipulihkan.");
                    false
                }
                Err(e) => {
                    outln(&format!("    [x] Pemulihan gagal: {}", e));
                    false
                }
            }
        }
        // gangguan jaringan/lainnya: biarkan penolakan bawaan (token belum tentu bermasalah)
        _ => false,
    }
}

pub async fn cmd_login(args: &[String]) -> AResult<()> {
    let f = parse_add_fast_flags(args);
    // device pra-dibuat menu (sudah dicetak di atas prompt email) — dipakai
    // apa adanya; CLI tanpa --device tetap membuat device baru di titik semula.
    let dev_seeded = f
        .device
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| crate::device::DeviceProfile::from_value(&v));
    // TAMBAH AKUN (login terbantu) SELALU memakai jaringan langsung pengguna —
    // tanpa proxy apa pun: state proxy aktif milik proses menu (sisa aksi
    // proxy/buat/klaim sebelumnya) dibersihkan di sini supaya SEMUA request
    // flow (init/poll/authorize/exchange/whoami) konsisten dari jaringan yang
    // sama dengan jendela login-nya — captcha dinilai server per-IP.
    logging::set_active_proxy("");
    browser::clean_stale_login_profiles();
    let name_arg = f.positional.iter().find(|a| !a.contains('@')).cloned().unwrap_or_default();
    outln("");
    let mut email = f.positional.iter().find(|a| a.contains('@')).cloned().unwrap_or_default();
    if email.is_empty() {
        email = logging::prompt("  Email: ").trim().to_string();
    }
    if !email_valid(&email) {
        outln("    [x] Email tidak valid.");
        logging::set_exit_code(1);
        return Ok(());
    }
    let mut password = f.password.clone().unwrap_or_default();
    // Tempelan "email-password" jadi satu baris (keduanya berisi @) dipecah otomatis.
    let re_combo = regex::Regex::new(r"^(\S+@\S+)-(\S+@\S+)$").unwrap();
    let email_for_combo = email.clone();
    if let Some(c) = re_combo.captures(&email_for_combo) {
        email = c[1].to_string();
        if password.is_empty() {
            password = c[2].to_string();
        }
    }

    // akun dengan email ini sudah pernah disimpan? cek dulu kesehatannya:
    // sehat -> tolak seperti biasa; token ditolak server + token sesi chat
    // tersimpan -> tawarkan pemulihan TANPA browser (tidak perlu captcha)
    if let Some(dup) = store::find_saved_by_email(&email) {
        if !try_recover_saved_account(&dup).await {
            outln("");
            outln("    [x] Akun ini sudah tersedia, gunakan akun lain.");
            logging::set_exit_code(1);
        }
        return Ok(());
    }

    // adopsi token sesi yang sudah valid (mis. dari HAR/localStorage/PC lain):
    // murni HTTP, tanpa browser, tanpa captcha — token diverifikasi server dulu.
    if let Some(tok_arg) = &f.token {
        let sess = if let Some(path) = tok_arg.strip_prefix('@') {
            match std::fs::read_to_string(path) {
                Ok(s) => s.trim().to_string(),
                Err(e) => {
                    outln(&format!("    [x] Tidak bisa membaca file token ({}): {}", path, e));
                    logging::set_exit_code(1);
                    return Ok(());
                }
            }
        } else {
            tok_arg.clone()
        };
        let Some(sess) = flows::extract_jwt(&sess) else {
            outln("    [x] Nilai --token bukan JWT sesi chat.z.ai yang dikenali.");
            logging::set_exit_code(1);
            return Ok(());
        };
        logging::log_step("login-entry", &format!("email={} mode=token-adopt", email));
        store::acquire_login_lock();
        // device baru untuk akun ini (konsisten dengan jalur login:
        // init OAuth butuh header sesi ZCode + deviceMid)
        let dev = dev_seeded.clone().unwrap_or_else(crate::device::DeviceProfile::generate);
        crate::device::set_active(Some(dev.clone()));
        let meta = complete_http_login(&sess, &email, &name_arg, f.switch_flag, "token-adopt").await;
        if let Some(m) = &meta {
            if let Some(mname) = m.get("name").and_then(|v| v.as_str()) {
                let mut patch = serde_json::Map::new();
                patch.insert(String::from("deviceProfile"), dev.to_json());
                store::save_account_meta(mname, &patch);
            }
        }
        crate::device::set_active(None);
        return Ok(());
    }

    if password.is_empty() {
        password = logging::prompt("  Password: ");
    }
    if password.is_empty() {
        outln("    [x] Password kosong.");
        logging::set_exit_code(1);
        return Ok(());
    }

    logging::log_step("login-entry", &format!("email={} switch={}", email, f.switch_flag));
    store::acquire_login_lock();

    // device baru untuk akun yang sedang ditambahkan (dianggap PC berbeda);
    // bila menu sudah membuat & menampilkannya (--device), jangan dicetak ulang
    let dev = match &dev_seeded {
        Some(d) => d.clone(),
        None => {
            let dev = crate::device::DeviceProfile::generate();
            outln(&format!(
                "  [DEV] Device baru: Chrome {} · {} · {}x{} · {}",
                dev.major,
                dev.gpu_name,
                dev.screen_w,
                dev.screen_h,
                dev.langs.first().map(|s| s.as_str()).unwrap_or("en-US")
            ));
            dev
        }
    };
    crate::device::set_active(Some(dev.clone()));

    let mut cap_retries = 0u32;
    let mut rate_waits = 0u32;
    let (sess_token, me, sess_cookie) = loop {
        let Some(cap_param) = crate::cmds_klaim::captcha_window::open_chat_auth(
            &email,
            "Login Akun Z.ai",
            180_000,
            "",
        )
        .await
        else {
            if crate::cmds_klaim::captcha_window::last_closed_by_user() {
                outln("    [i] Kotak captcha ditutup — alur login dihentikan.");
            } else {
                outln("    [x] Captcha tidak diselesaikan (batas waktu habis).");
            }
            crate::device::set_active(None);
            logging::set_exit_code(1);
            return Ok(());
        };

        let res = flows::signin_with_captcha(&email, &password, &cap_param).await;
        let (tok, me_direct) = flows::extract_auth_token_and_user(&res);

        if res.status == 200 && !tok.is_empty() {
            let me_raw = match flows::session_is_valid(&me_direct) {
                Some(_) => me_direct,
                None => flows::chat_zai_whoami(&tok).await,
            };
            if let Some((me, _)) = flows::session_is_valid(&me_raw) {
                break (tok, me, res.set_cookie);
            }
        }

        let err = flows::api_msg(&res);
        outln(&format!("    [!] Server: {}", err));
        let re_rate = regex::Regex::new(r"(?i)too many|rate").unwrap();
        if re_rate.is_match(&err) && rate_waits < 3 {
            rate_waits += 1;
            let re_sec = regex::Regex::new(r"(?i)(\d+)\s*second").unwrap();
            let sec = re_sec
                .captures(&err)
                .and_then(|c| c[1].parse::<i64>().ok())
                .unwrap_or(60)
                .clamp(5, 120);
            outln(&format!(
                "        Server minta jeda {} dtk — menunggu lalu membuka captcha baru ({}/3) ...",
                sec, rate_waits
            ));
            zproc::sleep_ms((sec as u64) * 1000).await;
            continue;
        }
        let re_cap = regex::Regex::new(r"(?i)captcha").unwrap();
        if re_cap.is_match(&err) && cap_retries < 3 {
            cap_retries += 1;
            outln(&format!(
                "        Captcha ditolak server — membuka ulang kotak captcha ({}/3) ...",
                cap_retries
            ));
            continue;
        }

        outln("    [x] Login gagal — periksa kembali email/password Anda.");
        crate::device::set_active(None);
        logging::set_exit_code(1);
        return Ok(());
    };

    outln("  [OK] Login berhasil via request — menyelesaikan otorisasi ZCode ...");
    let name_opt = if name_arg.is_empty() { None } else { Some(name_arg.as_str()) };
    let meta = flows::finish_token_login(
        Some(&sess_token),
        Some(&me),
        name_opt,
        Some(f.switch_flag),
        "http-signin",
        None,
    )
    .await;
    if let Some(m) = &meta {
        if let Some(mname) = m.get("name").and_then(|v| v.as_str()) {
            let mut patch = serde_json::Map::new();
            patch.insert(String::from("deviceProfile"), dev.to_json());
            patch.insert(String::from("zaiPassword"), Value::String(password.clone()));
            store::save_account_meta(mname, &patch);
            store::save_chat_session_token(mname, &sess_token);
            if let Some(ref ck) = sess_cookie {
                store::save_chat_session_cookie(mname, ck);
            }
        }
    }
    crate::device::set_active(None);
    Ok(())
}

pub async fn cmd_add(args: &[String]) -> AResult<()> {
    let name_arg = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
    outln("Menambah akun baru lewat browser ...");
    let init_bearer = crypt::random_hex(32);
    let init_res = net::api_post(
        "https://zcode.z.ai/api/v1/oauth/cli/init",
        &init_bearer,
        &json!({ "provider": "zai" }),
    )
    .await;
    let d = match &init_res.json {
        Some(j) if j.get("code").and_then(|v| v.as_i64()) == Some(0) && j.get("data").is_some() => {
            j.get("data").cloned().unwrap()
        }
        _ => {
            let dump = init_res
                .json
                .as_ref()
                .map(|j| serde_json::to_string_pretty(j).unwrap_or_default())
                .unwrap_or_else(|| init_res.text.clone());
            outln("[x] Gagal memulai flow login:");
            outln(&dump.chars().take(1200).collect::<String>());
            logging::set_exit_code(1);
            return Ok(());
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
    let expires_at = d
        .get("expires_at")
        .and_then(|v| v.as_f64())
        .map(|f| f as i64 * 1000)
        .filter(|v| *v > 0)
        .unwrap_or(logging::now_ms() + 10 * 60 * 1000);

    outln("");
    outln("  1. Browser akan terbuka (atau salin link di bawah ke browser).");
    outln("  2. LOGIN dengan akun z.ai BARU yang ingin ditambahkan.");
    outln("  3. Klik Setujui/Izinkan bila diminta.");
    outln("  4. Kembali ke sini — tool akan otomatis mendeteksi.");
    outln("");
    outln("  Link login:");
    outln(&format!("  {}", d.get("authorize_url").and_then(|v| v.as_str()).unwrap_or("")));
    outln("");
    net::open_browser(d.get("authorize_url").and_then(|v| v.as_str()).unwrap_or(""));
    outln("Menunggu persetujuan di browser (maks 10 menit) ...");

    let data =
        flows::wait_for_cli_approval(&flow_id, &[poll_token, init_bearer], interval_ms, expires_at, None).await;
    let Some(data) = data else {
        outln("\n[x] Waktu tunggu habis / flow tidak selesai.");
        outln("Alternatif: menu [2] (email + password — login terbantu).");
        logging::set_exit_code(1);
        return Ok(());
    };
    match flows::save_flow_account(&data, Some(&name_arg), "oauth-cli").await {
        Ok(meta) => {
            outln(&format!(
                "     Sekarang bisa dipakai: menu [1] (Ganti Akun ZCode) atau: zr switch {}",
                meta.get("name").and_then(|v| v.as_str()).unwrap_or("")
            ));
        }
        Err(e) => {
            if e.dup {
                outln(&format!("[x] {}", e.msg));
            } else {
                outln(&format!("[x] Gagal menyimpan: {}", e.msg));
                outln("Bentuk respons server:");
                outln(&serde_json::to_string_pretty(&data).unwrap_or_default().chars().take(2000).collect::<String>());
                outln("Alternatif: login akun itu di aplikasi ZCode, lalu jalankan: zr capture");
            }
            logging::set_exit_code(1);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// addmail — jalur email (tanpa browser)
// ---------------------------------------------------------------------------

pub async fn cmd_add_mail(args: &[String]) -> AResult<()> {
    let name_arg = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_default();
    let auto_flag = args.iter().any(|a| a == "--auto");
    let mailbox_pw_arg = args
        .iter()
        .position(|a| a == "--password")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    outln("");
    outln("  TAMBAH AKUN VIA EMAIL (tanpa browser)");
    outln("  -------------------------------------");
    outln("  Untuk akun yang verifikasinya BELUM diselesaikan (masih ada email");
    outln("  verifikasi dari z.ai yang belum dipakai).");
    outln("");
    let arg_email = args.iter().find(|a| !a.starts_with("--") && a.contains('@')).cloned();
    let email = match arg_email {
        Some(e) => e,
        None => logging::prompt("  Email akun z.ai: ").trim().to_string(),
    };
    if !email_valid(&email) {
        outln("    [x] Email tidak valid.");
        logging::set_exit_code(1);
        return Ok(());
    }

    // akun dengan email ini sudah pernah disimpan? tolak sebelum apa pun dimulai
    if let Some(dup) = store::find_saved_by_email(&email) {
        outln("    [x] Akun ini sudah tersedia, gunakan akun lain.");
        outln(&format!(
            "    Email \"{}\" sudah tersimpan sebagai akun \"{}\" (lihat `zr list`).",
            email, dup
        ));
        logging::set_exit_code(1);
        return Ok(());
    }
    let username = email.split('@').next().unwrap_or("").to_string();

    // JALUR OTOMATIS (100% request): link verifikasi dibaca LANGSUNG dari inbox
    // tmail via API — tanpa browser, tanpa paste. --auto = tanpa tanya.
    let want_auto = if auto_flag {
        String::from("y")
    } else {
        outln("  Jalur otomatis: tool membaca link verifikasi langsung dari inbox tmail via");
        outln("  request (nol browser, nol paste). Syarat: mailbox tmailgo.com + passwordnya.");
        logging::prompt("  Pakai jalur otomatis? [Y/n]: ")
    };
    if logging::yes_no(&want_auto, true) {
        let mailbox_pw = match mailbox_pw_arg {
            Some(p) => p,
            None => {
                let def = crate::cfg::cfg().account_password.clone();
                if flows::tmail_login(&email, &def).await.is_ok() {
                    def
                } else {
                    let p = logging::prompt("  Password mailbox tmail: ");
                    if p.is_empty() { def } else { p }
                }
            }
        };
        match flows::addmail_via_request(&email, &mailbox_pw, Some(&name_arg), None).await {
            Ok((_meta, zai_pw)) => {
                outln(&format!(
                    "  Password akun z.ai: {}   (catat — dipakai bila suatu saat login manual)",
                    zai_pw
                ));
                return Ok(());
            }
            Err(e) => {
                outln(&format!("  [x] Jalur otomatis gagal: {}", e));
                if auto_flag {
                    logging::set_exit_code(1);
                    return Ok(());
                }
                outln("      Melanjutkan jalur paste-link di bawah ...");
                outln("");
            }
        }
    }

    let want_resend = logging::prompt("  Kirim ulang email verifikasi sekarang? [Y/n]: ");
    if logging::yes_no(&want_resend, true) {
        outln("  Mengirim permintaan email verifikasi ...");
        let r = flows::resend_verification_email(&email, &username).await;
        if r.status == 200 && r.json.as_ref().and_then(|j| j.get("success")).and_then(|v| v.as_bool()) != Some(false) {
            outln(&format!("  [OK] Email verifikasi dikirim ke {}.", email));
        } else {
            let msg = flows::api_msg(&r);
            outln(&format!("  [!] Server: {}", msg));
            let re_pending = regex::Regex::new(r"(?i)pending").unwrap();
            if re_pending.is_match(&msg) {
                outln("      Artinya akun ini SUDAH terverifikasi — tidak butuh jalur email.");
                outln("      Pakai menu [2] (email + password, login terbantu):");
                outln("      tool membuka jendela login, Anda cukup geser captcha — verifikasi,");
                outln("      Sign in, ToS, dan Continue semuanya diklik otomatis.");
                logging::set_exit_code(1);
                return Ok(());
            }
            outln("      Tetap bisa lanjut bila Anda masih menyimpan email verifikasi (lama).");
        }
    }

    outln("");
    outln("  Buka email verifikasi dari z.ai, lalu SALIN LINK-nya (link-nya saja,");
    outln("  tidak perlu dibuka di browser), paste di sini:");
    let link_input = logging::prompt("  Link verifikasi: ");
    let parsed = flows::parse_verify_link(&link_input);
    let Some(parsed) = parsed.filter(|p| !p.token.is_empty()) else {
        outln("[x] Token/link verifikasi tidak dikenali.");
        logging::set_exit_code(1);
        return Ok(());
    };
    let v_email = if parsed.email.is_empty() { email.clone() } else { parsed.email.clone() };
    let v_username = if parsed.username.is_empty() { username.clone() } else { parsed.username.clone() };

    let password = flows::default_zai_password(None);
    outln("  Memvalidasi token verifikasi ke server ...");
    let v = flows::verify_signup_email(&parsed.token, &v_email, &v_username).await;
    if v.status != 200 || v.json.as_ref().and_then(|j| j.get("success")).and_then(|x| x.as_bool()) != Some(true) {
        outln(&format!(
            "[x] Verifikasi token gagal: {}",
            &flows::api_msg(&v).chars().take(200).collect::<String>()
        ));
        outln("    Token mungkin sudah terpakai/kedaluwarsa — minta email verifikasi baru lalu ulangi.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln("  Menyelesaikan pendaftaran (memfinalisasi akun + password baru) ...");
    let r = flows::finish_signup_with_token(&parsed.token, &v_email, &v_username, &password).await;
    let (sess_token, me_direct) = flows::extract_auth_token_and_user(&r);
    if r.status != 200 || sess_token.is_empty() {
        outln(&format!(
            "[x] Verifikasi gagal: {}",
            &flows::api_msg(&r).chars().take(200).collect::<String>()
        ));
        outln("    Pastikan link yang di-paste adalah link VERIFIKASI dari email z.ai, bukan link lain.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln("  [OK] Email terverifikasi & sesi login didapat (tanpa browser).");
    outln(&format!(
        "  Password akun ini: {}   (catat — dipakai bila suatu saat login manual)",
        password
    ));

    let me = match me_direct {
        Some(u) => Some(u),
        None => flows::chat_zai_whoami(&sess_token).await,
    };
    let Some((me, email2)) = flows::session_is_valid(&me) else {
        outln("[x] Sesi tidak valid setelah verifikasi. Coba ulangi.");
        logging::set_exit_code(1);
        return Ok(());
    };
    let name_disp = me.get("name").and_then(|v| v.as_str()).unwrap_or("");
    outln(&format!(
        "  Token valid: {}{}",
        email2,
        if name_disp.is_empty() { String::new() } else { format!(" ({})", name_disp) }
    ));

    let meta = flows::finish_token_login(Some(&sess_token), Some(&me), Some(&name_arg), None, "email-verify", None).await;
    if let Some(m) = &meta {
        if let Some(n) = m.get("name").and_then(|v| v.as_str()) {
            store::save_chat_session_token(n, &sess_token);
            if let Some(ref ck) = r.set_cookie {
                store::save_chat_session_cookie(n, ck);
            }
        }
    }
    Ok(())
}

pub async fn add_mail_send(email: &str) -> AResult<()> {
    let email = email.trim().to_string();
    if !email_valid(&email) {
        outln("    [x] Email tidak valid.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln(&format!("  Mengirim permintaan email verifikasi ke {} ...", email));
    let username = email.split('@').next().unwrap_or("").to_string();
    let r = flows::resend_verification_email(&email, &username).await;
    if r.status == 200 && r.json.as_ref().and_then(|j| j.get("success")).and_then(|v| v.as_bool()) != Some(false) {
        outln("  [OK] Email verifikasi dikirim.");
        outln("  Buka emailnya, lalu SALIN LINK verifikasinya (link-nya saja, tidak perlu dibuka).");
        return Ok(());
    }
    let msg = flows::api_msg(&r);
    outln(&format!("  [x] Server: {}", msg));
    let re_pending = regex::Regex::new(r"(?i)pending").unwrap();
    if re_pending.is_match(&msg) {
        outln("      Artinya akun ini SUDAH terverifikasi — jalur email tidak berlaku.");
        outln("      Untuk akun seperti ini: menu [2] (email + password — tool membuka");
        outln("      jendela login dan mengklik semuanya otomatis, captcha tetap Anda geser).");
    }
    logging::set_exit_code(1);
    Ok(())
}

pub async fn add_mail_finish(email: &str, name_arg: Option<&str>, auto_switch: Option<bool>, link_arg: Option<&str>) -> AResult<()> {
    let email = email.trim().to_string();
    if !email_valid(&email) {
        outln("    [x] Email tidak valid.");
        logging::set_exit_code(1);
        return Ok(());
    }
    let mut link_input = link_arg.unwrap_or("").trim().to_string();
    if link_input.is_empty() {
        outln("  Buka email verifikasi dari z.ai, lalu SALIN LINK-nya (tidak perlu dibuka di browser).");
        link_input = logging::prompt("  Paste link verifikasi di sini: ");
    }
    let parsed = flows::parse_verify_link(&link_input);
    let Some(parsed) = parsed.filter(|p| !p.token.is_empty()) else {
        outln("[x] Token/link verifikasi tidak dikenali.");
        logging::set_exit_code(1);
        return Ok(());
    };
    let v_email = if parsed.email.is_empty() { email.clone() } else { parsed.email.clone() };
    let v_username = if parsed.username.is_empty() {
        email.split('@').next().unwrap_or("").to_string()
    } else {
        parsed.username.clone()
    };

    let password = flows::default_zai_password(None);
    outln("  Memvalidasi token verifikasi ke server ...");
    let v = flows::verify_signup_email(&parsed.token, &v_email, &v_username).await;
    if v.status != 200 || v.json.as_ref().and_then(|j| j.get("success")).and_then(|x| x.as_bool()) != Some(true) {
        outln(&format!(
            "[x] Verifikasi token gagal: {}",
            &flows::api_msg(&v).chars().take(200).collect::<String>()
        ));
        outln("    Token mungkin sudah terpakai/kedaluwarsa — minta email verifikasi baru lalu ulangi.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln("  Menyelesaikan pendaftaran (memfinalisasi akun + password baru) ...");
    let r = flows::finish_signup_with_token(&parsed.token, &v_email, &v_username, &password).await;
    let (sess_token, me_direct) = flows::extract_auth_token_and_user(&r);
    if r.status != 200 || sess_token.is_empty() {
        outln(&format!(
            "[x] Verifikasi gagal: {}",
            &flows::api_msg(&r).chars().take(200).collect::<String>()
        ));
        outln("    Pastikan yang di-paste adalah link VERIFIKASI dari email z.ai.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln("  [OK] Email terverifikasi & sesi login didapat (tanpa browser).");
    outln(&format!(
        "  Password akun ini: {}   (catat — dipakai bila suatu saat login manual)",
        password
    ));

    let me = match me_direct {
        Some(u) => Some(u),
        None => flows::chat_zai_whoami(&sess_token).await,
    };
    let Some((me, email2)) = flows::session_is_valid(&me) else {
        outln("[x] Sesi tidak valid setelah verifikasi. Coba ulangi.");
        logging::set_exit_code(1);
        return Ok(());
    };
    let name_disp = me.get("name").and_then(|v| v.as_str()).unwrap_or("");
    outln(&format!(
        "  Token valid: {}{}",
        email2,
        if name_disp.is_empty() { String::new() } else { format!(" ({})", name_disp) }
    ));

    let meta = flows::finish_token_login(Some(&sess_token), Some(&me), name_arg, auto_switch, "email-verify", None).await;
    if let Some(m) = &meta {
        if let Some(n) = m.get("name").and_then(|v| v.as_str()) {
            store::save_chat_session_token(n, &sess_token);
            if let Some(ref ck) = r.set_cookie {
                store::save_chat_session_cookie(n, ck);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// refresh — pemulihan sesi tanpa browser (zr refresh [nomor|nama] [--semua])
// ---------------------------------------------------------------------------

/// Pulihkan SATU akun, cetak langkahnya, dan tawarkan switch bila akun aktif.
async fn refresh_one(name: &str) -> AResult<()> {
    outln(&format!("  Memeriksa & memulihkan sesi \"{}\" (tanpa browser) ...", name));
    match flows::refresh_account_session(name).await {
        Ok(flows::RefreshOutcome::Healthy) => {
            outln(&format!(
                "  [-] \"{}\" masih sehat — token diterima server, tidak ada yang perlu dipulihkan.",
                name
            ));
        }
        Ok(flows::RefreshOutcome::Refreshed) => {
            outln(&format!(
                "  [OK] Sesi \"{}\" dipulihkan — snapshot credentials diperbarui dengan token baru dari server.",
                name
            ));
            let active = store::detect_active_account().map(|(n, _)| n);
            if active.as_deref() == Some(name) {
                let y = logging::prompt("  Akun ini SEDANG AKTIF — tulis token barunya ke ZCode (ganti + restart)? [Y/n]: ");
                if logging::yes_no(&y, true) {
                    if let Err(e) = crate::zproc::perform_switch(name, crate::zproc::SwitchMode::Restart, true).await {
                        outln(&format!(
                            "  [x] Ganti akun gagal: {} (snapshot tetap pulih — coba: zr switch {})",
                            e.msg, name
                        ));
                        logging::set_exit_code(1);
                    }
                } else {
                    outln("  [i] Jalankan menu [1] / zr switch saat ZCode perlu memakai token barunya.");
                }
            }
        }
        Err(e) => {
            outln(&format!("  [x] Pemulihan gagal: {}", e));
            logging::set_exit_code(1);
        }
    }
    Ok(())
}

/// zr refresh [nomor|nama] [--semua] — pulihkan sesi akun tanpa browser.
pub async fn cmd_refresh(args: &[String]) -> AResult<()> {
    let names = store::list_account_names();
    if names.is_empty() {
        outln("Belum ada akun tersimpan. Tambah dulu lewat menu [2]/[4] atau: zr capture");
        logging::set_exit_code(1);
        return Ok(());
    }
    if args.iter().any(|a| a == "--semua" || a == "--all") {
        outln(&format!("  Memeriksa & memulihkan {} akun (yang sehat dilewati) ...", names.len()));
        let mut ok = 0usize;
        let mut sehat = 0usize;
        let mut lewati = 0usize;
        let mut gagal = 0usize;
        for n in &names {
            match flows::refresh_account_session(n).await {
                Ok(flows::RefreshOutcome::Healthy) => {
                    sehat += 1; // senyap: akun sehat tidak butuh kabar
                }
                Ok(flows::RefreshOutcome::Refreshed) => {
                    outln(&format!("  [OK] {} pulih.", n));
                    ok += 1;
                }
                Err(e) => {
                    if e.contains("tidak punya token sesi") {
                        outln(&format!("  [-] {}: {}", n, e));
                        lewati += 1;
                    } else {
                        outln(&format!("  [x] {}: {}", n, e));
                        gagal += 1;
                    }
                }
            }
        }
        outln("");
        outln(&format!(
            "  Selesai: {} pulih, {} masih sehat (dilewati), {} tanpa bahan pemulihan, {} gagal.",
            ok, sehat, lewati, gagal
        ));
        return Ok(());
    }
    let target = args.iter().find(|a| !a.starts_with("--")).cloned();
    let name = match &target {
        Some(t) => match store::resolve_account_name(t, &names) {
            Some(n) => n,
            None => {
                outln(&format!("[x] Akun \"{}\" tidak ditemukan. Gunakan: zr refresh <nomor|nama>", t));
                store::print_account_list(&names);
                logging::set_exit_code(1);
                return Ok(());
            }
        },
        None => match store::detect_active_account().map(|(n, _)| n) {
            Some(n) => n,
            None => {
                store::print_account_list(&names);
                let pick = logging::prompt("Pulihkan akun nomor (Enter = batal): ").trim().to_string();
                if pick.is_empty() {
                    return Ok(());
                }
                match store::resolve_account_name(&pick, &names) {
                    Some(n) => n,
                    None => {
                        outln("[x] Pilihan tidak dikenali.");
                        logging::set_exit_code(1);
                        return Ok(());
                    }
                }
            }
        },
    };
    refresh_one(&name).await
}
