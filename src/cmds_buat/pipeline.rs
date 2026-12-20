// cmds_buat/pipeline.rs — Fase signup paralel, verifikasi email, finalisasi & cek Start Plan
use super::*;

/// Gerbang anti-burst ringan (150ms) antar panggilan POST /api/v1/auths/signup
/// ketika beberapa jendela captcha diselesaikan hampir bersamaan pada IP yang sama.
pub(super) async fn signup_stagger_gate() {
    static GATE: std::sync::OnceLock<tokio::sync::Mutex<i64>> = std::sync::OnceLock::new();
    let m = GATE.get_or_init(|| tokio::sync::Mutex::new(0));
    let mut last = m.lock().await;
    let now = logging::now_ms();
    let diff = now - *last;
    if diff < 150 {
        zproc::sleep_ms((150 - diff) as u64).await;
    }
    *last = logging::now_ms();
}

/// FASE 1 — buat mailbox (domain sendiri IMAP atau tmailgo.com) BERSAMAAN (paralel)
/// dengan pembukaan kotak verifikasi captcha ringkas, kirim POST /api/v1/auths/signup
/// via request, dan pantau inbox sampai link verifikasi ketemu. Return None bila gagal.
pub(super) async fn signup_phase(f: &BuatFlags, _seq: usize, tag: &str, mut dev: crate::device::DeviceProfile) -> Option<SignupWork> {
    let mail_pw_default = f
        .password
        .clone()
        .unwrap_or_else(|| cfg::cfg().account_password.clone());
    let proxy_init = logging::get_active_proxy();
    let win_title = String::from("Buat Akun Baru");

    if is_create_cancelled() {
        return None;
    }

    // Buka jendela captcha SEKARANG (0ms) lalu siapkan mailbox selagi pengguna
    // melihat/menggeser jendela captcha.
    let mut cap_session = if f.manual {
        None
    } else {
        net::warm_signup_routes(flows::fallback_proxy_candidates(&proxy_init));
        crate::cmds_klaim::captcha_window::Session::open_chat_auth("", &win_title, &proxy_init)
    };

    let cancel_notify = create_cancel_notify();
    let is_fatal_domain_err = |e: &str| {
        e.starts_with("ALL_DOMAINS_BLOCKED:") || e.starts_with("CUSTOM_CONFIG_ERROR:")
    };
    let mailbox_res = {
        let mut res = tokio::select! {
            _ = cancel_notify.notified() => Err(String::from("Dibatalkan.")),
            r = flows::create_signup_mailbox(&mail_pw_default) => r,
        };
        let mut mail_try = 1u8;
        while let Err(ref err_s) = res {
            if is_fatal_domain_err(err_s) || mail_try >= 6 {
                break;
            }
            if is_create_cancelled() {
                break;
            }
            if cap_session.as_mut().map(|s| s.is_window_gone()).unwrap_or(false) {
                USER_CLOSED_WINDOW.store(true, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            mail_try += 1;
            if mail_try == 4 && !logging::get_active_proxy().is_empty() {
                outln(&format!(
                    "  {}[i] tmailgo.com terus gagal lewat proxy — coba sekali lewat jaringan langsung ...",
                    tag
                ));
                let proxy_tadi = logging::get_active_proxy();
                logging::set_active_proxy("");
                res = tokio::select! {
                    _ = cancel_notify.notified() => Err(String::from("Dibatalkan.")),
                    r = flows::create_signup_mailbox(&mail_pw_default) => r,
                };
                logging::set_active_proxy(&proxy_tadi);
                if res.is_ok() {
                    break;
                }
            }
            outln(&format!(
                "  {}[i] Sumber email belum menjawab — ulangi pembuatan mailbox ({}/6) ...",
                tag, mail_try
            ));
            tokio::select! {
                _ = cancel_notify.notified() => break,
                _ = tokio::time::sleep(std::time::Duration::from_millis(3000)) => {}
            }
            if is_create_cancelled()
                || cap_session.as_mut().map(|s| s.is_window_gone()).unwrap_or(false)
            {
                break;
            }
            res = tokio::select! {
                _ = cancel_notify.notified() => Err(String::from("Dibatalkan.")),
                r = flows::create_signup_mailbox(&mail_pw_default) => r,
            };
        }
        if !is_create_cancelled() {
            if let Ok(m) = &res {
                match m.source {
                    flows::MailSource::CustomImap => {
                        outln(&format!(
                            "  {}[OK] Email siap (Domain Sendiri · IMAP):\n        {:<9}: {}",
                            tag, "Email", m.email
                        ));
                    }
                    flows::MailSource::CustomWorker => {
                        outln(&format!(
                            "  {}[OK] Email siap (Domain Sendiri · Server Tmail):\n        {:<9}: {}\n        {:<9}: {}",
                            tag, "Email", m.email, "Password", m.password
                        ));
                    }
                    flows::MailSource::Tmailgo => {
                        outln(&format!(
                            "  {}[OK] Email acak siap:\n        {:<9}: {}\n        {:<9}: {}",
                            tag, "Email", m.email, "Password", m.password
                        ));
                    }
                }
            }
        }
        res
    };

    if is_create_cancelled() {
        return None;
    }

    let mailbox = match mailbox_res {
        Ok(m) => m,
        Err(e) => {
            if cap_session.as_ref().map(|s| s.was_closed_by_user()).unwrap_or(false) {
                outln(&format!("  {}[i] Kotak captcha ditutup — pembuatan akun ini dibatalkan.", tag));
                return None;
            }
            if let Some(msg) = e
                .strip_prefix("ALL_DOMAINS_BLOCKED:")
                .or_else(|| e.strip_prefix("CUSTOM_CONFIG_ERROR:"))
            {
                outln(&format!("  {}[!] {}", tag, msg.trim()));
                return None;
            }
            outln(&format!("  {}[x] {}", tag, e));
            outln("      Pembuatan akun dihentikan karena sumber email tidak terjangkau.");
            outln("      Coba jalankan ulang, gunakan domain sendiri, atau periksa jaringan.");
            return None;
        }
    };
    let mut email = mailbox.email.clone();
    let mut mail_pw = mailbox.password.clone();
    let mut mail_token = mailbox.token;
    let mut mail_source = mailbox.source;
    let mut username = email.split('@').next().unwrap_or("").to_string();
    if let Some(s) = &cap_session {
        s.set_label(&email);
    }

    if let Some(dup) = store::find_saved_by_email(&email) {
        outln(&format!(
            "  {}[x] Email kebetulan sudah tersimpan sebagai \"{}\" — jalankan ulang.",
            tag, dup
        ));
        return None;
    }

    // Password akun z.ai wajib kuat (huruf besar+kecil+angka+simbol, mis. accountPassword
    // di config.json "Subang22*Subang22*") agar tidak ditolak PASSWORD_TOO_WEAK oleh chat.z.ai.
    let mut zai_password = flows::default_zai_password(f.password.as_deref());
    crate::device::set_active(Some(dev.clone()));

    let mut said_submit = false;
    let mut said_sent = false;
    if f.manual {
        outln("  [!] Mode manual — daftarkan sendiri di browser Anda:");
        outln("        buka https://chat.z.ai/auth?action=signup");
        outln(&format!("        Full Name : {}", username));
        outln(&format!("        Email     : {}", email));
        outln(&format!("        Password  : {}", zai_password));
        outln("        geser captcha, klik Create Account. Tool terus memantau inbox ...");
    } else {
        let mut rate_waits = 0u32;
        let mut reload_count = 0u32;
        let mut domain_switches = 0u32;
        loop {
            if is_create_cancelled() {
                return None;
            }
            if cap_session.is_none() {
                let proxy_now = logging::get_active_proxy();
                net::warm_signup_routes(flows::fallback_proxy_candidates(&proxy_now));
                cap_session = crate::cmds_klaim::captcha_window::Session::open_chat_auth(
                    &email,
                    &win_title,
                    &proxy_now,
                );
            }
            let Some(sess) = cap_session.as_mut() else {
                outln(&format!("  {}[x] Gagal menyiapkan sesi captcha lokal.", tag));
                return None;
            };
            let Some((cap_param, v_tx)) = sess.next_param(180_000).await else {
                if is_create_cancelled() {
                    return None;
                }
                if sess.was_closed_by_user() || crate::cmds_klaim::captcha_window::last_closed_by_user() {
                    outln(&format!("  {}[i] Kotak captcha ditutup — pembuatan akun ini dibatalkan.", tag));
                    USER_CLOSED_WINDOW.store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    outln(&format!("  {}[x] Captcha tidak diselesaikan (batas waktu habis).", tag));
                }
                return None;
            };
            // Captcha selesai -> langsung tutup jendela browser seketika (tidak
            // menahan jendela selama signup_stagger_gate / POST signup_with_captcha).
            // Bila server menolak & perlu captcha ulang, loop otomatis membuka sesi baru.
            let _ = v_tx.send(true);
            drop(cap_session.take());

            // Bila jendela paralel lain baru saja mendeteksi domain ini diblokir
            // z.ai (jeda 1 minggu), WAJIB tukar mailbox ke domain aktif SEBELUM
            // mengirim cap_param — jangan pernah kirim ulang domain yang sudah diblokir!
            let cur_dom = email.split('@').nth(1).unwrap_or("").to_string();
            if !cur_dom.is_empty() && is_mail_domain_blocked(&cur_dom).is_some() {
                match flows::create_signup_mailbox(&mail_pw).await {
                    Ok(mb) => {
                        email = mb.email;
                        mail_pw = mb.password;
                        mail_token = mb.token;
                        mail_source = mb.source;
                        username = email.split('@').next().unwrap_or("").to_string();
                        outln(&format!(
                            "  {}[i] Domain \"{}\" sedang jeda blokir 1 minggu — otomatis ganti email ke: {}",
                            tag, cur_dom, email
                        ));
                    }
                    Err(e2) => {
                        let clean = e2
                            .strip_prefix("ALL_DOMAINS_BLOCKED:")
                            .or_else(|| e2.strip_prefix("CUSTOM_CONFIG_ERROR:"))
                            .unwrap_or(&e2)
                            .trim();
                        outln(&format!("  {}[!] {}", tag, clean));
                        return None;
                    }
                }
            }

            said_submit = true;
            signup_stagger_gate().await;
            let up = flows::signup_with_captcha(&username, &email, &zai_password, &cap_param).await;
            let ok = up.status == 200
                && up
                    .json
                    .as_ref()
                    .and_then(|j| j.get("success"))
                    .and_then(|v| v.as_bool())
                    == Some(true);
            if ok {
                said_sent = true;
                break;
            }
            let err = flows::api_msg(&up);
            outln(&format!("  {}[!] Server: {}", tag, err));

            // z.ai memblokir domain email ("EMAIL_DOMAIN_BLOCKED" / "This email domain is not
            // supported") -> catat jeda blokir 1 MINGGU PENUH, JANGAN ulangi domain ini,
            // lalu otomatis ganti ke domain aktif lain.
            let re_domain_blocked = regex::Regex::new(
                r"(?i)domain_blocked|email_domain|not supported|permanent email|disposable|blocked domain|domain is blocked|unsupported.*domain",
            )
            .unwrap();
            let re_email_taken =
                regex::Regex::new(r"(?i)already registered|already exists|invalid email").unwrap();
            if re_domain_blocked.is_match(&err) {
                domain_switches += 1;
                let domain_lama = email.split('@').nth(1).unwrap_or("").to_string();
                remember_blocked_mail_domain(&domain_lama);
                if domain_switches > 15 {
                    outln("  [!] Terlalu banyak domain ditolak z.ai dalam satu sesi — dihentikan.");
                    return None;
                }
                outln(&format!(
                    "  {}    Domain \"{}\" diblokir — dijeda otomatis 1 minggu, ganti ke domain aktif lain ({}/15) ...",
                    tag, domain_lama, domain_switches
                ));
                match flows::create_signup_mailbox(&mail_pw).await {
                    Ok(mb) => {
                        email = mb.email;
                        mail_pw = mb.password;
                        mail_token = mb.token;
                        mail_source = mb.source;
                        username = email.split('@').next().unwrap_or("").to_string();
                        match mail_source {
                            flows::MailSource::CustomImap => {
                                outln(&format!("  {}    Email baru : {} (Domain Sendiri · IMAP)", tag, email));
                            }
                            flows::MailSource::CustomWorker => {
                                outln(&format!(
                                    "  {}    Email baru : {} (Domain Sendiri · Server Tmail)\n        Password   : {}",
                                    tag, email, mail_pw
                                ));
                            }
                            flows::MailSource::Tmailgo => {
                                outln(&format!(
                                    "  {}    Email baru : {}\n        Password   : {}",
                                    tag, email, mail_pw
                                ));
                            }
                        }
                        continue;
                    }
                    Err(e2) => {
                        let clean = e2
                            .strip_prefix("ALL_DOMAINS_BLOCKED:")
                            .or_else(|| e2.strip_prefix("CUSTOM_CONFIG_ERROR:"))
                            .unwrap_or(&e2)
                            .trim();
                        outln(&format!("  {}[!] {}", tag, clean));
                        return None;
                    }
                }
            }
            if re_email_taken.is_match(&err) {
                domain_switches += 1;
                if domain_switches > 15 {
                    return None;
                }
                outln(&format!(
                    "  {}    Alamat email tidak bisa dipakai — membuat alamat email baru ({}/15) ...",
                    tag, domain_switches
                ));
                match flows::create_signup_mailbox(&mail_pw).await {
                    Ok(mb) => {
                        email = mb.email;
                        mail_pw = mb.password;
                        mail_token = mb.token;
                        mail_source = mb.source;
                        username = email.split('@').next().unwrap_or("").to_string();
                        outln(&format!("  {}    Email baru : {}", tag, email));
                        continue;
                    }
                    Err(e2) => {
                        let clean = e2
                            .strip_prefix("ALL_DOMAINS_BLOCKED:")
                            .or_else(|| e2.strip_prefix("CUSTOM_CONFIG_ERROR:"))
                            .unwrap_or(&e2)
                            .trim();
                        outln(&format!("  {}[!] {}", tag, clean));
                        return None;
                    }
                }
            }

            let re_rate = regex::Regex::new(r"(?i)too many|rate").unwrap();
            if re_rate.is_match(&err) {
                rate_waits += 1;
                let cur_p = logging::get_active_proxy();
                let pool: Vec<String> = crate::cmds_proxy::load_pool()
                    .into_iter()
                    .filter(|p| !p.contains("38.154.185.97") && p != &cur_p)
                    .collect();
                if let Some(next_p) = crate::cmds_proxy::pick_ready_from(&pool, &[])
                    .or_else(|| pool.get((rate_waits as usize).saturating_sub(1) % pool.len().max(1)).cloned())
                {
                    logging::set_active_proxy(&next_p);
                    dev = crate::device::DeviceProfile::generate();
                    crate::device::set_active(Some(dev.clone()));
                    outln("      IP terkena batas rate — otomatis mengalihkan jalur & membuka captcha ulang ...");
                    continue;
                }
                if rate_waits > 4 {
                    outln("      Server masih menolak setelah beberapa jendela cooldown — IP jaringan ini");
                    outln("      kemungkinan panas: ganti IP lagi (mode pesawat) atau pakai proxy");
                    outln("      (menu [6]), lalu ulangi.");
                    return None;
                }
                let re_sec = regex::Regex::new(r"(?i)(\d+)\s*second").unwrap();
                let sec = re_sec
                    .captures(&err)
                    .and_then(|c| c[1].parse::<i64>().ok())
                    .unwrap_or(60)
                    .clamp(5, 120);
                outln(&format!(
                    "      Server minta jeda {} dtk — menunggu lalu membuka captcha ulang (jeda ke-{}) ...",
                    sec, rate_waits
                ));
                tokio::select! {
                    _ = cancel_notify.notified() => return None,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(sec as u64)) => {}
                }
                if is_create_cancelled() {
                    return None;
                }
                continue;
            }

            let re_pw = regex::Regex::new(r"(?i)password").unwrap();
            let pw_rejected = re_pw.is_match(&err);
            if pw_rejected {
                zai_password = flows::random_strong_password();
            }

            let re_cap = regex::Regex::new(r"(?i)captcha").unwrap();
            if reload_count < 5 {
                reload_count += 1;
                net::reset_network_state();
                let cur_p = logging::get_active_proxy();
                let pool: Vec<String> = crate::cmds_proxy::load_pool()
                    .into_iter()
                    .filter(|p| !p.contains("38.154.185.97") && p != &cur_p)
                    .collect();
                if let Some(next_p) = crate::cmds_proxy::pick_ready_from(&pool, &[])
                    .or_else(|| pool.get((reload_count as usize).saturating_sub(1) % pool.len().max(1)).cloned())
                {
                    logging::set_active_proxy(&next_p);
                }
                if re_cap.is_match(&err) {
                    outln(&format!(
                        "  {}    Captcha ditolak server — membuka captcha ulang ({}/5) ...",
                        tag, reload_count
                    ));
                } else if pw_rejected {
                    outln(&format!(
                        "  {}    Password ditolak server — ganti ke password acak kuat & buka captcha ulang ({}/5) ...",
                        tag, reload_count
                    ));
                } else {
                    dev = crate::device::DeviceProfile::generate();
                    crate::device::set_active(Some(dev.clone()));
                    if email.to_lowercase().ends_with("@yaho.pk") || reload_count >= 2 {
                        if let Ok(mb) = flows::create_signup_mailbox(&mail_pw).await {
                            email = mb.email;
                            mail_pw = mb.password;
                            mail_token = mb.token;
                            mail_source = mb.source;
                            username = email.split('@').next().unwrap_or("").to_string();
                            outln(&format!("  {}    Email baru : {}", tag, email));
                        }
                    }
                    outln(&format!(
                        "  {}    Menyegarkan koneksi & membuka captcha ulang ({}/5) ...",
                        tag, reload_count
                    ));
                }
                continue;
            }

            return None;
        }
    }

    // pantau inbox sampai link verifikasi ketemu (100% via API) SEMBARI
    // menyiapkan flow OAuth CLI (zcode.z.ai/api/v1/oauth/cli/init) di latar
    // agar saat email tiba, init_cli_flow sudah siap 0ms di RAM.
    let dev_init = dev.clone();
    let pre_init_task = tokio::spawn(async move {
        crate::device::scope_device(Some(dev_init), async move {
            flows::init_cli_flow().await.ok()
        })
        .await
    });
    let wait_ms = if f.timeout_sec > 0 { f.timeout_sec * 1000 } else { 360 * 1000 };
    let t0 = logging::now_ms();
    let mut found: Option<(String, String)> = None;
    let mut resend_count = 0u32;
    let mut last_mail_poll: i64 = 0;
    let mut last_beat: i64 = 0;
    let mail_slot: std::sync::Arc<std::sync::Mutex<Option<(String, String)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let mail_notify = std::sync::Arc::new(tokio::sync::Notify::new());
    let mail_inflight = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancel_notify = create_cancel_notify();
    loop {
        if is_create_cancelled() {
            return None;
        }
        if logging::now_ms() - t0 >= wait_ms as i64 {
            break;
        }
        if let Some(f) = mail_slot.lock().unwrap().take() {
            found = Some(f);
            break;
        }
        let elapsed = logging::now_ms() - t0;
        let is_custom_imap = matches!(mail_source, flows::MailSource::CustomImap);
        let is_custom_worker = matches!(mail_source, flows::MailSource::CustomWorker);
        let jeda_mail: i64 = if is_custom_imap {
            if said_submit { 2_500 } else { 5_000 }
        } else if is_custom_worker {
            // Worker v3 memakai Durable Object long-poll PUSH (/api/emails/wait?wait=22):
            // 0ms jeda awal + langsung tersambung & terbangun <150ms saat email tiba di Cloudflare!
            if said_submit { 150 } else { 4_000 }
        } else if said_submit {
            if elapsed < 80 { 80 } else { 120 }
        } else {
            5000
        };
        let inflight = mail_inflight.load(std::sync::atomic::Ordering::Relaxed);
        let ready_first_poll = !is_custom_imap || elapsed >= 3_000;
        let can_poll = if is_custom_imap {
            ready_first_poll && inflight == 0
        } else if is_custom_worker {
            inflight == 0
        } else {
            inflight == 0 || (inflight == 1 && logging::now_ms() - last_mail_poll >= 320)
        };
        if logging::now_ms() - last_mail_poll >= jeda_mail && can_poll {
            last_mail_poll = logging::now_ms();
            mail_inflight.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let email2 = email.clone();
            let tok2 = mail_token.clone();
            let slot2 = mail_slot.clone();
            let notify2 = mail_notify.clone();
            let inflight2 = mail_inflight.clone();
            tokio::spawn(async move {
                let hit = if matches!(mail_source, flows::MailSource::CustomWorker) {
                    flows::wait_verify_links_custom_worker(&email2, &tok2, 22, &[])
                        .await
                        .into_iter()
                        .next()
                } else {
                    flows::check_verify_once(mail_source, &email2, &tok2).await
                };
                if let Some(f) = hit {
                    let mut g = slot2.lock().unwrap();
                    if g.is_none() {
                        *g = Some(f);
                        notify2.notify_one();
                    }
                }
                inflight2.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            });
        }
        if said_submit {
            if last_beat == 0 {
                last_beat = logging::now_ms();
            } else if logging::now_ms() - last_beat >= 10_000 {
                last_beat = logging::now_ms();
                outln(&format!(
                    "  {}[i] Menunggu email verifikasi ... ({} dtk)",
                    tag,
                    (logging::now_ms() - t0) / 1000
                ));
            }
        }
        let resend_threshold = if is_custom_imap {
            // SMTP IMAP tradisional umumnya tiba 8–16 dtk;
            // jangan resend terlalu cepat karena mematikan token email pertama.
            match resend_count {
                0 => 26_000,
                1 => 55_000,
                _ => 95_000,
            }
        } else if is_custom_worker {
            // Pengukuran nyata SMTP Z.ai -> Cloudflare Email Routing tiba dalam 16–22 dtk:
            // JANGAN kirim ulang di 14 dtk karena justru mematikan token email #1 sebelum tiba!
            match resend_count {
                0 => 32_000,
                1 => 65_000,
                _ => 100_000,
            }
        } else {
            match resend_count {
                0 => 6_500,
                1 => 22_000,
                _ => 50_000,
            }
        };
        if said_sent && resend_count < 3 && logging::now_ms() - t0 > resend_threshold {
            resend_count += 1;
            let email2 = email.clone();
            let username2 = username.clone();
            let dev_resend = dev.clone();
            tokio::spawn(async move {
                crate::device::scope_device(Some(dev_resend), async move {
                    let _ = flows::resend_verification_email(&email2, &username2).await;
                })
                .await;
            });
        }
        tokio::select! {
            _ = mail_notify.notified() => {}
            _ = cancel_notify.notified() => return None,
            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
        }
    }
    let pre_init = if pre_init_task.is_finished() {
        pre_init_task.await.ok().flatten()
    } else {
        None
    };
    let Some((link, _subject)) = found else {
        outln(&format!("  {}[x] Email verifikasi tidak kunjung datang.", tag));
        if said_submit {
            outln("      Form sign up sudah terkirim tanpa pesan error — kemungkinan server");
            outln("      MENGGUGURKAN diam-diam: IP/device masih dianggap panas, atau domain");
            outln("      email sementara sedang difilter. Ulangi lewat proxy berbeda.");
        }
        match mail_source {
            flows::MailSource::CustomImap => {
                let imap_u = crate::custom_mail::load_config().imap_user;
                outln(&format!(
                    "    Periksa inbox catch-all IMAP ({}) termasuk folder Spam, lalu pastikan MX domain sudah aktif.",
                    imap_u
                ));
            }
            flows::MailSource::CustomWorker => {
                let wu = crate::custom_mail::load_config().worker_url;
                outln(&format!(
                    "    Periksa Cloudflare Email Routing Catch-All → Worker ({}) & pastikan MX domain menunjuk ke Cloudflare.",
                    wu
                ));
            }
            flows::MailSource::Tmailgo => {
                outln(&format!(
                    "    Inbox bisa dibuka manual di tmailgo.com — login: {} / {}",
                    email, mail_pw
                ));
            }
        }
        outln("    Daftarkan email itu manual di chat.z.ai/auth?action=signup (captcha),");
        outln(&format!(
            "    lalu selesaikan dengan: zr addmail --finish {} --link <link verifikasi>",
            email
        ));
        logging::set_exit_code(1);
        return None;
    };
    Some(SignupWork { email, mail_pw, mail_token, mail_source, zai_password, dev, link, pre_init })
}

/// FASE 2 — finalisasi via API (cepat, berurutan): verifikasi token, buat
/// password, validasi sesi (profil dipakai langsung dari respons finalisasi —
/// hemat satu roundtrip whoami), lalu simpan akun.
///
/// Token verifikasi bisa MATI: begitu resend_email dipicu, z.ai mengganti
/// token verifikasinya, dan email PERTAMA (token lama) sering baru muncul di
/// inbox SESUDAH resend — sedangkan email hasil resend (token baru) datang
/// belakangan. Karena itu finalisasi mencoba tiap token yang ada di inbox, dan
/// bila semua token yang diketahui ditolak ("invalid verification token"),
/// inbox terus dipantau sampai email baru masuk atau batas waktu habis.
pub(super) async fn finalize_phase(f: &BuatFlags, w: SignupWork, auto_switch: bool, tag: &str) -> Option<BuatResult> {
    let email = w.email.clone();
    let mail_pw = w.mail_pw;
    let mut zai_password = if !w.zai_password.is_empty() {
        w.zai_password
    } else {
        flows::default_zai_password(f.password.as_deref())
    };
    crate::device::set_active(Some(w.dev.clone()));
    let re_dead = regex::Regex::new(r"(?i)invalid|expired|kedaluwarsa|kadaluwarsa").unwrap();

    let mut tried: Vec<String> = Vec::new();
    let mut candidates: Vec<String> = vec![w.link.clone()];
    let poll_until = logging::now_ms() + 240_000;
    let mut last_beat = logging::now_ms();
    let mut ok: Option<(String, Option<Value>, Option<String>)> = None; // (token sesi, profil user, cookie refresh)
    let mut pre_init: Option<flows::CliFlowInit> = w.pre_init;
    'outer: loop {
        if is_create_cancelled() {
            break;
        }
        let Some(link) = candidates.pop() else {
            if is_create_cancelled() {
                break;
            }
            // semua token di tangan sudah dicoba — pantau inbox untuk email baru
            if logging::now_ms() >= poll_until {
                outln(&format!(
                    "  {}[x] Tidak ada token verifikasi lain yang bisa dicoba (batas waktu).",
                    tag
                ));
                outln(&format!(
                    "    Buka tmailgo.com manual (login: {} / {}) — salin link verifikasi TERBARU,",
                    email, mail_pw
                ));
                outln(&format!(
                    "    lalu selesaikan dengan: zr addmail --finish {} --link <link verifikasi>",
                    email
                ));
                break;
            }
            if logging::now_ms() - last_beat >= 30_000 {
                last_beat = logging::now_ms();
                outln(&format!(
                    "  {}[i] token lama ditolak — memantau inbox untuk email verifikasi baru (sisa {} dtk) ...",
                    tag,
                    (poll_until - logging::now_ms()) / 1000
                ));
            }
            let fresh_links = if matches!(w.mail_source, flows::MailSource::CustomWorker) {
                flows::wait_verify_links_custom_worker(&email, &w.mail_token, 18, &tried).await
            } else {
                zproc::sleep_ms(match w.mail_source {
                    flows::MailSource::CustomImap => 2_000,
                    flows::MailSource::CustomWorker => 450,
                    flows::MailSource::Tmailgo => 350,
                })
                .await;
                flows::list_verify_links(w.mail_source, &email, &w.mail_token).await
            };
            for (l, _subj) in fresh_links.into_iter().rev() {
                let tok = flows::parse_verify_link(&l).map(|p| p.token).unwrap_or_default();
                if !tok.is_empty() && !tried.contains(&tok) {
                    candidates.push(l);
                }
            }
            continue;
        };
        let Some(parsed) = flows::parse_verify_link(&link).filter(|p| !p.token.is_empty()) else {
            outln(&format!("  {}[x] Link verifikasi tidak bisa dibaca dari email.", tag));
            break;
        };
        tried.push(parsed.token.clone());
        let v_email = if parsed.email.is_empty() { email.clone() } else { parsed.email.clone() };
        let v_username = if parsed.username.is_empty() {
            email.split('@').next().unwrap_or("").to_string()
        } else {
            parsed.username.clone()
        };
        let need_init = pre_init.is_none();
        let (v, init_opt) = tokio::join!(
            flows::verify_signup_email(&parsed.token, &v_email, &v_username),
            async {
                if need_init {
                    flows::init_cli_flow().await.ok()
                } else {
                    None
                }
            }
        );
        if init_opt.is_some() {
            pre_init = init_opt;
        }
        if v.status != 200 || v.json.as_ref().and_then(|j| j.get("success")).and_then(|x| x.as_bool()) != Some(true) {
            let msg = flows::api_msg(&v);
            if re_dead.is_match(&msg) {
                // normal setelah resend: email pertama membawa token lama yang
                // sudah digantikan server — lanjut ke email berikutnya
                outln(&format!(
                    "  {}[i] Email verifikasi pertama membawa token lama (sudah digantikan kirim ulang) — lanjut ke email verifikasi berikutnya ...",
                    tag
                ));
                continue; // token lama (sudah digantikan resend) — coba kandidat berikutnya
            }
            if v.status == 0 && logging::now_ms() < poll_until {
                // Jaringan ke chat.z.ai memang mati (bukan token ditolak):
                // antrekan token yang sama lagi — percobaan internal sudah
                // dijalankan flows, dan loop ini memantau sampai batas waktu,
                // jadi begitu jalur pulih finalisasi berjalan sendiri tanpa
                // membuang akun yang sebenarnya sudah terverifikasi server.
                outln(&format!(
                    "  {}[i] Jaringan ke chat.z.ai belum stabil ({}). Diulang otomatis ...",
                    tag,
                    msg.chars().take(120).collect::<String>()
                ));
                candidates.push(link);
                zproc::sleep_ms(4000).await;
                continue;
            }
            outln(&format!(
                "  {}[x] Verifikasi token gagal: {}",
                tag,
                msg.chars().take(200).collect::<String>()
            ));
            break;
        }
        let mut token_dead = false;
        for attempt in 0..2 {
            let pw = if attempt == 0 { zai_password.clone() } else { flows::random_strong_password() };
            let r = flows::finish_signup_with_token(&parsed.token, &v_email, &v_username, &pw).await;
            let (tok, me_direct) = flows::extract_auth_token_and_user(&r);
            if r.status == 200 && !tok.is_empty() {
                if attempt > 0 {
                    zai_password = pw;
                    outln(&format!(
                        "  {}[i] Password akun: {} (server menolak pola email — dipakai yang acak ini)",
                        tag, zai_password
                    ));
                }
                ok = Some((tok, me_direct, r.set_cookie));
                break 'outer;
            }
            let msg = flows::api_msg(&r);
            let re_pw = regex::Regex::new(r"(?i)password").unwrap();
            if attempt == 0 && re_pw.is_match(&msg) {
                outln("  [i] Server menolak password sama dengan email — mencoba password acak kuat ...");
                continue;
            }
            if re_dead.is_match(&msg) {
                outln(&format!(
                    "  {}[i] Token lama terdeteksi saat finalisasi — lanjut ke email verifikasi berikutnya ...",
                    tag
                ));
                token_dead = true;
                break;
            }
            outln(&format!(
                "  {}[x] Verifikasi gagal: {}",
                tag,
                msg.chars().take(200).collect::<String>()
            ));
            crate::device::set_active(None);
            logging::set_exit_code(1);
            return None;
        }
        if token_dead {
            continue; // token ditolak server — coba kandidat berikutnya / pantau inbox
        }
        break; // dua percobaan password habis tanpa sukses (tak terduga)
    }
    let Some((sess_token, me_direct, sess_cookie)) = ok else {
        crate::device::set_active(None);
        logging::set_exit_code(1);
        return None;
    };
    let me_raw = match me_direct {
        Some(u) => Some(u),
        None => flows::chat_zai_whoami(&sess_token).await,
    };
    let Some((me, me_email)) = flows::session_is_valid(&me_raw) else {
        outln(&format!("  {}[x] Sesi tidak valid setelah verifikasi. Coba ulangi.", tag));
        crate::device::set_active(None);
        logging::set_exit_code(1);
        return None;
    };
    // Hanya membuat & menyimpan akun — akun aktif ZCode TIDAK diganti.
    let meta = flows::finish_token_login_with_init(
        Some(&sess_token),
        Some(&me),
        f.name.as_deref(),
        Some(auto_switch),
        "auto-tmail",
        None,
        pre_init,
    )
    .await;
    crate::device::set_active(None);
    if let Some(meta) = &meta {
        let mut plan_line = String::new();
        if let Some(mname) = meta.get("name").and_then(|v| v.as_str()) {
            let mut patch = serde_json::Map::new();
            match w.mail_source {
                flows::MailSource::CustomImap => {
                    let ccfg = crate::custom_mail::load_config();
                    patch.insert(
                        String::from("customDomainMailbox"),
                        serde_json::json!({ "email": email, "imapHost": ccfg.imap_host, "imapUser": ccfg.imap_user }),
                    );
                    patch.insert(String::from("createdBy"), Value::String(String::from("auto-custom-domain")));
                }
                flows::MailSource::CustomWorker => {
                    let ccfg = crate::custom_mail::load_config();
                    patch.insert(
                        String::from("customDomainMailbox"),
                        serde_json::json!({ "email": email, "password": mail_pw, "workerUrl": ccfg.worker_url }),
                    );
                    patch.insert(String::from("createdBy"), Value::String(String::from("auto-custom-worker")));
                }
                flows::MailSource::Tmailgo => {
                    patch.insert(
                        String::from("tmailMailbox"),
                        serde_json::json!({ "email": email, "password": mail_pw }),
                    );
                    patch.insert(String::from("createdBy"), Value::String(String::from("auto-tmail")));
                }
            }
            patch.insert(String::from("zaiPassword"), Value::String(zai_password.clone()));
            patch.insert(String::from("deviceProfile"), w.dev.to_json());
            if let Some(enc_tok) = store::encrypt_chat_session_token(&sess_token) {
                patch.insert(String::from(store::CHAT_TOKEN_META_KEY), enc_tok);
            }
            if let Some(enc_ck) = sess_cookie
                .as_deref()
                .and_then(store::encrypt_chat_session_cookie)
            {
                patch.insert(String::from(store::CHAT_COOKIE_META_KEY), enc_ck);
            }
            store::save_account_meta(mname, &patch);
            let pl = baris_status_plan(mname, &me_email).await;
            if !pl.is_empty() {
                plan_line = format!("\n{}", pl);
            }
        }
        let lead = if !FIRST_AKTIF_PRINTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            "\n"
        } else {
            ""
        };
        outln(&format!(
            "{}  {}[OK] Akun Z.ai Aktif:\n        {:<9}: {}\n        {:<9}: {}{}",
            lead, tag, "Email", me_email, "Password", zai_password, plan_line
        ));
    } else {
        let lead = if !FIRST_AKTIF_PRINTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            "\n"
        } else {
            ""
        };
        outln(&format!(
            "{}  {}[OK] Akun Z.ai Aktif:\n        {:<9}: {}\n        {:<9}: {}",
            lead, tag, "Email", me_email, "Password", zai_password
        ));
        // flow OAuth gagal (mis. koneksi ke zcode.z.ai terputus) — akun
        // chat.z.ai-nya SUDAH jadi, jangan buang: pulihkan via menu [2]
        outln("  [i] Akun chat.z.ai SUDAH terdaftar & valid — tidak perlu signup ulang.");
        outln(&format!(
            "      Pulihkan token ZCode-nya: menu [2] (email: {} / password: {}),",
            email, zai_password
        ));
        outln("      lalu klaim plan-nya via: zr klaim.");
    }
    meta.map(|meta| BuatResult { meta })
}

