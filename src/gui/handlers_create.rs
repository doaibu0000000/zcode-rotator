// gui/handlers_create.rs — Callback pembuatan akun otomatis & import akun
use super::*;

pub(super) fn wire_create_callbacks(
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
}
