// gui/state_sync.rs — Sinkronisasi data akun, rotasi, domain, katalog & subagents ke UI Slint
use super::*;

pub(super) fn fmt_time_hhmm(ms: i64) -> String {
    if ms <= 0 {
        return String::from("—");
    }
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_else(|| String::from("—"))
}

pub(super) fn fmt_reset_hhmm(unix_sec: Option<i64>) -> String {
    let Some(sec) = unix_sec else { return String::new() };
    if sec <= 0 {
        return String::new();
    }
    Local
        .timestamp_opt(sec, 0)
        .single()
        .map(|d| d.format("%d/%m %H:%M").to_string())
        .unwrap_or_default()
}

pub(super) fn fmt_date_ddmm_hhmm(ms: i64) -> String {
    if ms <= 0 {
        return String::from("—");
    }
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%d/%m %H:%M").to_string())
        .unwrap_or_else(|| String::from("—"))
}

pub(super) fn apply_domains_to_ui(app: &AppWindow) {
    let cfg = custom_mail::load_config();
    let blocked_info = cmds_buat::blocked_mail_domains_info();

    let custom_items: Vec<CustomDomainItem> = cfg
        .domains
        .iter()
        .map(|d| {
            let blk = blocked_info
                .iter()
                .find(|(bd, _, _)| bd.eq_ignore_ascii_case(d));
            let (blocked, blocked_text) = match blk {
                Some((_, _, rem)) => (
                    true,
                    format!("Jeda {}", cmds_buat::fmt_cooldown_remaining(*rem)),
                ),
                None => (false, String::new()),
            };
            let (mx_state, mx_text) = match custom_mail::cached_mx_result(d) {
                Some(r) => (if r.ok { 1 } else { 2 }, r.summary),
                None => (0, String::new()),
            };
            CustomDomainItem {
                domain: SharedString::from(d.as_str()),
                blocked,
                blocked_text: SharedString::from(blocked_text),
                mx_state,
                mx_text: SharedString::from(mx_text),
            }
        })
        .collect();

    let blocked_items: Vec<BlockedDomainItem> = blocked_info
        .iter()
        .map(|(d, unlock_ms, rem)| BlockedDomainItem {
            domain: SharedString::from(d.as_str()),
            is_custom: cfg.domains.iter().any(|cd| cd.eq_ignore_ascii_case(d)),
            remaining_text: SharedString::from(cmds_buat::fmt_cooldown_remaining(*rem)),
            unlock_at: SharedString::from(fmt_date_ddmm_hhmm(*unlock_ms)),
        })
        .collect();

    let active_custom = custom_items.iter().filter(|c| !c.blocked).count();
    let total_custom = custom_items.len();
    let imap_ok = cfg.imap_ready();
    let worker_ok = cfg.worker_ready();
    let receiver_ok = cfg.custom_ready();
    let backend_tag = match cfg.active_backend() {
        Some(custom_mail::ReceiverBackend::WorkerApi) => "Worker",
        Some(custom_mail::ReceiverBackend::Imap) => "IMAP",
        _ => "",
    };

    let (summary, summary_kind) = match cfg.mode {
        custom_mail::DomainMode::TmailOnly => (String::from("tmailgo.com"), 0),
        custom_mail::DomainMode::CustomOnly => {
            if total_custom == 0 {
                (String::from("Belum ada domain sendiri"), 2)
            } else if !receiver_ok {
                (format!("{} domain (atur Server Tmail / IMAP)", total_custom), 2)
            } else if active_custom == 0 {
                (String::from("Semua domain sendiri jeda 1 mgg"), 2)
            } else {
                (
                    format!("{}/{} domain sendiri ({})", active_custom, total_custom, backend_tag),
                    1,
                )
            }
        }
        custom_mail::DomainMode::CustomFirst => {
            if total_custom == 0 {
                (String::from("tmailgo.com"), 0)
            } else if !receiver_ok {
                (format!("{} domain (atur Server Tmail / IMAP)", total_custom), 2)
            } else if active_custom == 0 {
                (String::from("Domain sendiri jeda · fallback tmailgo"), 2)
            } else {
                (
                    format!("{}/{} domain sendiri ({})", active_custom, total_custom, backend_tag),
                    1,
                )
            }
        }
        custom_mail::DomainMode::Combined => {
            if total_custom > 0 && receiver_ok {
                (format!("Gabung ({} {} + tmailgo)", active_custom, backend_tag), 1)
            } else if total_custom > 0 {
                (format!("{} domain (atur Server Tmail / IMAP)", total_custom), 2)
            } else {
                (String::from("tmailgo.com"), 0)
            }
        }
    };

    app.set_domain_summary(SharedString::from(summary));
    app.set_domain_summary_kind(summary_kind);
    app.set_blocked_domain_count(blocked_items.len() as i32);
    app.set_domain_mode(cfg.mode.to_ui_index());
    app.set_cf_configured(cfg.cf_ready());
    app.set_cf_ns1(SharedString::from(
        cfg.cf_nameservers.first().map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_cf_ns2(SharedString::from(
        cfg.cf_nameservers.get(1).map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_worker_configured(worker_ok);
    app.set_imap_configured(imap_ok);
    app.set_custom_domains(ModelRc::new(VecModel::from(custom_items)));
    app.set_blocked_domains(ModelRc::new(VecModel::from(blocked_items)));

    let cur_sel = app.get_mb_selected_domain().to_string();
    let still_valid = !cur_sel.is_empty()
        && cfg
            .domains
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&cur_sel));
    if !still_valid {
        let next_dom = cfg.domains.first().cloned().unwrap_or_default();
        app.set_mb_selected_domain(SharedString::from(next_dom));
    }
}

pub(super) fn apply_mailboxes_to_ui(app: &AppWindow) {
    let saved = custom_mail::mailboxes::load_mailboxes();
    let items: Vec<CustomMailboxItem> = saved
        .iter()
        .map(|m| CustomMailboxItem {
            email: SharedString::from(m.email.as_str()),
            password: SharedString::from(m.password.as_str()),
            source: SharedString::from(if m.source == "worker" { "Worker" } else { "IMAP" }),
            created_at: SharedString::from(m.created_at.as_str()),
        })
        .collect();
    app.set_saved_mailboxes(ModelRc::new(VecModel::from(items)));
    let cur = app.get_mb_active_email().to_string();
    let active = saved
        .iter()
        .find(|m| m.email.eq_ignore_ascii_case(&cur))
        .or_else(|| saved.first());
    if let Some(m) = active {
        app.set_mb_active_email(SharedString::from(m.email.as_str()));
        app.set_mb_active_password(SharedString::from(m.password.as_str()));
        app.set_mb_active_source(SharedString::from(if m.source == "worker" {
            "Worker"
        } else {
            "IMAP"
        }));
    } else {
        app.set_mb_active_email(SharedString::new());
        app.set_mb_active_password(SharedString::new());
        app.set_mb_active_source(SharedString::new());
    }
}

pub(super) fn apply_inbox_messages_to_ui(
    app: &AppWindow,
    msgs: &[custom_mail::otp::InboxMessage],
    status: &str,
) {
    let items: Vec<InboxMessageItem> = msgs
        .iter()
        .map(|m| InboxMessageItem {
            id: SharedString::from(m.id.as_str()),
            sender: SharedString::from(m.sender.as_str()),
            subject: SharedString::from(m.subject.as_str()),
            preview: SharedString::from(m.preview.as_str()),
            received_at: SharedString::from(m.received_at.as_str()),
            otp_code: SharedString::from(m.otp_code.as_deref().unwrap_or("")),
            verify_link: SharedString::from(m.verify_link.as_deref().unwrap_or("")),
            verify_label: SharedString::from(m.verify_label.as_deref().unwrap_or("")),
        })
        .collect();
    app.set_inbox_messages(ModelRc::new(VecModel::from(items)));
    app.set_inbox_status_text(SharedString::from(status));
}

pub(super) fn load_imap_fields_to_ui(app: &AppWindow) {
    let cfg = custom_mail::load_config();
    app.set_cf_api_token(SharedString::from(cfg.cf_api_token.clone()));
    app.set_cf_configured(cfg.cf_ready());
    app.set_cf_ns1(SharedString::from(
        cfg.cf_nameservers.first().map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_cf_ns2(SharedString::from(
        cfg.cf_nameservers.get(1).map(|s| s.as_str()).unwrap_or(""),
    ));
    app.set_worker_url(SharedString::from(cfg.worker_url.clone()));
    app.set_worker_api_key(SharedString::from(cfg.worker_api_key.clone()));
    app.set_worker_configured(cfg.worker_ready());
    app.set_imap_host(SharedString::from(cfg.imap_host.clone()));
    app.set_imap_port(SharedString::from(cfg.imap_port.to_string()));
    app.set_imap_user(SharedString::from(cfg.imap_user.clone()));
    app.set_imap_password(SharedString::from(cfg.imap_password.clone()));
    app.set_imap_configured(cfg.imap_ready());
}

pub(super) fn fmt_iso_hhmm(iso: &str) -> String {
    if let Some(ms) = store::parse_iso_ms(iso) {
        return fmt_time_hhmm(ms);
    }
    iso.get(11..16).unwrap_or("—").to_string()
}

/// Terjemahkan alasan rotasi teknis menjadi bahasa singkat yang ramah pengguna.
pub(super) fn humanize_reason(raw: &str) -> String {
    let l = raw.to_lowercase();
    if l.contains("habis") || l.contains("diblokir") || l.contains("exceed") || l.contains("used up") {
        String::from("Kuota habis")
    } else if l.contains("ambang") || l.contains("menipis") || l.contains("<=") || l.contains("tinggal") {
        String::from("Kuota menipis")
    } else if l.contains("401") || l.contains("403") || l.contains("ditolak") || l.contains("token") {
        String::from("Token ditolak")
    } else if l.contains("manual") {
        String::from("Manual")
    } else if raw.trim().is_empty() {
        String::from("Otomatis")
    } else {
        String::from("Otomatis")
    }
}

/// Terjemahkan catatan status akun menjadi label singkat yang jelas.
pub(super) fn humanize_note(raw: &str) -> String {
    let clean = raw.trim().trim_start_matches("<-").trim();
    let l = clean.to_lowercase();
    if clean.is_empty() {
        String::new()
    } else if l.contains("belum ada plan") {
        String::from("Tanpa Plan")
    } else if l.contains("ditolak") || l.contains("401") || l.contains("403") {
        String::from("Perlu Perbaiki")
    } else if l.contains("tidak menjawab") {
        String::from("Koneksi Gagal")
    } else {
        clean.to_string()
    }
}

pub(super) fn classify_log_level(line: &str) -> i32 {
    let lower = line.to_lowercase();
    if line.contains("[x]") || line.contains("[ERR") || lower.contains("gagal") || lower.contains("ditolak") {
        3
    } else if line.contains("[!]") || lower.contains("peringatan") || lower.contains("batas penggunaan") || lower.contains("lewati") {
        2
    } else if line.contains("[OK]") || lower.contains("berhasil") || lower.contains("selesai:") || lower.contains("tersimpan") {
        1
    } else {
        0
    }
}

pub(super) fn build_account_items(
    names: &[String],
    fresh: &HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
    selected: &HashSet<String>,
) -> Vec<AccountItem> {
    let rows = cmds_basic::build_list_struct(names, fresh).unwrap_or_default();
    rows.into_iter()
        .map(|r| {
            let mut glm54_pct = -1.0f32;
            let mut glm54_text = String::from("—");
            let mut flash_pct = -1.0f32;
            let mut flash_text = String::from("—");
            let mut reset_time = String::new();

            if let Some(buckets) = &r.buckets {
                for b in buckets {
                    let lname = b.name.to_lowercase();
                    if lname.contains("5.4") || (lname.contains("5.3") && !lname.contains("flash")) {
                        if let Some(p) = b.percent {
                            glm54_pct = p as f32;
                            glm54_text = taillog::fmt_bucket_pct(Some(p));
                        }
                        if reset_time.is_empty() {
                            reset_time = fmt_reset_hhmm(b.reset_at);
                        }
                    } else if lname.contains("flash") {
                        if let Some(p) = b.percent {
                            flash_pct = p as f32;
                            flash_text = taillog::fmt_bucket_pct(Some(p));
                        }
                        if reset_time.is_empty() {
                            reset_time = fmt_reset_hhmm(b.reset_at);
                        }
                    }
                }
                if glm54_pct < 0.0 && flash_pct < 0.0 {
                    if let Some(first) = buckets.first() {
                        if let Some(p) = first.percent {
                            glm54_pct = p as f32;
                            glm54_text = taillog::fmt_bucket_pct(Some(p));
                        }
                        reset_time = fmt_reset_hhmm(first.reset_at);
                    }
                }
            }

            let raw_note_lower = r.note.to_lowercase();
            let status_kind = if raw_note_lower.contains("ditolak") || raw_note_lower.contains("tidak menjawab") || raw_note_lower.contains("error") {
                2 // bermasalah
            } else if raw_note_lower.contains("belum ada plan") || (glm54_pct < 0.0 && flash_pct < 0.0) {
                1 // tanpa plan
            } else if glm54_pct <= 0.1 && flash_pct <= 0.1 {
                3 // habis
            } else {
                0 // siap pakai
            };

            let friendly_note = if status_kind == 1 {
                String::from("Tanpa Plan")
            } else {
                humanize_note(&r.note)
            };

            let meta = store::load_account_meta_only(&r.name);
            let last_balance = meta
                .get("lastBalanceAt")
                .and_then(|v| v.as_str())
                .map(fmt_iso_hhmm)
                .unwrap_or_default();

            AccountItem {
                index: r.idx as i32,
                name: SharedString::from(&r.name),
                email: SharedString::from(&r.email),
                is_active: r.aktif,
                glm54_pct,
                glm54_text: SharedString::from(&glm54_text),
                flash_pct,
                flash_text: SharedString::from(&flash_text),
                reset_time: SharedString::from(&reset_time),
                note: SharedString::from(&friendly_note),
                status_kind,
                selected: !r.aktif && selected.contains(&r.name),
                device_info: SharedString::new(),
                last_balance: SharedString::from(&last_balance),
            }
        })
        .collect()
}

pub(super) fn load_rotation_logs(limit: usize) -> Vec<RotationLogItem> {
    let lines = rotasi::baca_log_rotasi(limit);
    let mut out = Vec::with_capacity(lines.len());
    for l in lines.into_iter().rev() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l) {
            let at = v.get("at").and_then(|x| x.as_str()).unwrap_or("");
            let time = fmt_iso_hhmm(at);
            let from = v.get("from").and_then(|x| x.as_str()).unwrap_or("—");
            let to = v.get("to").and_then(|x| x.as_str()).unwrap_or("—");
            let reason_raw = v.get("reason").and_then(|x| x.as_str()).unwrap_or("");
            let model = v.get("model").and_then(|x| x.as_str()).unwrap_or("—");
            let result = v.get("result").and_then(|x| x.as_str()).unwrap_or("");
            let ok = !result.to_lowercase().contains("gagal") && !result.to_lowercase().contains("err");
            out.push(RotationLogItem {
                time: SharedString::from(time),
                from_account: SharedString::from(from),
                to_account: SharedString::from(to),
                model: SharedString::from(model),
                reason: SharedString::from(humanize_reason(reason_raw)),
                result: SharedString::from(if ok { "Berhasil" } else { "Gagal" }),
                ok,
            });
        }
    }
    out
}

pub(super) fn filter_mode_label(mode: i32) -> &'static str {
    match mode {
        1 => "Siap",
        2 => "Tanpa Plan",
        3 => "Bermasalah",
        _ => "Semua",
    }
}

pub(super) fn accounts_matching_filter(all: &[AccountItem], mode: i32) -> Vec<AccountItem> {
    all.iter()
        .filter(|acc| match mode {
            1 => acc.status_kind == 0,
            2 => acc.status_kind == 1,
            3 => acc.status_kind == 2 || acc.status_kind == 3,
            _ => true,
        })
        .cloned()
        .collect()
}

pub(super) fn apply_accounts_to_ui(app: &AppWindow, state: &Arc<Mutex<SharedState>>) {
    let st = state.lock().unwrap();
    let total = st.all_accounts.len() as i32;
    let mut ready = 0i32;
    let mut noplan = 0i32;
    let mut err = 0i32;

    let mut active_email = String::from("—");
    let mut active_glm54_pct = -1.0f32;
    let mut active_glm54_text = String::from("—");
    let mut active_flash_pct = -1.0f32;
    let mut active_flash_text = String::from("—");

    let q = st.search_query.trim().to_lowercase();
    let mut filtered: Vec<AccountItem> = Vec::with_capacity(st.all_accounts.len());

    for acc in &st.all_accounts {
        match acc.status_kind {
            0 => ready += 1,
            1 => noplan += 1,
            2 | 3 => err += 1,
            _ => {}
        }
        if acc.is_active {
            active_email = acc.email.to_string();
            active_glm54_pct = acc.glm54_pct;
            active_glm54_text = acc.glm54_text.to_string();
            active_flash_pct = acc.flash_pct;
            active_flash_text = acc.flash_text.to_string();
        }

        let pass_filter = match st.filter_mode {
            1 => acc.status_kind == 0,
            2 => acc.status_kind == 1,
            3 => acc.status_kind == 2 || acc.status_kind == 3,
            _ => true,
        };
        if !pass_filter {
            continue;
        }
        if !q.is_empty() {
            let em = acc.email.to_lowercase();
            let nm = acc.name.to_lowercase();
            let nt = acc.note.to_lowercase();
            if !em.contains(&q) && !nm.contains(&q) && !nt.contains(&q) {
                continue;
            }
        }
        let mut item = acc.clone();
        item.selected = !acc.is_active && st.selected_names.contains(acc.name.as_str());
        filtered.push(item);
    }

    // Tempatkan akun aktif di baris paling atas agar langsung terlihat jelas
    if let Some(pos) = filtered.iter().position(|a| a.is_active) {
        if pos > 0 {
            let active_item = filtered.remove(pos);
            filtered.insert(0, active_item);
        }
    }
    for (i, item) in filtered.iter_mut().enumerate() {
        item.index = (i + 1) as i32;
    }

    let sel_count = st.selected_names.len() as i32;
    drop(st);

    app.set_count_all(total);
    app.set_count_ready(ready);
    app.set_count_noplan(noplan);
    app.set_count_error(err);
    app.set_selected_count(sel_count);

    app.set_active_email(SharedString::from(active_email));
    app.set_active_glm54_pct(active_glm54_pct);
    app.set_active_glm54_text(SharedString::from(active_glm54_text));
    app.set_active_flash_pct(active_flash_pct);
    app.set_active_flash_text(SharedString::from(active_flash_text));

    app.set_accounts(ModelRc::new(VecModel::from(filtered)));
}

pub(super) fn apply_rotation_to_ui(app: &AppWindow) {
    let s = rotasi::setelan_aktif();
    let running = rotasi::berjalan();
    let st = rotasi::status_snapshot();

    let model = st
        .as_ref()
        .map(|x| x.model.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| s.model.clone());
    let threshold = s.threshold_percent;
    let interval = s.check_sec;

    app.set_rotation_running(running);
    app.set_rotation_model(SharedString::from(&model));
    app.set_rotation_threshold(threshold.round() as i32);
    app.set_rotation_interval(interval.round() as i32);

    // Fallback kuota akun aktif saat watcher mati — jangan tampilkan "--" bila data ada!
    let (fallback_pct, fallback_txt) = if model.to_lowercase().contains("flash") {
        (app.get_active_flash_pct(), app.get_active_flash_text())
    } else {
        (app.get_active_glm54_pct(), app.get_active_glm54_text())
    };

    if let Some(st) = st {
        app.set_rotation_started_at(SharedString::from(fmt_time_hhmm(st.started_at_ms)));
        app.set_rotation_active_account(if st.aktif.is_empty() {
            app.get_active_email()
        } else {
            SharedString::from(&st.aktif)
        });
        match st.aktif_percent {
            Some(p) => {
                app.set_rotation_active_pct(p as f32);
                app.set_rotation_active_pct_text(SharedString::from(format!("{:.0}%", p)));
            }
            None => {
                app.set_rotation_active_pct(fallback_pct);
                app.set_rotation_active_pct_text(fallback_txt);
            }
        }
        app.set_rotation_model_ok(st.model_ok);
        let warn = if st.warning.contains("hook failover") {
            String::new()
        } else {
            st.warning.trim().to_string()
        };
        app.set_rotation_warning(SharedString::from(warn));
    } else {
        app.set_rotation_started_at(SharedString::from("—"));
        app.set_rotation_active_account(app.get_active_email());
        app.set_rotation_active_pct(fallback_pct);
        app.set_rotation_active_pct_text(fallback_txt);
        app.set_rotation_model_ok(false);
        app.set_rotation_warning(SharedString::new());
    }
}

pub(super) fn apply_rotation_logs_to_ui(app: &AppWindow) -> usize {
    let logs = load_rotation_logs(50);
    let count = logs.len();
    app.set_rotation_logs(ModelRc::new(VecModel::from(logs)));
    count
}

pub(super) fn show_toast(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>, rt: tokio::runtime::Handle, text: String, kind: i32) {
    let seq = {
        let mut st = state.lock().unwrap();
        st.toast_seq = st.toast_seq.wrapping_add(1);
        st.toast_seq
    };
    let weak_show = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = weak_show.upgrade() {
            app.set_toast_text(SharedString::from(text));
            app.set_toast_kind(kind);
            app.set_toast_visible(true);
        }
    });
    rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(3800)).await;
        let current = state.lock().unwrap().toast_seq;
        if current == seq {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = weak.upgrade() {
                    app.set_toast_visible(false);
                }
            });
        }
    });
}