/// Status plan akun baru, dicetak LURUS di bawah blok akun yang baru jadi.
/// Sumber kebenarannya SAMA dengan daftar akun (menu [1]): keberadaan bucket
/// kuota di jawaban billing/balance — bukan sekadar daftar plans[]. Panggilan
/// pertama (app_version >= 3.16.3) sekaligus memicu grant server, dan hasilnya
/// DITULIS ke meta akun sehingga daftar akun langsung menampilkan persen
/// kuotanya tanpa menunggu segarkan berikutnya. Cek cepat (maks 3 pembacaan,
/// ±7 dtk): grant yang lambat (server sesekali men-throttle beberapa menit)
/// tidak ditunggu lama — baris cadangan yang tampil, watcher yang memantau.
pub(super) async fn baris_status_plan(mname: &str, email: &str) -> String {
    let Ok(acc) = store::load_account(mname) else { return String::new() };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return String::new();
    }
    let dev = crate::device::ensure_for_account(mname, &acc.meta);
    let mut attempts_left = 4u32;
    let mut status = 0u16;
    let mut raw_plan: Option<Value> = None;
    let mut buckets_ada = false;
    while attempts_left > 0 {
        attempts_left -= 1;
        let (st, raw) = if attempts_left == 3 {
            // Percobaan pertama memakai hasil paralel dari build_credentials_from_oauth (0ms dari cache RAM)
            net::fetch_account_balance_raw_with_mid_cached(&jwt, &dev.device_mid, 12_000).await
        } else {
            net::fetch_account_balance_raw_with_mid(&jwt, &dev.device_mid).await
        };
        status = st;
        raw_plan = raw
            .as_ref()
            .and_then(|j| {
                j.get("data")
                    .and_then(|d| d.get("plans"))
                    .or_else(|| j.get("plans"))
            })
            .and_then(|v| v.as_array())
            .and_then(|a| a.first().cloned());
        let bal = raw.as_ref().and_then(|j| crate::taillog::balance_from_object(j));
        buckets_ada = bal.as_ref().map(|b| !b.buckets.is_empty()).unwrap_or(false);
        if let (Some(b), Some(m)) = (&bal, acc.meta.as_object()) {
            let patch = crate::taillog::meta_patch_balance(m, b);
            store::save_account_meta(mname, &patch);
        }
        if raw_plan.is_some() || buckets_ada || attempts_left == 0 {
            break;
        }
        if status == 0 {
            net::reset_network_state();
        }
        let backoff_ms = match attempts_left {
            3 => 200,
            2 => 450,
            _ => 800,
        };
        zproc::sleep_ms(backoff_ms).await;
    }
    let dom = email.split('@').nth(1).unwrap_or("").trim().to_lowercase();
    if buckets_ada || raw_plan.is_some() {
        if !dom.is_empty() {
            record_domain_plan_outcome(&dom, true);
        }
        let pname = raw_plan
            .as_ref()
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("ZCode Start Plan")
            .to_string();
        format!("        {:<9}: {} — aktif otomatis", "Plan", pname)
    } else if status == 200 {
        let streak = if !dom.is_empty() {
            record_domain_plan_outcome(&dom, false)
        } else {
            0
        };
        if streak >= 2 && !dom.is_empty() {
            format!(
                "        Plan     : Tanpa Plan (domain \"{}\" tidak diberi kuota gratis ZCode — otomatis dilewati bila ada domain .com lain)",
                dom
            )
        } else {
            String::from("        Plan     : Start Plan — belum aktif, dipantau otomatis")
        }
    } else {
        format!(
            "        {:<9}: cek gagal (HTTP {}) — watcher memantau di latar",
            "Plan", status
        )
    }
}

