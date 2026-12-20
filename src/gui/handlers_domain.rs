// gui/handlers_domain.rs — Callback Kelola Domain, Server Tmail (Cloudflare Worker) & Detail Koneksi
use super::*;

fn apply_domain_detail_to_ui(app: &AppWindow, info: &custom_mail::dns::DomainConnectionInfo) {
    if !app
        .get_domain_detail_name()
        .as_str()
        .eq_ignore_ascii_case(&info.domain)
    {
        return;
    }
    app.set_domain_detail_loading(false);
    app.set_domain_detail_ready(info.ready);
    app.set_domain_detail_ns1(SharedString::from(
        info.ns_hosts.first().map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_domain_detail_ns2(SharedString::from(
        info.ns_hosts.get(1).map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_domain_detail_mx(SharedString::from(info.mx_hosts.join(", ")));
    app.set_domain_detail_current_ns(SharedString::from(info.ns_hosts.join(", ")));
    app.set_domain_detail_ref_domain(SharedString::from(info.ref_domain.as_str()));
    app.set_domain_detail_ref_ns1(SharedString::from(
        info.ref_ns_hosts.first().map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_domain_detail_ref_ns2(SharedString::from(
        info.ref_ns_hosts.get(1).map(|s| s.as_str()).unwrap_or(""),
    ));
    if !info.worker_url.is_empty() && app.get_worker_url().is_empty() {
        app.set_worker_url(SharedString::from(info.worker_url.as_str()));
    }
    apply_domains_to_ui(app);
}

pub(super) fn open_domain_detail_and_inspect(
    weak: &Weak<AppWindow>,
    rt: &tokio::runtime::Handle,
    domain: String,
) {
    if let Some(app) = weak.upgrade() {
        app.set_domain_detail_name(SharedString::from(&domain));
        app.set_domain_detail_loading(true);
        app.set_domain_detail_ready(
            custom_mail::cached_mx_result(&domain)
                .map(|r| r.ok)
                .unwrap_or(false),
        );
        app.set_domain_detail_open(true);
    }
    let w = weak.clone();
    rt.spawn(async move {
        let info = custom_mail::dns::inspect_domain_connection(&domain).await;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = w.upgrade() {
                apply_domain_detail_to_ui(&app, &info);
            }
        });
    });
}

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
                load_worker_fields_to_ui(&app);
                app.set_domain_connecting(SharedString::new());
                app.set_domain_detail_open(false);
                app.set_domain_detail_loading(false);
                app.set_cf_status_text(SharedString::new());
                app.set_cf_status_kind(0);
                app.set_worker_status_text(SharedString::new());
                app.set_worker_status_kind(0);
                app.set_domain_modal_open(true);
            }
            // Cek status domain yang belum ada di cache secara senyap agar tombol Hubungkan langsung akurat
            let doms_to_check: Vec<String> = custom_mail::load_config()
                .domains
                .into_iter()
                .filter(|d| custom_mail::cached_mx_result(d).is_none())
                .collect();
            if !doms_to_check.is_empty() {
                let w_mx = weak.clone();
                rt.spawn(async move {
                    for d in doms_to_check {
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
            let _ = &state;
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
                    format!("Semua {} domain sudah siap dipakai.", total)
                } else {
                    format!("{}/{} domain siap dipakai ({} belum terhubung).", ok_cnt, total, total - ok_cnt)
                };
                show_toast(w, st, rt2, msg, if ok_cnt == total { 1 } else { 2 });
            });
        });
    }
    {
        let weak = app.as_weak();
        let rt = rt.clone();
        app.on_domain_connect(move |dom| {
            let d = dom.trim().to_string();
            if d.is_empty() {
                return;
            }
            open_domain_detail_and_inspect(&weak, &rt, d);
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_detail_recheck(move |dom| {
            let d = dom.trim().to_string();
            if d.is_empty() {
                return;
            }
            if let Some(app) = weak.upgrade() {
                app.set_domain_detail_loading(true);
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let mut info = custom_mail::dns::inspect_domain_connection(&d).await;
                if !info.ready && custom_mail::load_config().cf_ready() {
                    let _ = custom_mail::cf_api::provision_single_domain_auto(&d).await;
                    info = custom_mail::dns::inspect_domain_connection(&d).await;
                }
                let ready = info.ready;
                let dom_lbl = info.domain.clone();
                let w_ui = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_ui.upgrade() {
                        apply_domain_detail_to_ui(&app, &info);
                    }
                });
                let (msg, kind) = if ready {
                    (format!("{} sudah terhubung & siap dipakai!", dom_lbl), 1)
                } else {
                    (
                        format!(
                            "{} belum terhubung. Pastikan 2 Nameserver Cloudflare sudah dipasang di penyedia domain.",
                            dom_lbl
                        ),
                        2,
                    )
                };
                show_toast(w, st, rt2, msg, kind);
            });
        });
    }
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_domain_detail_auto_connect(move |dom| {
            let d = dom.trim().to_string();
            if d.is_empty() {
                return;
            }
            let cfg = custom_mail::load_config();
            if !cfg.cf_ready() {
                if let Some(app) = weak.upgrade() {
                    app.set_domain_detail_open(false);
                    app.set_domain_modal_tab(1);
                    app.set_cf_status_text(SharedString::from(format!(
                        "Tempel kunci Cloudflare di atas lalu klik Aktifkan agar {} otomatis terhubung.",
                        d
                    )));
                    app.set_cf_status_kind(0);
                }
                show_toast(
                    weak.clone(),
                    state.clone(),
                    rt.clone(),
                    format!("Masukkan kunci Cloudflare sekali di tab Koneksi untuk menghubungkan {}.", d),
                    0,
                );
                return;
            }
            if let Some(app) = weak.upgrade() {
                app.set_domain_connecting(SharedString::from(&d));
            }
            let w = weak.clone();
            let st = state.clone();
            let rt2 = rt.clone();
            rt.spawn(async move {
                let prov = custom_mail::cf_api::provision_single_domain_auto(&d).await;
                let info = custom_mail::dns::inspect_domain_connection(&d).await;
                let ready = info.ready;
                let w_ui = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_ui.upgrade() {
                        app.set_domain_connecting(SharedString::new());
                        apply_domain_detail_to_ui(&app, &info);
                    }
                });
                match prov {
                    Ok(res) => {
                        let (msg, kind) = if ready && res.catch_all_ready {
                            (format!("{} sudah terhubung & siap dipakai!", d), 1)
                        } else if !res.name_servers.is_empty() {
                            (
                                format!(
                                    "{} terdaftar di Cloudflare. Salin 2 Nameserver di bawah ke penyedia domain lalu klik Cek Status.",
                                    d
                                ),
                                2,
                            )
                        } else {
                            (format!("{}: {}", d, res.note), 2)
                        };
                        show_toast(w, st, rt2, msg, kind);
                    }
                    Err(e) => {
                        show_toast(w, st, rt2, format!("Gagal menghubungkan {}: {}", d, e), 3);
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
                String::from("Buat Custom Token di Cloudflare dengan izin: Account Settings (Read), Workers Scripts (Edit), Workers KV (Edit), Zone (Edit), Zone Settings (Edit), DNS (Edit), dan Email Routing Rules (Edit)."),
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
                        "Tempel kunci Cloudflare dulu — klik Ambil Kunci di kanan atas.",
                    ));
                    app.set_cf_status_kind(2);
                }
                return;
            }
            if let Some(app) = weak.upgrade() {
                app.set_cf_busy(true);
                app.set_cf_status_text(SharedString::from(
                    "Menghubungkan Cloudflare & mengaktifkan semua domain Anda...",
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
                                "Alamat server dikosongkan.",
                            ));
                            app.set_worker_status_kind(2);
                        } else {
                            app.set_worker_status_text(SharedString::from(
                                "Pengaturan koneksi tersimpan.",
                            ));
                            app.set_worker_status_kind(1);
                        }
                    }
                    show_toast(
                        weak.clone(),
                        state.clone(),
                        rt.clone(),
                        String::from("Pengaturan koneksi berhasil disimpan."),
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
                    "Mengecek koneksi penerima email...",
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