pub(super) fn set_busy(weak: &Weak<AppWindow>, busy: bool, label: &str) {
    let w = weak.clone();
    let lbl = label.to_string();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = w.upgrade() {
            app.set_is_busy(busy);
            app.set_busy_label(SharedString::from(lbl));
        }
    });
}

// ---------------------------------------------------------------------------
// Katalog MCP / CLI / Skills
// ---------------------------------------------------------------------------

pub(super) fn to_catalog_item(r: &KatalogBaris) -> CatalogItem {
    CatalogItem {
        id: SharedString::from(r.id.as_str()),
        name: SharedString::from(r.nama.as_str()),
        repo: SharedString::from(r.repo.as_str()),
        desc: SharedString::from(r.desc.as_str()),
        tag: SharedString::from(r.tag.as_str()),
        state: r.status.state,
        state_text: SharedString::from(r.status.text.as_str()),
        detail: SharedString::from(r.status.detail.as_str()),
        deps: SharedString::from(r.deps.as_str()),
        has_update: r.has_update,
        update_info: SharedString::from(r.update_info.as_str()),
    }
}

pub(super) fn apply_catalog_to_ui(app: &AppWindow, state: &Arc<Mutex<SharedState>>) {
    let st = state.lock().unwrap();
    let q = st.catalog_search.trim().to_lowercase();
    let filter = st.catalog_filter;

    let build = |tab: integrasi::Tab| -> (Vec<CatalogItem>, i32, i32) {
        let mut total = 0i32;
        let mut installed = 0i32;
        let mut items = Vec::new();
        for r in st.all_catalog.iter().filter(|r| r.tab == tab) {
            total += 1;
            if r.status.state == 1 {
                installed += 1;
            }
            if filter == 1 && r.status.state != 1 {
                continue;
            }
            if !q.is_empty() {
                let hay = format!("{} {} {} {}", r.nama, r.desc, r.repo, r.tag).to_lowercase();
                if !hay.contains(&q) {
                    continue;
                }
            }
            items.push(to_catalog_item(r));
        }
        (items, total, installed)
    };

    let (mcp, mcp_t, mcp_n) = build(integrasi::Tab::Mcp);
    let (cli, cli_t, cli_n) = build(integrasi::Tab::Cli);
    let (skill, skill_t, skill_n) = build(integrasi::Tab::Skill);
    app.set_mcp_items(ModelRc::new(VecModel::from(mcp)));
    app.set_cli_items(ModelRc::new(VecModel::from(cli)));
    app.set_skill_items(ModelRc::new(VecModel::from(skill)));
    app.set_mcp_total(mcp_t);
    app.set_cli_total(cli_t);
    app.set_skill_total(skill_t);
    app.set_mcp_installed(mcp_n);
    app.set_cli_installed(cli_n);
    app.set_skill_installed(skill_n);
    if app.get_catalog_detail_open() {
        let cur_id = app.get_catalog_detail_item().id;
        if let Some(updated) = st.all_catalog.iter().find(|r| r.id == cur_id.as_str()).map(to_catalog_item) {
            app.set_catalog_detail_item(updated);
        }
    }
}