/// Buat SATU akun lengkap (jalur berurutan — mode proxy/manual/1 akun).
/// FAILOVER: proxy yang gagal di tahap cepat (tmail tak terjangkau / koneksi
/// mati / rate-limit) langsung dibuang; tool mencoba proxy berikutnya —
/// sampai 6 percobaan — sebelum menyerah pada jaringan langsung.
/// ROTASI IP: hanya proxy "siap" yang dipilih — yang baru UNTUNG membuat
/// akun istirahat 24 jam, yang baru gagal dikarantina 15 menit; begitu akun
/// berhasil lahir lewat sebuah proxy, proxy itu langsung ditandai terpakai.
pub(super) async fn buat_satu_akun(f: &BuatFlags, seq: usize, proxies: &[String]) -> Option<BuatResult> {
    let mut attempts = if !proxies.is_empty() { proxies.len().min(6) } else { 1 };
    let mut w: Option<SignupWork> = None;
    let mut dev_used: Option<crate::device::DeviceProfile> = None;
    let mut tried: Vec<String> = Vec::new();
    let mut dicoba: Vec<String> = Vec::new();
    let mut last_proxy = String::new();
    while attempts > 0 {
        attempts -= 1;
        if !proxies.is_empty() {
            // pool dibaca SEGAR tiap percobaan — auto-refresh latar langsung
            // terpakai untuk percobaan berikutnya. Pemilihan: "IP berikutnya"
            // = proxy siap yang paling lama tidak dipakai (belum pernah
            // dipakai paling diutamakan); yang masih jeda 24 jam dilewati.
            let pool = crate::cmds_proxy::load_pool();
            let pool: Vec<String> = if pool.is_empty() { proxies.to_vec() } else { pool };
            let p = if !f.proxy.is_empty() {
                // --proxy eksplisit: pilihan user dipakai apa adanya (jeda diabaikan)
                pool.first().cloned()
            } else {
                crate::cmds_proxy::pick_ready_from(&pool, &dicoba)
            };
            let Some(p) = p else {
                outln("  [x] Tidak ada proxy Webshare yang siap dipakai");
                outln("      (semua masih jeda 24 jam / karantina gagal).");
                outln("      Kelola daftarnya lewat menu [6], atau tunggu jeda berlalu.");
                return None;
            };
            dicoba.push(p.clone());
            tried.push(net::mask_proxy(&p));
            last_proxy = p.clone();
            logging::set_active_proxy(&p);
            // tampilan ringkas: hanya host/IP-nya (kredensial & port tidak
            // perlu tampil di layar)
            let ip_tampil = url::Url::parse(&p)
                .ok()
                .and_then(|u| u.host_str().map(String::from))
                .unwrap_or_else(|| net::mask_proxy(&p));
            outln(&format!("  [IP] Lewat proxy: {}", ip_tampil));
            // gerbang cepat: proxy harus menjangkau tmail.pk sebelum jendela
            // dibuka; cek IP keluar ditembakkan BERSAMAAN sebagai verifikasi
            // hidup jalur proxy (hasilnya tidak lagi ditampilkan)
            let (reachable, ip_keluar) = tokio::join!(
                crate::cmds_proxy::tmail_gate_cached(&p),
                net::exit_ip(8000)
            );
            match reachable {
                true => {
                    if ip_keluar.is_none() {
                        outln("        [!] Cek IP keluar gagal — lanjut dengan hati-hati");
                    }
                }
                false => {
                    outln("        [x] Proxy ini tidak menjangkau tmailgo.com — ganti proxy ...");
                    crate::cmds_proxy::note_proxy_failure(&p).await;
                    continue;
                }
            }
        } else {
            logging::set_active_proxy("");
        }

        // [0b] device baru: tiap akun (dan tiap percobaan ulang) seolah dari PC berbeda
        let dev = crate::device::DeviceProfile::generate();
        crate::device::set_active(Some(dev.clone()));
        outln(&format!(
            "  [DEV] Device baru: Chrome {} · {} · {}x{} · {}",
            dev.major,
            dev.gpu_name,
            dev.screen_w,
            dev.screen_h,
            dev.langs.first().map(|s| s.as_str()).unwrap_or("en-US")
        ));

        match signup_phase(f, seq, "", dev.clone()).await {
            Some(work) => {
                // akun baru saja lahir lewat IP ini -> IP dianggap TERPAKAI:
                // istirahat 24 jam, akun berikutnya otomatis mendapat IP lain
                // (tanpa cetak — cukup berlaku diam-diam)
                if !last_proxy.is_empty() {
                    crate::cmds_proxy::mark_proxy_used(&last_proxy);
                }
                // selama finalisasi berjalan (murni API, tanpa browser),
                // panaskan gerbang proxy akun berikutnya di latar — begitu
                // akun ini tersimpan, jendela akun berikutnya terbuka seketika
                crate::cmds_proxy::prewarm_next_gate();
                w = Some(work);
                dev_used = Some(dev);
                break;
            }
            None => {
                if user_closed_window() {
                    // user sengaja menutup jendela — jangan buka jendela/proxy
                    // pengganti; naik ke cmd_buat untuk hentikan antrean
                    return None;
                }
                if !proxies.is_empty() && attempts > 0 {
                    outln("  [i] Signup gagal lewat proxy ini — mencoba proxy berikutnya ...");
                    crate::cmds_proxy::note_proxy_failure(&last_proxy).await;
                    continue;
                }
                return None;
            }
        }
    }
    let Some(w) = w else { return None; };
    if let Some(d) = dev_used {
        crate::device::set_active(Some(d));
    }
    let auto_switch = if f.count > 1 { false } else { f.switch_flag == Some(true) };
    finalize_phase(f, w, auto_switch, "").await
}

