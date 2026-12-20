// gui/handlers_accounts.rs — Callback daftar akun, switch, klaim, aktivasi & rotasi otomatis
use super::*;

pub(super) fn wire_account_and_rotation_callbacks(
    app: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    rt: &tokio::runtime::Handle,
) {
    // Search, Filter & Bulk Selection
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_search_changed(move |q| {
            state.lock().unwrap().search_query = q.to_string();
            if let Some(app) = weak.upgrade() {
                apply_accounts_to_ui(&app, &state);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_set_filter(move |mode| {
            state.lock().unwrap().filter_mode = mode;
            if let Some(app) = weak.upgrade() {
                app.set_filter_mode(mode);
                apply_accounts_to_ui(&app, &state);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_export_filter_accounts(move |mode| {
            let label = filter_mode_label(mode);
            let names: Vec<String> = {
                let st = state.lock().unwrap();
                accounts_matching_filter(&st.all_accounts, mode)
                    .into_iter()
                    .map(|a| a.name.to_string())
                    .collect()
            };
            if names.is_empty() {
                show_toast(
                    weak.clone(),
                    state.clone(),
                    rt.clone(),
                    format!("Tidak ada akun pada kategori {}.", label),
                    2,
                );
                return;
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let dlg_title = format!("Pilih Folder Simpan Akun ({} — {} akun)", label, names.len());
                let folder = tokio::task::spawn_blocking(move || winutil::pick_folder_dialog(&dlg_title))
                    .await
                    .ok()
                    .flatten();
                let Some(dir) = folder else {
                    return;
                };
                set_busy(&w, true, "Menyimpan kredensial akun...");
                let res = tokio::task::spawn_blocking(move || {
                    cmds_basic::export_accounts_to_txt_in_dir(&names, &dir)
                })
                .await;
                set_busy(&w, false, "");
                match res {
                    Ok(Ok((path, saved, skipped))) => {
                        let fname = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("akun.txt")
                            .to_string();
                        let msg = if skipped > 0 {
                            format!("{} akun disimpan ke {} ({} dilewati).", saved, fname, skipped)
                        } else {
                            format!("{} akun disimpan ke {}.", saved, fname)
                        };
                        logging::outln(&format!("[OK] {} ({})", msg, path.display()));
                        show_toast(w, st, rt2, msg, 1);
                    }
                    Ok(Err(e)) => show_toast(w, st, rt2, format!("Gagal menyimpan akun: {}", e.msg), 3),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal menyimpan akun: {}", e), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_delete_filter_accounts(move |mode| {
            let label = filter_mode_label(mode);
            let matched = {
                let st = state.lock().unwrap();
                accounts_matching_filter(&st.all_accounts, mode)
            };
            if matched.is_empty() {
                show_toast(
                    weak.clone(),
                    state.clone(),
                    rt.clone(),
                    format!("Tidak ada akun pada kategori {}.", label),
                    2,
                );
                return;
            }
            let mut targets: Vec<String> = Vec::new();
            let mut skipped_active = 0usize;
            for acc in &matched {
                if acc.is_active {
                    skipped_active += 1;
                } else {
                    targets.push(acc.name.to_string());
                }
            }
            if targets.is_empty() {
                show_toast(
                    weak.clone(),
                    state.clone(),
                    rt.clone(),
                    String::from("Akun yang sedang aktif di ZCode tidak dapat dihapus."),
                    2,
                );
                return;
            }
            let count = targets.len();
            state.lock().unwrap().pending_delete = targets;
            if let Some(app) = weak.upgrade() {
                app.set_delete_confirm_title(SharedString::from(format!(
                    "Hapus {} Akun ({})?",
                    count, label
                )));
                let body = if skipped_active > 0 {
                    format!(
                        "Sebanyak {} akun pada kategori {} akan dihapus permanen.\n\n1 akun yang sedang aktif di ZCode otomatis dilewati.",
                        count, label
                    )
                } else {
                    format!(
                        "Sebanyak {} akun pada kategori {} akan dihapus permanen.",
                        count, label
                    )
                };
                app.set_delete_confirm_body(SharedString::from(body));
                app.set_delete_confirm_open(true);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_toggle_bulk_mode(move || {
            let next = {
                let mut st = state.lock().unwrap();
                st.bulk_mode = !st.bulk_mode;
                if !st.bulk_mode {
                    st.selected_names.clear();
                }
                st.bulk_mode
            };
            if let Some(app) = weak.upgrade() {
                app.set_bulk_mode(next);
                apply_accounts_to_ui(&app, &state);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_toggle_select_account(move |name| {
            let key = name.to_string();
            {
                let mut st = state.lock().unwrap();
                if !st.selected_names.remove(&key) {
                    st.selected_names.insert(key);
                }
            }
            if let Some(app) = weak.upgrade() {
                apply_accounts_to_ui(&app, &state);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_select_all_visible(move || {
            if let Some(app) = weak.upgrade() {
                let visible = app.get_accounts();
                {
                    let mut st = state.lock().unwrap();
                    for i in 0..visible.row_count() {
                        if let Some(acc) = visible.row_data(i) {
                            if !acc.is_active {
                                st.selected_names.insert(acc.name.to_string());
                            }
                        }
                    }
                }
                apply_accounts_to_ui(&app, &state);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_clear_selection(move || {
            state.lock().unwrap().selected_names.clear();
            if let Some(app) = weak.upgrade() {
                apply_accounts_to_ui(&app, &state);
            }
        });
    }

    // Detail Modal
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_open_account_detail(move |name| {
            let found = state
                .lock()
                .unwrap()
                .all_accounts
                .iter()
                .find(|a| a.name == name)
                .cloned();
            if let (Some(app), Some(acc)) = (weak.upgrade(), found) {
                app.set_detail_account(acc);
                app.set_detail_open(true);
            }
        });
    }

    // Delete Confirm Flow
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_request_single_delete(move |name| {
            let found = state
                .lock()
                .unwrap()
                .all_accounts
                .iter()
                .find(|a| a.name == name)
                .cloned();
            let Some(acc) = found else { return };
            state.lock().unwrap().pending_delete = vec![acc.name.to_string()];
            if let Some(app) = weak.upgrade() {
                app.set_delete_confirm_title(SharedString::from("Hapus Akun?"));
                app.set_delete_confirm_body(SharedString::from(format!(
                    "Akun {} akan dihapus dari daftar tersimpan.",
                    acc.email
                )));
                app.set_delete_confirm_open(true);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_request_bulk_delete(move || {
            let targets: Vec<String> = state.lock().unwrap().selected_names.iter().cloned().collect();
            if targets.is_empty() {
                return;
            }
            let count = targets.len();
            state.lock().unwrap().pending_delete = targets;
            if let Some(app) = weak.upgrade() {
                app.set_delete_confirm_title(SharedString::from(format!("Hapus {} Akun?", count)));
                app.set_delete_confirm_body(SharedString::from(format!(
                    "Sebanyak {} akun terpilih akan dihapus permanen.",
                    count
                )));
                app.set_delete_confirm_open(true);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        app.on_cancel_delete(move || {
            state.lock().unwrap().pending_delete.clear();
            if let Some(app) = weak.upgrade() {
                app.set_delete_confirm_open(false);
            }
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_confirm_delete(move || {
            let targets = std::mem::take(&mut state.lock().unwrap().pending_delete);
            if let Some(app) = weak.upgrade() {
                app.set_delete_confirm_open(false);
            }
            if targets.is_empty() {
                return;
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Menghapus akun...");
                let mut ok = 0usize;
                for t in &targets {
                    let before = store::list_account_names().len();
                    let _ = cmds_basic::cmd_hapus(&[t.clone(), String::from("--yes"), String::from("--quiet")]).await;
                    if store::list_account_names().len() < before {
                        ok += 1;
                    }
                }
                st.lock().unwrap().selected_names.clear();
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                show_toast(w, st, rt2, format!("{} akun berhasil dihapus.", ok), if ok > 0 { 1 } else { 2 });
            });
        });
    }

    // Refresh Balances (terlindung dari klik ganda)
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_refresh_balances(move || {
            if REFRESH_LOCK.swap(true, Ordering::SeqCst) {
                return;
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let names = store::list_account_names();
                let total = names.len();
                if total == 0 {
                    REFRESH_LOCK.store(false, Ordering::SeqCst);
                    show_toast(w, st, rt2, String::from("Belum ada akun tersimpan."), 0);
                    return;
                }
                let w_start = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_start.upgrade() {
                        app.set_is_refreshing(true);
                        app.set_refresh_done(0);
                        app.set_refresh_total(total as i32);
                    }
                });

                let t0 = std::time::Instant::now();
                net::ensure_balance_dns_pinned();
                let handle = cmds_basic::spawn_balance_refresh(names);
                let mut last_done = usize::MAX;
                while handle.done.load(Ordering::Relaxed) < total {
                    let d = handle.done.load(Ordering::Relaxed);
                    if d != last_done {
                        last_done = d;
                        let w_tick = w.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = w_tick.upgrade() {
                                app.set_refresh_done(d as i32);
                            }
                        });
                    }
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }

                let fresh = handle.fresh.lock().unwrap().clone();
                let sorted_names = store::list_account_names();
                let selected = st.lock().unwrap().selected_names.clone();
                let items = build_account_items(&sorted_names, &fresh, &selected);
                let active_now = items
                    .iter()
                    .find(|a| a.is_active)
                    .map(|a| a.name.to_string())
                    .unwrap_or_default();
                {
                    let mut g = st.lock().unwrap();
                    g.all_accounts = items;
                    g.last_known_active = active_now;
                }
                let elapsed = t0.elapsed().as_secs_f32();
                REFRESH_LOCK.store(false, Ordering::SeqCst);
                let w_done = w.clone();
                let st_done = st.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_done.upgrade() {
                        app.set_is_refreshing(false);
                        app.set_refresh_done(total as i32);
                        apply_accounts_to_ui(&app, &st_done);
                        apply_rotation_to_ui(&app);
                    }
                });
                show_toast(w, st, rt2, format!("Kuota {} akun diperbarui ({:.1} dtk).", total, elapsed), 1);
            });
        });
    }

    // Switch Akun (Tanpa Restart / Kunci Model / Restart)
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_hot_switch(move |name| {
            let target = name.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Mengganti akun...");
                let res = cmds_basic::cmd_switch(&[target.clone(), String::from("--no-restart")]).await;
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, format!("Sekarang memakai akun {}.", target), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal ganti akun: {}", e.msg), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_hot_switch_with_model(move |name, model| {
            let target = name.to_string();
            let model_s = model.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Mengganti akun...");
                let res = cmds_basic::cmd_switch(&[target.clone(), String::from("--no-restart")]).await;
                if res.is_ok() {
                    zproc::switch_model_manual(&model_s).await;
                    let _ = rotasi::start(&model_s);
                }
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, format!("Memakai {} · Rotasi {} aktif.", target, model_s), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal ganti akun: {}", e.msg), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_restart_switch(move |name| {
            let target = name.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Mengganti & restart ZCode...");
                let res = cmds_basic::cmd_switch(&[target.clone()]).await;
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, format!("Berpindah ke {} dan ZCode dijalankan ulang.", target), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal ganti akun: {}", e.msg), 3),
                }
            });
        });
    }

    // Capture & Restart ZCode
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_capture_active(move || {
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Mengambil akun dari ZCode...");
                let res = cmds_basic::cmd_capture(&[]).await;
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, String::from("Akun ZCode berhasil disimpan."), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal mengambil akun: {}", e.msg), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_restart_zcode(move || {
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let was_running = zproc::is_zcode_running();
                set_busy(
                    &w,
                    true,
                    if was_running { "Menjalankan ulang ZCode..." } else { "Membuka ZCode..." },
                );
                zproc::restart_zcode().await;
                set_busy(&w, false, "");
                show_toast(
                    w,
                    st,
                    rt2,
                    String::from(if was_running {
                        "ZCode berhasil dibuka ulang."
                    } else {
                        "ZCode berhasil dibuka."
                    }),
                    1,
                );
            });
        });
    }

    // Perawatan Akun
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_refresh_account_session(move |name| {
            let target = name.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Memperbarui token...");
                let res = cmds_login::cmd_refresh(&[target.clone()]).await;
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, format!("Pembaruan token {} selesai.", target), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal memperbarui token: {}", e.msg), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_claim_account(move |name| {
            let target = name.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Mengklaim plan...");
                let res = cmds_klaim::cmd_klaim(&[target.clone()]).await;
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, format!("Klaim plan {} selesai.", target), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Klaim gagal: {}", e.msg), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_activate_account(move |name| {
            let target = name.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Aktivasi ulang akun...");
                store::acquire_login_lock();
                let res = zproc::activate_like_new_pc(&target).await;
                reload_accounts_from_cache(w.clone(), st.clone());
                set_busy(&w, false, "");
                match res {
                    Ok(()) => show_toast(w, st, rt2, format!("Aktivasi ulang {} selesai.", target), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Aktivasi gagal: {}", e.msg), 3),
                }
            });
        });
    }

    // Rotasi Otomatis
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_start_rotation(move |model| {
            let m = model.to_string();
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                set_busy(&w, true, "Menyalakan rotasi...");
                zproc::switch_model_manual(&m).await;
                let res = rotasi::start(&m);
                set_busy(&w, false, "");
                let w_ui = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_ui.upgrade() {
                        apply_rotation_to_ui(&app);
                    }
                });
                match res {
                    Ok(_) => show_toast(w, st, rt2, format!("Rotasi otomatis aktif untuk {}.", m), 1),
                    Err(e) => show_toast(w, st, rt2, format!("Gagal menyalakan rotasi: {}", e), 3),
                }
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_stop_rotation(move || {
            rotasi::matikan();
            if let Some(app) = weak.upgrade() {
                apply_rotation_to_ui(&app);
            }
            show_toast(weak.clone(), state.clone(), rt.clone(), String::from("Rotasi otomatis dimatikan."), 0);
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_set_rotation_model(move |model| {
            let m = model.to_string();
            let was_running = rotasi::berjalan();
            rotasi::ubah_setelan(|s| s.model = m.clone());
            if let Some(app) = weak.upgrade() {
                apply_rotation_to_ui(&app);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                if was_running {
                    zproc::switch_model_manual(&m).await;
                    let _ = rotasi::start(&m);
                }
                let w_ui = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_ui.upgrade() {
                        apply_rotation_to_ui(&app);
                    }
                });
                show_toast(w, st, rt2, format!("Model diatur ke {}.", m), 1);
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_set_rotation_threshold(move |val| {
            let clamped = val.clamp(0, 90);
            rotasi::ubah_setelan(|s| s.threshold_percent = clamped as f64);
            if let Some(app) = weak.upgrade() {
                apply_rotation_to_ui(&app);
            }
            show_toast(
                weak.clone(),
                state.clone(),
                rt.clone(),
                format!("Pindah otomatis diatur ke sisa kuota ≤ {}%.", clamped),
                1,
            );
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_set_rotation_interval(move |val| {
            let clamped = val.clamp(10, 600);
            rotasi::ubah_setelan(|s| s.check_sec = clamped as f64);
            if let Some(app) = weak.upgrade() {
                apply_rotation_to_ui(&app);
            }
            show_toast(
                weak.clone(),
                state.clone(),
                rt.clone(),
                format!("Interval cek diatur ke {} detik.", clamped),
                1,
            );
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_reload_rotation_logs(move || {
            if let Some(app) = weak.upgrade() {
                apply_rotation_to_ui(&app);
                let count = apply_rotation_logs_to_ui(&app);
                let msg = if count == 0 {
                    String::from("Riwayat pergantian masih kosong.")
                } else {
                    format!("Riwayat pergantian dimuat ulang ({} catatan).", count)
                };
                show_toast(weak.clone(), state.clone(), rt.clone(), msg, 1);
            }
        });
    }

}