/// Ekstrak `(label_pill, persen_0_100_atau_neg1, sedang_mengunduh)` dari teks progres instalasi.
pub(super) fn parse_catalog_progress(s: &str, pasang: bool) -> (String, i32, bool) {
    if !pasang {
        return (String::from("Menghapus…"), -1, false);
    }
    let low = s.to_lowercase();
    let pct: i32 = {
        let mut found = -1;
        let bytes = s.as_bytes();
        for i in 0..bytes.len() {
            if bytes[i] == b'%' && i > 0 {
                let mut start = i;
                while start > 0 && bytes[start - 1].is_ascii_digit() {
                    start -= 1;
                }
                if start < i {
                    if let Ok(n) = s[start..i].parse::<i32>() {
                        if (0..=100).contains(&n) {
                            found = n;
                        }
                    }
                }
            }
        }
        found
    };
    let downloading = low.contains("mengunduh")
        || low.contains("downloading")
        || low.contains("unduh")
        || low.contains("fetching");

    if downloading {
        if pct >= 0 {
            return (format!("Unduh {pct}%"), pct, true);
        }
        // Ambil ukuran seperti "40.6MiB" atau "48.2 MB" bila ada agar progres langsung terlihat.
        let mut size_tok: Option<String> = None;
        let tokens: Vec<&str> = s
            .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '[' | ']'))
            .filter(|t| !t.is_empty())
            .collect();
        for idx in 0..tokens.len() {
            let t = tokens[idx];
            let tl = t.to_lowercase();
            if (tl.ends_with("mb") || tl.ends_with("mib") || tl.ends_with("gb") || tl.ends_with("gib"))
                && t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
            {
                size_tok = Some(t.to_string());
                break;
            }
            if matches!(tl.as_str(), "mb" | "mib" | "gb" | "gib") && idx > 0 {
                let prev = tokens[idx - 1];
                if prev.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    size_tok = Some(format!("{prev} {t}"));
                    break;
                }
            }
        }
        let label = size_tok.unwrap_or_else(|| String::from("Mengunduh…"));
        return (label, -1, true);
    }

    if low.contains("ekstrak") || low.contains("extract") {
        return (String::from("Ekstrak…"), pct, false);
    }
    if low.contains("kompilasi") || low.contains("ompilasi") || low.contains("compiling") {
        return (String::from("Kompilasi…"), pct, false);
    }
    if low.contains("menyiapkan") || low.contains("memeriksa") {
        return (String::from("Menyiapkan…"), pct, false);
    }
    if pct >= 0 {
        return (format!("Proses {pct}%"), pct, false);
    }
    (String::from("Memasang…"), -1, false)
}

