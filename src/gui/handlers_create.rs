// gui/handlers_create.rs — Callback pembuatan akun otomatis, import & kelola domain/IMAP
use super::*;

pub(super) fn wire_create_and_domain_callbacks(
    app: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    rt: &tokio::runtime::Handle,
) {
    // Buat Akun Otomatis
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_start_create(move |count| {
            {
                let mut st_lock = state.lock().unwrap();
                if st_lock.create_starting {
                    return;
                }
                if weak.upgrade().map(|app| app.get_create_running()).unwrap_or(true) {
                    return;
                }
                st_lock.create_starting = true;
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let _start_guard = CreateStartGuard(st.clone());

                // Pra-cek IP segar langsung saat tombol Buat Akun diklik:
                // - bila IP sudah berbeda, otomatis pakai IP baru tanpa klik tombol lain;
                // - bila IP sama masih punya sisa slot (mis. 2/5), langsung buka sesuai sisa slot;
                // - bila IP masih penuh (5/5), munculkan popup Ganti IP Diperlukan.
                let w_check = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_check.upgrade() {
                        app.set_create_ip_checking(true);
                    }
                });

                let ip_before = cmds_buat::check_ip_quota_status().await;
                let (initial_ip, initial_used, initial_rem) = match ip_before {
                    Some((ip, used, 0)) => {
                        let w_ui = w.clone();
                        let st_ui = st.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_create_ip_checking(false);
                                app.set_create_ip_checked(true);
                                app.set_create_ip(SharedString::from(ip.clone()));
                                app.set_create_ip_used(used as i32);
                                app.set_create_ip_remaining(0);
                                if app.get_active_tab() == TAB_TAMBAH_AKUN {
                                    show_ip_limit_popup_if_exhausted(&app, &st_ui, &ip, used, 0);
                                }
                            }
                        });
                        return;
                    }
                    Some((ip, used, rem)) => (ip, used, rem),
                    None => {
                        let w_ui = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_ui.upgrade() {
                                app.set_create_ip_checking(false);
                                app.set_create_ip(SharedString::from("Tidak terhubung"));
                            }
                        });
                        show_toast(
                            w,
                            st,
                            rt2,
                            String::from("Gagal memeriksa IP. Periksa koneksi internet Anda."),
                            3,
                        );
                        return;
                    }
                };

                st.lock().unwrap().ip_limit_popup_open = false;
                let latest_ip = Arc::new(Mutex::new(initial_ip.clone()));
                let w_start = w.clone();
                let ip_ui = initial_ip.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_start.upgrade() {
                        app.set_create_ip_checking(false);
                        app.set_create_ip_checked(true);
                        app.set_create_ip(SharedString::from(ip_ui));
                        app.set_create_ip_used(initial_used as i32);
                        app.set_create_ip_remaining(initial_rem as i32);
                        app.set_create_running(true);
                        app.set_prompt_open(false);
                    }
                });

                // Segarkan daftar akun & kuota slot IP secara live setiap satu akun selesai
                let w_prog = w.clone();
                let st_prog = st.clone();
                let latest_ip_prog = latest_ip.clone();
                cmds_buat::set_slot_progress_hook(Some(Arc::new(move || {
                    reload_accounts_from_cache(w_prog.clone(), st_prog.clone());
                    let st_json = store::load_state();
                    let last_ip = st_json
                        .get("lastSignupIp")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !last_ip.is_empty() {
                        *latest_ip_prog.lock().unwrap() = last_ip.clone();
                    }
                    let used = cmds_buat::ip_used_count(&last_ip).min(cmds_buat::MAKS_PAKAI_IP_SAMA);
                    let rem = cmds_buat::MAKS_PAKAI_IP_SAMA.saturating_sub(used);
                    let w_ip = w_prog.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = w_ip.upgrade() {
                            if !last_ip.is_empty() {
                                app.set_create_ip_checked(true);
                                app.set_create_ip(SharedString::from(last_ip));
                                app.set_create_ip_used(used as i32);
                                app.set_create_ip_remaining(rem as i32);
                            }
                        }
                    });
                })));

                let w_ip_hook = w.clone();
                let latest_ip_hook = latest_ip.clone();
                cmds_buat::set_ip_status_hook(Some(Arc::new(move |ip, used, rem| {
                    if !ip.is_empty() {
                        *latest_ip_hook.lock().unwrap() = ip.clone();
                    }
                    let w_u = w_ip_hook.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = w_u.upgrade() {
                            if !ip.is_empty() {
                                app.set_create_ip_checked(true);
                                app.set_create_ip(SharedString::from(ip));
                                app.set_create_ip_used(used as i32);
                                app.set_create_ip_remaining(rem as i32);
                            }
                        }
                    });
                })));

                let res = cmds_buat::cmd_buat_gui(
                    count.max(0) as usize,
                    false,
                    false,
                    Some((initial_ip, initial_rem)),
                )
                .await;
                let was_cancelled = cmds_buat::was_last_create_cancelled();
                cmds_buat::set_slot_progress_hook(None);
                cmds_buat::set_ip_status_hook(None);
                reload_accounts_from_cache(w.clone(), st.clone());

                let final_ip = latest_ip.lock().unwrap().clone();
                let final_used = cmds_buat::ip_used_count(&final_ip).min(cmds_buat::MAKS_PAKAI_IP_SAMA);
                let final_rem = cmds_buat::MAKS_PAKAI_IP_SAMA.saturating_sub(final_used);
                let w_end = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_end.upgrade() {
                        app.set_create_running(false);
                        if !final_ip.is_empty() {
                            app.set_create_ip_checked(true);
                            app.set_create_ip(SharedString::from(final_ip));
                            app.set_create_ip_used(final_used as i32);
                            app.set_create_ip_remaining(final_rem as i32);
                        }
                    }
                });
                match res {
                    Ok(n) if n > 0 => show_toast(w, st, rt2, format!("{} akun baru berhasil dibuat.", n), 1),
                    Ok(_) if was_cancelled => {}
                    Ok(_) => show_toast(w, st, rt2, String::from("Tidak ada akun baru yang tersimpan."), 2),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal membuat akun: {}", e.msg), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_cancel_create(move || {
            cmds_buat::cancel_create_gui();
            if let Some(app) = weak.upgrade() {
                app.set_prompt_open(false);
            }
            if let Some(p) = state.lock().unwrap().pending_prompt.take() {
                let _ = p.tx.send(String::from("b"));
            }
            show_toast(
                weak.clone(),
                state.clone(),
                rt.clone(),
                String::from("Membatalkan pembuatan akun..."),
                2,
            );
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_import_accounts(move || {
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let picked = tokio::task::spawn_blocking(|| {
                    winutil::pick_import_file_dialog("Pilih File Akun ZCode (akun.txt / .json)")
                })
                .await
                .ok()
                .flatten();
                let Some(file_path) = picked else {
                    return;
                };
                let fname = file_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("akun.txt")
                    .to_string();
                set_busy(&w, true, "Mengimpor kredensial akun...");
                logging::outln(&format!("[i] Mengimpor kredensial dari {} ...", fname));

                let had_active = store::detect_active_account().is_some();
                let path_clone = file_path.clone();
                let res = tokio::task::spawn_blocking(move || {
                    cmds_basic::import_accounts_from_file(&path_clone)
                })
                .await;

                match res {
                    Ok(Ok(summary)) => {
                        let imported_total = summary.added + summary.overwritten;
                        if !had_active {
                            if let Some(first) = summary.imported_names.first() {
                                let _ = zproc::perform_switch(first, zproc::SwitchMode::WriteOnly, false).await;
                            }
                        }
                        reload_accounts_from_cache(w.clone(), st.clone());

                        if !summary.imported_names.is_empty() {
                            set_busy(&w, true, "Memeriksa kuota akun hasil import...");
                            net::ensure_balance_dns_pinned();
                            let total_imp = summary.imported_names.len();
                            let handle = cmds_basic::spawn_balance_refresh(summary.imported_names.clone());
                            let t_wait = std::time::Instant::now();
                            while handle.done.load(Ordering::Relaxed) < total_imp
                                && t_wait.elapsed() < Duration::from_secs(12)
                            {
                                tokio::time::sleep(Duration::from_millis(60)).await;
                            }
                            reload_accounts_from_cache(w.clone(), st.clone());
                        }
                        set_busy(&w, false, "");

                        let msg = if imported_total > 0 {
                            if summary.dup > 0 {
                                format!(
                                    "{} akun berhasil di-import & langsung siap dipakai ({} sudah ada).",
                                    imported_total, summary.dup
                                )
                            } else {
                                format!(
                                    "{} akun berhasil di-import & langsung siap dipakai.",
                                    imported_total
                                )
                            }
                        } else {
                            format!("Semua {} akun di {} sudah ada di daftar.", summary.dup, fname)
                        };
                        logging::outln(&format!("[OK] {}", msg));
                        show_toast(w, st, rt2, msg, if imported_total > 0 { 1 } else { 0 });
                    }
                    Ok(Err(e)) => {
                        set_busy(&w, false, "");
                        logging::outln(&format!("[x] Import gagal: {}", e.msg));
                        show_toast(w, st, rt2, format!("Import gagal: {}", e.msg), 3);
                    }
                    Err(e) => {
                        set_busy(&w, false, "");
                        logging::outln(&format!("[x] Import gagal: {}", e));
                        show_toast(w, st, rt2, format!("Import gagal: {}", e), 3);
                    }
                }
            });
        });
    }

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

                    // Otomatis cek DNS MX untuk domain baru secara paralel di latar
                    if !added.is_empty() {
                        let w_mx = weak.clone();
                        rt.spawn(async move {
                            for d in added {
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
                let mut ok_cnt = 0usize;
                for d in &domains {
                    let r = custom_mail::check_domain_mx(d).await;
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
