// gui/handlers_domain.rs — Callback Kelola Domain, Server Tmail (Cloudflare Worker), Email/OTP & IMAP
use super::*;

pub(super) fn wire_domain_callbacks(
    app: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    rt: &tokio::runtime::Handle,
) {
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_open_domain_manager(move || {
            if let Some(app) = weak.upgrade() {
                apply_domains_to_ui(&app);
                load_imap_fields_to_ui(&app);
                apply_mailboxes_to_ui(&app);
                app.set_mb_domain_dropdown_open(false);
                app.set_cf_status_text(SharedString::new());
                app.set_cf_status_kind(0);
                app.set_worker_status_text(SharedString::new());
                app.set_worker_status_kind(0);
                app.set_imap_status_text(SharedString::new());
                app.set_imap_status_kind(0);
                app.set_domain_modal_open(true);
            }
            let _ = (&state, &rt);
        });
    }
    {
        let weak = app.as_weak();
        app.on_domain_refresh(move || {
            if let Some(app) = weak.upgrade() {
                apply_domains_to_ui(&app);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_add(move |raw| {
            match custom_mail::add_domains(raw.as_str()) {
                Ok((added, existing, invalid)) => {
                    if let Some(app) = weak.upgrade() {
                        if !added.is_empty() {
                            app.set_domain_input(SharedString::new());
                        }
                        apply_domains_to_ui(&app);
                    }
                    let msg = if !added.is_empty() && !invalid.is_empty() {
                        format!(
                            "Ditambahkan: {} (tidak valid: {})",
                            added.join(", "),
                            invalid.join(", ")
                        )
                    } else if !added.is_empty() {
                        format!("{} domain berhasil ditambahkan.", added.len())
                    } else if !existing.is_empty() {
                        format!("Domain sudah ada: {}", existing.join(", "))
                    } else {
                        String::from("Tidak ada domain baru yang ditambahkan.")
                    };
                    let kind = if !added.is_empty() { 1 } else { 2 };
                    show_toast(weak.clone(), state.clone(), rt.clone(), msg, kind);

                    // Otomatis setup Cloudflare (bila API Token aktif) + cek DNS MX di latar
                    if !added.is_empty() {
                        let w_mx = weak.clone();
                        let st_cf = state.clone();
                        let rt_cf = rt.clone();
                        rt.spawn(async move {
                            let cf_on = custom_mail::load_config().cf_ready();
                            for d in added {
                                if cf_on {
                                    match custom_mail::cf_api::provision_single_domain_auto(&d).await {
                                        Ok(res) => {
                                            let kind = if res.catch_all_ready { 1 } else { 2 };
                                            show_toast(
                                                w_mx.clone(),
                                                st_cf.clone(),
                                                rt_cf.clone(),
                                                format!("Cloudflare {}: {}", res.domain, res.note),
                                                kind,
                                            );
                                        }
                                        Err(e) => {
                                            show_toast(
                                                w_mx.clone(),
                                                st_cf.clone(),
                                                rt_cf.clone(),
                                                format!("Auto-CF {}: {}", d, e),
                                                2,
                                            );
                                        }
                                    }
                                }
                                let _ = custom_mail::check_domain_mx(&d).await;
                                let w2 = w_mx.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(app) = w2.upgrade() {
                                        apply_domains_to_ui(&app);
                                    }
                                });
                            }
                        });
                    }
                }
                Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_remove(move |dom| {
            let d = dom.to_string();
            match custom_mail::remove_domain(&d) {
                Ok(true) => {
                    if let Some(app) = weak.upgrade() {
                        apply_domains_to_ui(&app);
                    }
                    show_toast(
                        weak.clone(),
                        state.clone(),
                        rt.clone(),
                        format!("Domain {} dihapus.", d),
                        0,
                    );
                }
                Ok(false) => {}
                Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_set_mode(move |idx| {
            let mode = custom_mail::DomainMode::from_ui_index(idx);
            match custom_mail::set_mode(mode) {
                Ok(()) => {
                    if let Some(app) = weak.upgrade() {
                        apply_domains_to_ui(&app);
                    }
                    show_toast(
                        weak.clone(),
                        state.clone(),
                        rt.clone(),
                        format!("Mode domain: {}", mode.label_id()),
                        1,
                    );
                }
                Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_check_mx(move || {
            let domains = custom_mail::load_config().domains;
            if domains.is_empty() {
                return;
            }
            if let Some(app) = weak.upgrade() {
                app.set_domain_mx_checking(true);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let cf_on = custom_mail::load_config().cf_ready();
                let mut ok_cnt = 0usize;
                for d in &domains {
                    let mut r = custom_mail::check_domain_mx(d).await;
                    if !r.ok && cf_on {
                        let _ = custom_mail::cf_api::provision_single_domain_auto(d).await;
                        r = custom_mail::check_domain_mx(d).await;
                    }
                    if r.ok {
                        ok_cnt += 1;
                    }
                    let w_step = w.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = w_step.upgrade() {
                            apply_domains_to_ui(&app);
                        }
                    });
                }
                let total = domains.len();
                let w_end = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_end.upgrade() {
                        app.set_domain_mx_checking(false);
                        apply_domains_to_ui(&app);
                    }
                });
                let msg = if ok_cnt == total {
                    format!("Semua {} domain sudah memiliki MX aktif.", total)
                } else {
                    format!("{}/{} domain siap MX ({} belum ada MX).", ok_cnt, total, total - ok_cnt)
                };
                show_toast(w, st, rt2, msg, if ok_cnt == total { 1 } else { 2 });
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_save_imap(move |host, port_s, user, pass| {
            let port = port_s.trim().parse::<u16>().unwrap_or(993);
            match custom_mail::save_imap_settings(host.as_str(), port, user.as_str(), pass.as_str()) {
                Ok(()) => {
                    if let Some(app) = weak.upgrade() {
                        apply_domains_to_ui(&app);
                        app.set_imap_status_text(SharedString::from("Pengaturan IMAP tersimpan (terenkripsi)."));
                        app.set_imap_status_kind(1);
                    }
                    show_toast(
                        weak.clone(),
                        state.clone(),
                        rt.clone(),
                        String::from("Pengaturan Inbox IMAP berhasil disimpan."),
                        1,
                    );
                }
                Err(e) => {
                    if let Some(app) = weak.upgrade() {
                        app.set_imap_status_text(SharedString::from(&e));
                        app.set_imap_status_kind(3);
                    }
                    show_toast(weak.clone(), state.clone(), rt.clone(), e, 3);
                }
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_test_imap(move |host, port_s, user, pass| {
            let port = port_s.trim().parse::<u16>().unwrap_or(993);
            let test_cfg = custom_mail::CustomMailConfig {
                imap_host: host.trim().to_string(),
                imap_port: port,
                imap_user: user.trim().to_string(),
                imap_password: pass.trim().to_string(),
                ..Default::default()
            };
            if let Some(app) = weak.upgrade() {
                app.set_imap_testing(true);
                app.set_imap_status_text(SharedString::from("Menghubungi server IMAP..."));
                app.set_imap_status_kind(0);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let res = custom_mail::test_imap_connection(&test_cfg).await;
                let w_ui = w.clone();
                match res {
                    Ok(ok_msg) => {
                        let _ = custom_mail::save_imap_settings(
                            &test_cfg.imap_host,
                            test_cfg.imap_port,
                            &test_cfg.imap_user,
                            &test_cfg.imap_password,
                        );
                        let ui_msg = ok_msg.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_imap_testing(false);
                                app.set_imap_status_text(SharedString::from(ui_msg));
                                app.set_imap_status_kind(1);
                                apply_domains_to_ui(&app);
                            }
                        });
                        show_toast(w, st, rt2, ok_msg, 1);
                    }
                    Err(err_msg) => {
                        let ui_err = err_msg.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_imap_testing(false);
                                app.set_imap_status_text(SharedString::from(ui_err));
                                app.set_imap_status_kind(3);
                            }
                        });
                        show_toast(w, st, rt2, err_msg, 3);
                    }
                }
            });
        });
    }

    // ---- Auto-Setup Cloudflare 1-Klik (tanpa buka dash.cloudflare.com lagi) ----
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_cf_open_token_page(move || {
            let _ = winutil::open_url_in_browser(custom_mail::cf_api::CF_TOKEN_CREATE_URL);
            show_toast(
                weak.clone(),
                state.clone(),
                rt.clone(),
                String::from("Buat Custom Token dengan izin: Workers Scripts/KV (Edit), Account Settings (Read), Zone/DNS/Email Routing Rules (Edit)."),
                0,
            );
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_cf_auto_setup(move |tok| {
            let token_s = tok.trim().to_string();
            if token_s.is_empty() {
                if let Some(app) = weak.upgrade() {
                    app.set_cf_status_text(SharedString::from(
                        "Tempel Cloudflare API Token dulu (klik Buat Token di kanan atas).",
                    ));
                    app.set_cf_status_kind(2);
                }
                return;
            }
            if let Some(app) = weak.upgrade() {
                app.set_cf_busy(true);
                app.set_cf_status_text(SharedString::from(
                    "Menghubungkan Cloudflare API, deploy Worker terbaru & mengatur semua domain...",
                ));
                app.set_cf_status_kind(0);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let cfg = custom_mail::load_config();
                let wname = cfg.cf_worker_name_or_default();
                match custom_mail::cf_api::provision_all_domains_one_click(
                    &token_s,
                    &wname,
                    &cfg.domains,
                    &cfg.worker_api_key,
                )
                .await
                {
                    Ok(res) => {
                        for d in &cfg.domains {
                            let _ = custom_mail::check_domain_mx(d).await;
                        }
                        let sum = res.summary();
                        let ui_sum = sum.clone();
                        let new_url = res.worker.worker_url.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_cf_busy(false);
                                app.set_cf_status_text(SharedString::from(ui_sum));
                                app.set_cf_status_kind(1);
                                if !new_url.is_empty() {
                                    app.set_worker_url(SharedString::from(new_url));
                                }
                                apply_domains_to_ui(&app);
                            }
                        });
                        show_toast(w, st, rt2, sum, 1);
                    }
                    Err(e) => {
                        let e_ui = e.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_cf_busy(false);
                                app.set_cf_status_text(SharedString::from(e_ui));
                                app.set_cf_status_kind(3);
                            }
                        });
                        show_toast(w, st, rt2, e, 3);
                    }
                }
            });
        });
    }

    // ---- Server Tmail (Cloudflare Worker) ----
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_save_worker(move |url, key| {
            match custom_mail::save_worker_settings(url.as_str(), key.as_str()) {
                Ok(()) => {
                    let clean = custom_mail::normalize_worker_url(url.as_str());
                    if let Some(app) = weak.upgrade() {
                        app.set_worker_url(SharedString::from(&clean));
                        apply_domains_to_ui(&app);
                        if clean.is_empty() {
                            app.set_worker_status_text(SharedString::from(
                                "URL Server Tmail dikosongkan (beralih ke IMAP / tmailgo).",
                            ));
                            app.set_worker_status_kind(2);
                        } else {
                            app.set_worker_status_text(SharedString::from(
                                "Server Tmail Worker tersimpan (API key terenkripsi).",
                            ));
                            app.set_worker_status_kind(1);
                        }
                    }
                    show_toast(
                        weak.clone(),
                        state.clone(),
                        rt.clone(),
                        String::from("Pengaturan Server Tmail berhasil disimpan."),
                        1,
                    );
                }
                Err(e) => {
                    if let Some(app) = weak.upgrade() {
                        app.set_worker_status_text(SharedString::from(&e));
                        app.set_worker_status_kind(3);
                    }
                    show_toast(weak.clone(), state.clone(), rt.clone(), e, 3);
                }
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_test_worker(move |url, key| {
            let url_s = custom_mail::normalize_worker_url(url.as_str());
            let key_s = key.trim().to_string();
            if let Some(app) = weak.upgrade() {
                app.set_worker_url(SharedString::from(&url_s));
                app.set_worker_testing(true);
                app.set_worker_status_text(SharedString::from(
                    "Menghubungi Cloudflare Tmail Worker & sinkronisasi domain...",
                ));
                app.set_worker_status_kind(0);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                match custom_mail::worker_api::test_and_list_domains(&url_s, &key_s).await {
                    Ok((remote_doms, mut ok_msg)) => {
                        let _ = custom_mail::save_worker_settings(&url_s, &key_s);
                        if !remote_doms.is_empty() {
                            let _ = custom_mail::add_domains(&remote_doms.join(","));
                        }
                        let local_doms = custom_mail::load_config().domains;
                        if !local_doms.is_empty() {
                            if let Ok(n) = custom_mail::worker_api::sync_domains_to_worker(
                                &url_s,
                                &key_s,
                                &local_doms,
                            )
                            .await
                            {
                                if n > 0 {
                                    ok_msg.push_str(&format!(" · {} domain tersinkron", n));
                                }
                            }
                        }
                        let ui_msg = ok_msg.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_worker_testing(false);
                                app.set_worker_status_text(SharedString::from(ui_msg));
                                app.set_worker_status_kind(1);
                                apply_domains_to_ui(&app);
                            }
                        });
                        show_toast(w, st, rt2, ok_msg, 1);
                    }
                    Err(err_msg) => {
                        let ui_err = err_msg.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_worker_testing(false);
                                app.set_worker_status_text(SharedString::from(ui_err));
                                app.set_worker_status_kind(3);
                            }
                        });
                        show_toast(w, st, rt2, err_msg, 3);
                    }
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_export_worker(move || {
            let doms = custom_mail::load_config().domains;
            let dest = custom_mail::cf_worker_template::default_export_dir();
            match custom_mail::cf_worker_template::export_worker_bundle(&dest, &doms) {
                Ok(dir) => {
                    let _ = winutil::open_folder_in_explorer(&dir);
                    let msg = format!(
                        "Bundel Worker siap deploy diekspor ke: {}",
                        dir.display()
                    );
                    if let Some(app) = weak.upgrade() {
                        app.set_worker_status_text(SharedString::from(&msg));
                        app.set_worker_status_kind(1);
                    }
                    show_toast(weak.clone(), state.clone(), rt.clone(), msg, 1);
                }
                Err(e) => {
                    show_toast(weak.clone(), state.clone(), rt.clone(), e, 3);
                }
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_copy_worker_code(move || {
            let ok = winutil::copy_to_clipboard(custom_mail::cf_worker_template::WORKER_JS);
            let msg = if ok {
                String::from("Kode worker.js disalin ke clipboard — siap tempel di Cloudflare Worker!")
            } else {
                String::from("Gagal menyalin ke clipboard — pakai tombol Export Folder.")
            };
            if let Some(app) = weak.upgrade() {
                app.set_worker_status_text(SharedString::from(&msg));
                app.set_worker_status_kind(if ok { 1 } else { 2 });
            }
            show_toast(
                weak.clone(),
                state.clone(),
                rt.clone(),
                msg,
                if ok { 1 } else { 2 },
            );
        });
    }

    // ---- Tab Email & OTP (identik tmailgo.com/login?signup=true + Inbox OTP Live) ----
    {
        let weak = app.as_weak();
        app.on_mb_generate_password(move || {
            if let Some(app) = weak.upgrade() {
                app.set_mb_password(SharedString::from(crate::flows::random_strong_password()));
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_mb_create_custom(move |user, dom, pw| {
            let u = user.to_string();
            let d = dom.to_string();
            let p = pw.to_string();
            if let Some(app) = weak.upgrade() {
                app.set_mb_creating(true);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                match custom_mail::mailboxes::create_interactive_mailbox(&u, &d, &p).await {
                    Ok(mb) => {
                        let em = mb.email.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_mb_creating(false);
                                app.set_mb_username(SharedString::new());
                                app.set_mb_password(SharedString::new());
                                app.set_mb_active_email(SharedString::from(mb.email.as_str()));
                                app.set_mb_active_password(SharedString::from(mb.password.as_str()));
                                app.set_mb_active_source(SharedString::from(if mb.source == "worker" {
                                    "Worker"
                                } else {
                                    "IMAP"
                                }));
                                apply_mailboxes_to_ui(&app);
                                apply_inbox_messages_to_ui(&app, &[], "Inbox siap — klik Cek Inbox saat kode dikirim");
                            }
                        });
                        show_toast(w, st, rt2, format!("Email sementara dibuat: {}", em), 1);
                    }
                    Err(err_msg) => {
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_mb_creating(false);
                            }
                        });
                        show_toast(w, st, rt2, err_msg, 3);
                    }
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_mb_quick_random(move |dom| {
            let dom_opt = {
                let d = dom.trim().to_string();
                if d.is_empty() { None } else { Some(d) }
            };
            if let Some(app) = weak.upgrade() {
                app.set_mb_creating(true);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                match custom_mail::mailboxes::generate_quick_mailbox(dom_opt.as_deref()).await {
                    Ok(mb) => {
                        let em = mb.email.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_mb_creating(false);
                                app.set_mb_active_email(SharedString::from(mb.email.as_str()));
                                app.set_mb_active_password(SharedString::from(mb.password.as_str()));
                                app.set_mb_active_source(SharedString::from(if mb.source == "worker" {
                                    "Worker"
                                } else {
                                    "IMAP"
                                }));
                                apply_mailboxes_to_ui(&app);
                                apply_inbox_messages_to_ui(&app, &[], "Inbox siap — klik Cek Inbox");
                            }
                        });
                        show_toast(w, st, rt2, format!("Email acak siap: {}", em), 1);
                    }
                    Err(err_msg) => {
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_mb_creating(false);
                            }
                        });
                        show_toast(w, st, rt2, err_msg, 3);
                    }
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_mb_select_saved(move |email| {
            let em = email.to_string();
            if let Some(mb) = custom_mail::mailboxes::find_mailbox(&em) {
                if let Some(app) = weak.upgrade() {
                    app.set_mb_active_email(SharedString::from(mb.email.as_str()));
                    app.set_mb_active_password(SharedString::from(mb.password.as_str()));
                    app.set_mb_active_source(SharedString::from(if mb.source == "worker" {
                        "Worker"
                    } else {
                        "IMAP"
                    }));
                    app.set_inbox_loading(true);
                    app.set_inbox_status_text(SharedString::from("Memeriksa inbox..."));
                }
                let w = weak.clone();
                let st = state.clone();
                let rt2 = rt.clone();
                rt.spawn(async move {
                    match custom_mail::mailboxes::fetch_mailbox_inbox(&mb).await {
                        Ok(msgs) => {
                            let status = format!("{} pesan", msgs.len());
                            let w_ui = w.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = w_ui.upgrade() {
                                    app.set_inbox_loading(false);
                                    apply_inbox_messages_to_ui(&app, &msgs, &status);
                                }
                            });
                        }
                        Err(e) => {
                            let e_ui = e.clone();
                            let w_ui = w.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(app) = w_ui.upgrade() {
                                    app.set_inbox_loading(false);
                                    app.set_inbox_status_text(SharedString::from(e_ui));
                                }
                            });
                            show_toast(w, st, rt2, e, 3);
                        }
                    }
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_mb_remove_saved(move |email| {
            let em = email.to_string();
            if let Ok(true) = custom_mail::mailboxes::remove_mailbox(&em) {
                if let Some(app) = weak.upgrade() {
                    if app.get_mb_active_email().as_str().eq_ignore_ascii_case(&em) {
                        app.set_mb_active_email(SharedString::new());
                        apply_inbox_messages_to_ui(&app, &[], "");
                    }
                    apply_mailboxes_to_ui(&app);
                }
                show_toast(
                    weak.clone(),
                    state.clone(),
                    rt.clone(),
                    format!("Mailbox {} dihapus dari daftar.", em),
                    0,
                );
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_mb_refresh_inbox(move || {
            let active_email = weak
                .upgrade()
                .map(|a| a.get_mb_active_email().to_string())
                .unwrap_or_default();
            if active_email.is_empty() {
                return;
            }
            let mb = custom_mail::mailboxes::find_mailbox(&active_email).unwrap_or(
                custom_mail::mailboxes::SavedMailbox {
                    email: active_email.clone(),
                    password: String::new(),
                    token: String::new(),
                    source: if custom_mail::load_config().worker_ready() {
                        String::from("worker")
                    } else {
                        String::from("imap")
                    },
                    created_at: String::new(),
                },
            );
            if let Some(app) = weak.upgrade() {
                app.set_inbox_loading(true);
                app.set_inbox_status_text(SharedString::from("Memeriksa inbox..."));
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                match custom_mail::mailboxes::fetch_mailbox_inbox(&mb).await {
                    Ok(msgs) => {
                        let n = msgs.len();
                        let otp_found = msgs.iter().find_map(|m| m.otp_code.clone());
                        let status = if let Some(ref otp) = otp_found {
                            format!("{} pesan · OTP {}", n, otp)
                        } else {
                            format!("{} pesan", n)
                        };
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_inbox_loading(false);
                                apply_inbox_messages_to_ui(&app, &msgs, &status);
                            }
                        });
                        if let Some(otp) = otp_found {
                            show_toast(w, st, rt2, format!("Kode OTP ditemukan: {}", otp), 1);
                        }
                    }
                    Err(e) => {
                        let e_ui = e.clone();
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_inbox_loading(false);
                                app.set_inbox_status_text(SharedString::from(e_ui));
                            }
                        });
                        show_toast(w, st, rt2, e, 3);
                    }
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_copy_text(move |label, value| {
            let ok = winutil::copy_to_clipboard(value.as_str());
            let msg = if ok {
                format!("{} disalin ke clipboard.", label)
            } else {
                format!("Gagal menyalin {}.", label)
            };
            show_toast(weak.clone(), state.clone(), rt.clone(), msg, if ok { 1 } else { 2 });
        });
    }
}