/// Hitung status seluruh katalog di thread latar lalu cek pembaruan online secara paralel.
pub(super) fn refresh_katalog(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>, cek_online: bool) {
    if KATALOG_LOADING.swap(true, Ordering::SeqCst) {
        return;
    }
    let wl = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = wl.upgrade() {
            app.set_catalog_loading(true);
        }
    });
    std::thread::spawn(move || {
        let prev_updates: std::collections::HashMap<String, (bool, String)> = {
            let st = state.lock().unwrap();
            st.all_catalog
                .iter()
                .map(|r| (r.id.clone(), (r.has_update, r.update_info.clone())))
                .collect()
        };
        let rows: Vec<KatalogBaris> = integrasi::katalog()
            .iter()
            .map(|e| {
                let status = integrasi::status(e);
                let (has_update, update_info) = if status.state == 1 {
                    prev_updates.get(e.id).cloned().unwrap_or_default()
                } else {
                    (false, String::new())
                };
                KatalogBaris {
                    tab: e.tab,
                    id: e.id.to_string(),
                    nama: e.nama.to_string(),
                    repo: e.repo.to_string(),
                    desc: e.desc.to_string(),
                    tag: e.tag.to_string(),
                    status,
                    deps: integrasi::prasyarat_ringkas(e),
                    has_update,
                    update_info,
                }
            })
            .collect();
        let ada_terpasang = rows.iter().any(|r| r.status.state == 1);
        KATALOG_LOADING.store(false, Ordering::SeqCst);
        {
            state.lock().unwrap().all_catalog = rows;
        }
        let w_ui = weak.clone();
        let st_ui = state.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = w_ui.upgrade() else { return };
            apply_catalog_to_ui(&app, &st_ui);
            app.set_catalog_loading(false);
        });

        // Pengecekan pembaruan online di latar belakang (paralel, non-blocking, throttle 60 detik bila bukan manual).
        if !ada_terpasang {
            return;
        }
        let now_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let last_sec = KATALOG_LAST_UPDATE_CHECK.load(Ordering::SeqCst);
        if !cek_online && last_sec > 0 && now_sec.saturating_sub(last_sec) < 60 {
            return;
        }
        KATALOG_LAST_UPDATE_CHECK.store(now_sec, Ordering::SeqCst);
        let gen = KATALOG_UPDATE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let hasil = integrasi::cek_semua_update();
        if KATALOG_UPDATE_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        let map: std::collections::HashMap<String, integrasi::InfoUpdate> = hasil.into_iter().collect();
        {
            let mut st = state.lock().unwrap();
            for r in &mut st.all_catalog {
                if r.status.state == 1 {
                    if let Some(info) = map.get(&r.id) {
                        r.has_update = info.tersedia;
                        r.update_info = info.label.clone();
                    }
                } else {
                    r.has_update = false;
                    r.update_info.clear();
                }
            }
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            apply_catalog_to_ui(&app, &state);
        });
    });
}