/// Buat satu slot akun secara terisolasi (task-local DeviceProfile) agar
/// hingga 5 jendela captcha + pipeline verifikasi berjalan paralel bersamaan.
pub(super) async fn buat_satu_akun_slot(
    f: BuatFlags,
    seq: usize,
    total_wave: usize,
    ip_pakai: String,
) -> Option<BuatResult> {
    let dev = crate::device::DeviceProfile::generate();
    let tag = String::new();
    crate::device::scope_device(Some(dev.clone()), async move {
        logging::set_active_proxy("");
        outln(&format!(
            "  {}[DEV] Device baru: Chrome {} · {} · {}x{} · {}",
            tag,
            dev.major,
            dev.gpu_name,
            dev.screen_w,
            dev.screen_h,
            dev.langs.first().map(|s| s.as_str()).unwrap_or("en-US")
        ));
        let work = signup_phase(&f, seq, &tag, dev.clone()).await?;
        let auto_switch = if total_wave > 1 || f.count > 1 {
            false
        } else {
            f.switch_flag == Some(true)
        };
        let res = finalize_phase(&f, work, auto_switch, &tag).await;
        if res.is_some() {
            if !ip_pakai.is_empty() {
                catat_ip_signup_sukses(&ip_pakai);
            }
            notify_slot_saved();
        }
        res
    })
    .await
}