/// Jalankan install / hapus satu item katalog di thread latar (satu job sekaligus).
pub(super) fn katalog_job(
    weak: Weak<AppWindow>,
    state: Arc<Mutex<SharedState>>,
    rt: tokio::runtime::Handle,
    id: String,
    pasang: bool,
) {
    if KATALOG_BUSY.swap(true, Ordering::SeqCst) {
        show_toast(weak, state, rt, String::from("Masih ada proses katalog yang sedang berjalan."), 2);
        return;
    }
    let sedang_update = pasang
        && state
            .lock()
            .unwrap()
            .all_catalog
            .iter()
            .any(|r| r.id == id && r.has_update);
    if let Some(app) = weak.upgrade() {
        app.set_catalog_busy_id(SharedString::from(id.as_str()));
        app.set_catalog_progress(SharedString::from(if !pasang {
            "Menghapus…"
        } else if sedang_update {
            "Memperbarui ke versi terbaru…"
        } else {
            "Menyiapkan instalasi…"
        }));
        app.set_catalog_progress_badge(SharedString::from(if !pasang {
            "Menghapus…"
        } else if sedang_update {
            "Memperbarui…"
        } else {
            "Menyiapkan…"
        }));
        app.set_catalog_progress_pct(-1);
        app.set_catalog_progress_downloading(pasang);
    }
    std::thread::spawn(move || {
        let log = move |s: &str| {
            logging::log_info_quiet(&format!("[integrasi] {s}"));
        };
        let wp = weak.clone();
        let progress = move |s: &str| {
            let w = wp.clone();
            let s = s.to_string();
            let (badge, pct, dl) = parse_catalog_progress(&s, pasang);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = w.upgrade() {
                    app.set_catalog_progress(SharedString::from(s));
                    app.set_catalog_progress_badge(SharedString::from(badge));
                    app.set_catalog_progress_pct(pct);
                    app.set_catalog_progress_downloading(dl);
                }
            });
        };
        let cx = integrasi::Ctx { log: &log, progress: &progress };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if pasang {
                integrasi::pasang(&id, &cx)
            } else {
                integrasi::hapus(&id, &cx)
            }
        }))
        .unwrap_or_else(|_| Err(String::from("Terjadi kesalahan internal saat memproses.")));
        KATALOG_BUSY.store(false, Ordering::SeqCst);
        let wb = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = wb.upgrade() {
                app.set_catalog_busy_id(SharedString::new());
                app.set_catalog_progress(SharedString::new());
                app.set_catalog_progress_badge(SharedString::new());
                app.set_catalog_progress_pct(-1);
            }
        });
        match res {
            Ok(msg) => {
                logging::log_info_quiet(&format!("[integrasi] OK {id}: {msg}"));
                {
                    let mut st = state.lock().unwrap();
                    if let Some(r) = st.all_catalog.iter_mut().find(|r| r.id == id) {
                        r.has_update = false;
                        r.update_info.clear();
                    }
                }
                show_toast(weak.clone(), state.clone(), rt, msg, 1);
            }
            Err(e) => {
                logging::log_info_quiet(&format!("[integrasi] GAGAL {id}: {e}"));
                show_toast(weak.clone(), state.clone(), rt, e, 3);
            }
        }
        refresh_katalog(weak, state, true);
    });
}

// ---------------------------------------------------------------------------
// Subagents ZCode (Built-in)
// ---------------------------------------------------------------------------

pub(super) fn apply_subagents_to_ui(app: &AppWindow) {
    let Ok(list) = subagents::load_builtin() else { return };
    let builtins: Vec<BuiltInSubagentItem> = list
        .into_iter()
        .map(|b| BuiltInSubagentItem {
            name: SharedString::from(b.name),
            desc: SharedString::from(b.description),
            tools_label: SharedString::from(b.tools_label),
            color: SharedString::from(b.color),
            model_mode: SharedString::from(b.model_mode),
            reasoning: SharedString::from(b.reasoning),
            summary: SharedString::from(b.summary),
            auto_count: b.auto_count,
        })
        .collect();
    app.set_subagent_builtins(ModelRc::new(VecModel::from(builtins)));
}

pub(super) fn reload_accounts_from_cache(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>) {
    let selected = state.lock().unwrap().selected_names.clone();
    let names = store::list_account_names();
    let items = build_account_items(&names, &HashMap::new(), &selected);
    let active_now = items
        .iter()
        .find(|a| a.is_active)
        .map(|a| a.name.to_string())
        .unwrap_or_default();
    {
        let mut st = state.lock().unwrap();
        st.all_accounts = items;
        st.last_known_active = active_now;
        let existing: HashSet<String> = names.into_iter().collect();
        let active_name = st.last_known_active.clone();
        st.selected_names.retain(|n| existing.contains(n) && n != &active_name);
    }
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = weak.upgrade() {
            apply_accounts_to_ui(&app, &state);
            apply_rotation_to_ui(&app);
        }
    });
}

pub(super) fn show_ip_limit_popup_if_exhausted(
    app: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    ip: &str,
    used: u64,
    rem: usize,
) {
    if rem > 0 || std::env::var("ZR_TEST_PROMPT").is_ok() {
        return;
    }
    let can_open = !app.get_create_running()
        && !app.get_detail_open()
        && !app.get_delete_confirm_open()
        && state.lock().unwrap().pending_prompt.is_none();
    if !can_open {
        return;
    }
    state.lock().unwrap().ip_limit_popup_open = true;
    app.set_prompt_title(SharedString::from("Ganti IP Diperlukan — Batas 5 Akun Tercapai"));
    app.set_prompt_message(SharedString::from(format!(
        "IP Anda ({}) sudah dipakai membuat {}/5 akun.\n\nSetiap IP hanya bisa dipakai maksimal 5 akun — wajib ganti IP dulu (pindah server VPN atau aktifkan/matikan mode pesawat di hotspot), lalu klik Periksa Ulang.",
        ip, used
    )));
    app.set_prompt_input(SharedString::new());
    app.set_prompt_show_input(false);
    app.set_prompt_is_alert(true);
    app.set_prompt_ok_label(SharedString::from("Periksa Ulang"));
    app.set_prompt_cancel_label(SharedString::from("Tutup"));
    app.set_prompt_open(true);
}

pub(super) fn spawn_check_ip(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>, rt: tokio::runtime::Handle, with_toast: bool) {
    let w = weak.clone();
    let st = state.clone();
    let rt2 = rt.clone();
    rt.spawn(async move {
        let w_start = w.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = w_start.upgrade() {
                app.set_create_ip_checking(true);
            }
        });
        let res = cmds_buat::check_ip_quota_status().await;
        let w_end = w.clone();
        match res {
            Some((ip, used, rem)) => {
                let ip_toast = ip.clone();
                let was_popup_open = st.lock().unwrap().ip_limit_popup_open;
                let st_ui = st.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_end.upgrade() {
                        app.set_create_ip_checking(false);
                        app.set_create_ip_checked(true);
                        app.set_create_ip(SharedString::from(ip.clone()));
                        app.set_create_ip_used(used as i32);
                        app.set_create_ip_remaining(rem as i32);
                        if rem > 0 {
                            let mut g = st_ui.lock().unwrap();
                            if g.ip_limit_popup_open {
                                g.ip_limit_popup_open = false;
                                app.set_prompt_open(false);
                            }
                        } else if st_ui.lock().unwrap().ip_limit_popup_open && app.get_active_tab() == TAB_TAMBAH_AKUN {
                            show_ip_limit_popup_if_exhausted(&app, &st_ui, &ip, used, rem);
                        }
                    }
                });
                if rem > 0 && was_popup_open {
                    show_toast(
                        w,
                        st,
                        rt2,
                        format!("IP baru siap: {} ({} dari 5 slot tersedia).", ip_toast, rem),
                        1,
                    );
                } else if with_toast {
                    show_toast(
                        w,
                        st,
                        rt2,
                        if rem > 0 {
                            format!("IP {}: tersedia {} dari 5 slot.", ip_toast, rem)
                        } else {
                            format!("IP masih sama ({}) — wajib ganti IP terlebih dahulu.", ip_toast)
                        },
                        if rem > 0 { 1 } else { 2 },
                    );
                }
            }
            None => {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = w_end.upgrade() {
                        app.set_create_ip_checking(false);
                        app.set_create_ip(SharedString::from("Tidak terhubung"));
                    }
                });
                if with_toast {
                    show_toast(w, st, rt2, String::from("Gagal cek IP. Periksa koneksi internet Anda."), 3);
                }
            }
        }
    });
}

