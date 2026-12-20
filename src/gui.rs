// gui.rs — Native Desktop GUI Controller (Slint + Full Rust)

use crate::cmds_basic;
use crate::cmds_buat;
use crate::cmds_klaim;
use crate::cmds_login;
use crate::custom_mail;
use crate::integrasi;
use crate::logging;
use crate::net;
use crate::rotasi;
use crate::store;
use crate::subagents;
use crate::taillog;
use crate::winutil;
use crate::zproc;

use chrono::{Local, TimeZone};
use slint::winit_030::winit::event::{ElementState, WindowEvent as WinitWindowEvent};
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::winit_030::winit::window::ResizeDirection;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

const MAX_LIVE_LOGS: usize = 300;
const TAB_TAMBAH_AKUN: i32 = 1;
static REFRESH_LOCK: AtomicBool = AtomicBool::new(false);
static KATALOG_BUSY: AtomicBool = AtomicBool::new(false);
static KATALOG_LOADING: AtomicBool = AtomicBool::new(false);
static KATALOG_UPDATE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static KATALOG_LAST_UPDATE_CHECK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone)]
struct PendingPrompt {
    kind: PromptKind,
    tx: mpsc::Sender<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptKind {
    IpRetry,
    YesNo,
    Text,
}

fn parse_prompt_spec(q: &str) -> (PromptKind, String, String, String, String, bool, bool) {
    let q_trim = q.trim();
    if let Some(rest) = q_trim.strip_prefix("IP_RETRY::") {
        let (title, msg) = match rest.split_once("||") {
            Some((t, m)) => (t.trim(), m.trim()),
            None => ("Ganti IP Diperlukan", rest.trim()),
        };
        return (
            PromptKind::IpRetry,
            if title.is_empty() {
                String::from("Ganti IP Diperlukan")
            } else {
                title.to_string()
            },
            msg.to_string(),
            String::from("Periksa Ulang"),
            String::from("Batalkan"),
            false,
            true,
        );
    }
    if q_trim.contains("Periksa ulang") || q_trim.contains("[B]") {
        (
            PromptKind::IpRetry,
            String::from("Ganti IP Diperlukan"),
            String::from(
                "Batas 5 akun per IP tercapai atau koneksi terputus.\nGanti IP lewat VPN atau hotspot / mode pesawat, lalu klik Periksa Ulang.",
            ),
            String::from("Periksa Ulang"),
            String::from("Batalkan"),
            false,
            true,
        )
    } else if q_trim.contains("[Y/n]") || q_trim.contains("[y/N]") {
        (
            PromptKind::YesNo,
            String::from("Konfirmasi"),
            q_trim.to_string(),
            String::from("Ya"),
            String::from("Tidak"),
            false,
            false,
        )
    } else {
        (
            PromptKind::Text,
            String::from("Masukkan Data"),
            q_trim.to_string(),
            String::from("Lanjutkan"),
            String::from("Batal"),
            true,
            false,
        )
    }
}

#[derive(Clone)]
struct KatalogBaris {
    tab: integrasi::Tab,
    id: String,
    nama: String,
    repo: String,
    desc: String,
    tag: String,
    status: integrasi::Status,
    deps: String,
    has_update: bool,
    update_info: String,
}

struct SharedState {
    all_accounts: Vec<AccountItem>,
    search_query: String,
    filter_mode: i32,
    all_catalog: Vec<KatalogBaris>,
    catalog_search: String,
    catalog_filter: i32,
    last_tab: i32,
    bulk_mode: bool,
    selected_names: HashSet<String>,
    pending_delete: Vec<String>,
    pending_prompt: Option<PendingPrompt>,
    toast_seq: u64,
    last_known_active: String,
    ip_limit_popup_open: bool,
    create_starting: bool,
}

impl SharedState {
    fn new() -> Self {
        Self {
            all_accounts: Vec::new(),
            search_query: String::new(),
            filter_mode: 0,
            all_catalog: Vec::new(),
            catalog_search: String::new(),
            catalog_filter: 0,
            last_tab: 0,
            bulk_mode: false,
            selected_names: HashSet::new(),
            pending_delete: Vec::new(),
            pending_prompt: None,
            toast_seq: 0,
            last_known_active: String::new(),
            ip_limit_popup_open: false,
            create_starting: false,
        }
    }
}

struct CreateStartGuard(Arc<Mutex<SharedState>>);

impl Drop for CreateStartGuard {
    fn drop(&mut self) {
        self.0.lock().unwrap().create_starting = false;
    }
}

fn fmt_time_hhmm(ms: i64) -> String {
    if ms <= 0 {
        return String::from("—");
    }
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_else(|| String::from("—"))
}

fn fmt_reset_hhmm(unix_sec: Option<i64>) -> String {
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

fn fmt_date_ddmm_hhmm(ms: i64) -> String {
    if ms <= 0 {
        return String::from("—");
    }
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%d/%m %H:%M").to_string())
        .unwrap_or_else(|| String::from("—"))
}

fn apply_domains_to_ui(app: &AppWindow) {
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

    let (summary, summary_kind) = match cfg.mode {
        custom_mail::DomainMode::TmailOnly => (String::from("tmailgo.com"), 0),
        custom_mail::DomainMode::CustomOnly => {
            if total_custom == 0 {
                (String::from("Belum ada domain sendiri"), 2)
            } else if !imap_ok {
                (format!("{} domain (atur IMAP)", total_custom), 2)
            } else if active_custom == 0 {
                (String::from("Semua domain sendiri jeda 1 mgg"), 2)
            } else {
                (format!("{}/{} domain sendiri aktif", active_custom, total_custom), 1)
            }
        }
        custom_mail::DomainMode::CustomFirst => {
            if total_custom == 0 {
                (String::from("tmailgo.com"), 0)
            } else if !imap_ok {
                (format!("{} domain (atur IMAP)", total_custom), 2)
            } else if active_custom == 0 {
                (String::from("Domain sendiri jeda · fallback tmailgo"), 2)
            } else {
                (format!("{}/{} domain sendiri aktif", active_custom, total_custom), 1)
            }
        }
        custom_mail::DomainMode::Combined => {
            if total_custom > 0 && imap_ok {
                (format!("Gabung ({} sendiri + tmailgo)", active_custom), 1)
            } else if total_custom > 0 {
                (format!("{} domain (atur IMAP)", total_custom), 2)
            } else {
                (String::from("tmailgo.com"), 0)
            }
        }
    };

    app.set_domain_summary(SharedString::from(summary));
    app.set_domain_summary_kind(summary_kind);
    app.set_blocked_domain_count(blocked_items.len() as i32);
    app.set_domain_mode(cfg.mode.to_ui_index());
    app.set_imap_configured(imap_ok);
    app.set_custom_domains(ModelRc::new(VecModel::from(custom_items)));
    app.set_blocked_domains(ModelRc::new(VecModel::from(blocked_items)));
}

fn load_imap_fields_to_ui(app: &AppWindow) {
    let cfg = custom_mail::load_config();
    let ready = cfg.imap_ready();
    app.set_imap_host(SharedString::from(cfg.imap_host));
    app.set_imap_port(SharedString::from(cfg.imap_port.to_string()));
    app.set_imap_user(SharedString::from(cfg.imap_user));
    app.set_imap_password(SharedString::from(cfg.imap_password));
    app.set_imap_configured(ready);
}

fn fmt_iso_hhmm(iso: &str) -> String {
    if let Some(ms) = store::parse_iso_ms(iso) {
        return fmt_time_hhmm(ms);
    }
    iso.get(11..16).unwrap_or("—").to_string()
}

/// Terjemahkan alasan rotasi teknis menjadi bahasa singkat yang ramah pengguna.
fn humanize_reason(raw: &str) -> String {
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
fn humanize_note(raw: &str) -> String {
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

fn classify_log_level(line: &str) -> i32 {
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

fn build_account_items(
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

fn load_rotation_logs(limit: usize) -> Vec<RotationLogItem> {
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

fn filter_mode_label(mode: i32) -> &'static str {
    match mode {
        1 => "Siap",
        2 => "Tanpa Plan",
        3 => "Bermasalah",
        _ => "Semua",
    }
}

fn accounts_matching_filter(all: &[AccountItem], mode: i32) -> Vec<AccountItem> {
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

fn apply_accounts_to_ui(app: &AppWindow, state: &Arc<Mutex<SharedState>>) {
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

fn apply_rotation_to_ui(app: &AppWindow) {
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

fn apply_rotation_logs_to_ui(app: &AppWindow) -> usize {
    let logs = load_rotation_logs(50);
    let count = logs.len();
    app.set_rotation_logs(ModelRc::new(VecModel::from(logs)));
    count
}

fn show_toast(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>, rt: tokio::runtime::Handle, text: String, kind: i32) {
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

fn set_busy(weak: &Weak<AppWindow>, busy: bool, label: &str) {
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

fn to_catalog_item(r: &KatalogBaris) -> CatalogItem {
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

fn apply_catalog_to_ui(app: &AppWindow, state: &Arc<Mutex<SharedState>>) {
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
fn parse_catalog_progress(s: &str, pasang: bool) -> (String, i32, bool) {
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
fn refresh_katalog(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>, cek_online: bool) {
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
fn katalog_job(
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

fn apply_subagents_to_ui(app: &AppWindow) {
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

fn reload_accounts_from_cache(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>) {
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

fn show_ip_limit_popup_if_exhausted(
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

fn spawn_check_ip(weak: Weak<AppWindow>, state: Arc<Mutex<SharedState>>, rt: tokio::runtime::Handle, with_toast: bool) {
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

#[cfg(windows)]
fn enable_windows_dark_titlebar() {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};

    #[link(name = "dwmapi", kind = "raw-dylib")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: HWND,
            dw_attribute: u32,
            pv_attribute: *const core::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let my_pid = lparam.0 as u32;
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == my_pid && IsWindowVisible(hwnd).as_bool() {
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(hwnd, 20, &dark as *const i32 as *const core::ffi::c_void, 4);
            let _ = DwmSetWindowAttribute(hwnd, 19, &dark as *const i32 as *const core::ffi::c_void, 4);
            // Windows 11 rounded corners + subtle border for frameless window
            let round_pref: i32 = 2; // DWMWCP_ROUND
            let _ = DwmSetWindowAttribute(hwnd, 33, &round_pref as *const i32 as *const core::ffi::c_void, 4);
            let border_bgr: u32 = 0x0032_2E2E; // #2E2E32
            let _ = DwmSetWindowAttribute(hwnd, 34, &border_bgr as *const u32 as *const core::ffi::c_void, 4);
            winutil::apply_window_icon(hwnd);
        }
        BOOL(1)
    }

    std::thread::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(80));
            unsafe {
                let pid = GetCurrentProcessId();
                let _ = EnumWindows(Some(enum_proc), LPARAM(pid as isize));
            }
        }
    });
}

#[cfg(not(windows))]
fn enable_windows_dark_titlebar() {}

/// Hitung ukuran awal jendela paling ringkas namun nyaman & proporsional
/// sesuai area kerja monitor (sudah dikurangi taskbar & disesuaikan DPI):
/// - Laptop 13–14" (1366x768 @100% atau 1080p @150% -> ~1280x672): ~760 x 500
/// - Laptop 15–16" (1080p @125% -> ~1536x816): ~795 x 535
/// - Monitor 1080p @100% (1920x1032): ~825 x 555
/// - Monitor 2K/4K (>2000px): ~860–900 x 560–600
/// Selalu di-clamp aman agar titlebar & bagian bawah tidak pernah terpotong taskbar.
pub(crate) fn compute_smart_window_size(work_w: f32, work_h: f32) -> (f32, f32) {
    let (target_w, target_h) = if work_w <= 1300.0 || work_h <= 700.0 {
        ((work_w * 0.62).clamp(720.0, 780.0), (work_h * 0.76).clamp(480.0, 520.0))
    } else if work_w <= 1650.0 || work_h <= 900.0 {
        ((work_w * 0.52).clamp(740.0, 820.0), (work_h * 0.66).clamp(490.0, 540.0))
    } else if work_w <= 2000.0 {
        ((work_w * 0.43).clamp(780.0, 840.0), (work_h * 0.54).clamp(510.0, 560.0))
    } else {
        ((work_w * 0.36).clamp(820.0, 900.0), (work_h * 0.48).clamp(530.0, 600.0))
    };
    let max_w = (work_w - 28.0).max(720.0);
    let max_h = (work_h - 46.0).max(480.0);
    (target_w.min(max_w).round(), target_h.min(max_h).round())
}

#[cfg(windows)]
fn active_monitor_work_area_and_scale() -> Option<(i32, i32, i32, i32, f32)> {
    use windows::core::PCSTR;
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SystemParametersInfoW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: RECT,
        rc_work: RECT,
        dw_flags: u32,
    }

    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let user32 = GetModuleHandleA(PCSTR(b"user32.dll\0".as_ptr())).ok();
        let mut hmon: isize = 0;
        let mut work = RECT::default();
        let mut got_work = false;
        if let Some(u32_mod) = user32 {
            if let (Some(p_mfp), Some(p_gmi)) = (
                GetProcAddress(u32_mod, PCSTR(b"MonitorFromPoint\0".as_ptr())),
                GetProcAddress(u32_mod, PCSTR(b"GetMonitorInfoW\0".as_ptr())),
            ) {
                type FnMonitorFromPoint = unsafe extern "system" fn(POINT, u32) -> isize;
                type FnGetMonitorInfoW = unsafe extern "system" fn(isize, *mut MonitorInfo) -> i32;
                let monitor_from_point: FnMonitorFromPoint = std::mem::transmute(p_mfp);
                let get_monitor_info_w: FnGetMonitorInfoW = std::mem::transmute(p_gmi);
                hmon = monitor_from_point(pt, 2 /* MONITOR_DEFAULTTONEAREST */);
                if hmon != 0 {
                    let mut mi = MonitorInfo {
                        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                        rc_monitor: RECT::default(),
                        rc_work: RECT::default(),
                        dw_flags: 0,
                    };
                    if get_monitor_info_w(hmon, &mut mi) != 0 {
                        work = mi.rc_work;
                        got_work = true;
                    }
                }
            }
        }
        if !got_work {
            if SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut core::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
            {
                got_work = true;
            }
        }
        if !got_work {
            return None;
        }

        // Baca DPI monitor aktif (per-monitor DPI lewat shcore.dll, fallback GetDpiForSystem)
        let mut dpi: u32 = 0;
        if hmon != 0 {
            if let Ok(shcore) = LoadLibraryA(PCSTR(b"shcore.dll\0".as_ptr())) {
                if let Some(proc) = GetProcAddress(shcore, PCSTR(b"GetDpiForMonitor\0".as_ptr())) {
                    type FnGetDpiForMonitor = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32) -> i32;
                    let f: FnGetDpiForMonitor = std::mem::transmute(proc);
                    let mut dx = 0u32;
                    let mut dy = 0u32;
                    if f(hmon, 0 /* MDT_EFFECTIVE_DPI */, &mut dx, &mut dy) == 0 && dx >= 72 {
                        dpi = dx;
                    }
                }
            }
        }
        if dpi == 0 {
            if let Some(u32_mod) = user32 {
                if let Some(proc) = GetProcAddress(u32_mod, PCSTR(b"GetDpiForSystem\0".as_ptr())) {
                    type FnGetDpiForSystem = unsafe extern "system" fn() -> u32;
                    let f: FnGetDpiForSystem = std::mem::transmute(proc);
                    let d = f();
                    if d >= 72 {
                        dpi = d;
                    }
                }
            }
        }
        let scale = if dpi >= 72 { (dpi as f32) / 96.0 } else { 1.0 };
        Some((work.left, work.top, work.right, work.bottom, scale))
    }
}

#[cfg(not(windows))]
fn active_monitor_work_area_and_scale() -> Option<(i32, i32, i32, i32, f32)> {
    None
}

/// Terapkan ukuran jendela paling ringkas yang adaptif terhadap monitor/laptop
/// aktif, lalu posisikan tepat di tengah area kerja (bukan menempel di kiri).
fn configure_smart_window(app: &AppWindow) {
    let env_override: Option<(f32, f32)> = std::env::var("ZR_WINDOW_SIZE").ok().and_then(|s| {
        let mut parts = s.trim().split(['x', 'X']);
        let w = parts.next()?.trim().parse::<f32>().ok()?;
        let h = parts.next()?.trim().parse::<f32>().ok()?;
        Some((w.max(720.0), h.max(480.0)))
    });

    if let Some((left, top, right, bottom, scale)) = active_monitor_work_area_and_scale() {
        let work_phys_w = (right - left).max(640) as f32;
        let work_phys_h = (bottom - top).max(480) as f32;
        let work_log_w = work_phys_w / scale;
        let work_log_h = work_phys_h / scale;

        let (w_log, base_h_log) = env_override.unwrap_or_else(|| compute_smart_window_size(work_log_w, work_log_h));
        // Header bar 34px berada di dalam jendela tanpa frame OS; tambah 28px (tetap aman di batas layar)
        let h_log = if env_override.is_some() {
            base_h_log
        } else {
            (base_h_log + 28.0).min((work_log_h - 14.0).max(508.0)).round()
        };
        app.window().set_size(slint::LogicalSize::new(w_log, h_log));

        // Hitung posisi tengah presisi (seluruh jendela sudah termasuk header custom)
        let win_phys_w = (w_log * scale).round() as i32;
        let win_phys_h = (h_log * scale).round() as i32;
        let x = left + ((right - left) - win_phys_w).max(0) / 2;
        let y = top + ((bottom - top) - win_phys_h).max(0) / 2;
        app.window().set_position(slint::PhysicalPosition::new(x, y));
    } else if let Some((w_log, h_log)) = env_override {
        app.window().set_size(slint::LogicalSize::new(w_log, h_log));
    }
}

fn format_zcode_version_label() -> String {
    match net::installed_zcode_version() {
        Some(v) => format!("version {}", v),
        None => String::from("version —"),
    }
}

/// Entry point aplikasi desktop Slint + Full Rust.
pub fn run_desktop(rt: tokio::runtime::Handle) {
    logging::set_gui_mode(true);
    winutil::bersihkan_build_lama();
    winutil::auto_install_shortcut_quiet();

    let no_autostart = std::env::var_os("ZR_NO_AUTOSTART").is_some();

    if !no_autostart {
        crate::hosthook::pastikan_file();
        let s0 = rotasi::setelan_aktif();
        if s0.enable && !s0.model.is_empty() && !rotasi::berjalan() {
            let _guard = rt.enter();
            if let Err(e) = rotasi::start(&s0.model) {
                logging::log_info_quiet(&format!("[ROTASI] Auto-nyala gagal: {}", e));
            }
        }
        let _guard = rt.enter();
        zproc::start_keep_alive();
        rt.spawn(cmds_basic::prewarm_balances());
    }

    let app = match AppWindow::new() {
        Ok(w) => w,
        Err(e) => {
            logging::log_error(&format!("Gagal membuka jendela Slint: {}", e));
            logging::set_gui_mode(false);
            return;
        }
    };

    configure_smart_window(&app);
    enable_windows_dark_titlebar();

    {
        let weak_win = app.as_weak();
        let started_at = std::time::Instant::now();
        let mut was_focused = false;
        app.window().on_winit_window_event(move |win, event| {
            match event {
                WinitWindowEvent::Focused(focused) => {
                    if !focused && was_focused {
                        if let Some(a) = weak_win.upgrade() {
                            if a.get_filter_menu_open() {
                                a.set_filter_menu_open(false);
                            }
                        }
                    }
                    was_focused = *focused;
                }
                WinitWindowEvent::KeyboardInput { event: key_ev, .. }
                    if key_ev.state == ElementState::Pressed
                        && key_ev.logical_key == Key::Named(NamedKey::Escape) =>
                {
                    if let Some(a) = weak_win.upgrade() {
                        if a.get_filter_menu_open() {
                            a.set_filter_menu_open(false);
                            return EventResult::PreventDefault;
                        }
                        if a.get_domain_modal_open() {
                            a.set_domain_modal_open(false);
                            return EventResult::PreventDefault;
                        }
                    }
                }
                WinitWindowEvent::Resized(_) => {
                    if let Some(a) = weak_win.upgrade() {
                        a.set_is_maximized(win.is_maximized());
                        if was_focused && started_at.elapsed() >= Duration::from_millis(500) && a.get_filter_menu_open() {
                            a.set_filter_menu_open(false);
                        }
                    }
                }
                WinitWindowEvent::Moved(_)
                    if was_focused && started_at.elapsed() >= Duration::from_millis(500) =>
                {
                    if let Some(a) = weak_win.upgrade() {
                        if a.get_filter_menu_open() {
                            a.set_filter_menu_open(false);
                        }
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    let state = Arc::new(Mutex::new(SharedState::new()));
    let live_logs_model: Rc<VecModel<LogLineItem>> = Rc::new(VecModel::default());
    app.set_live_logs(ModelRc::from(live_logs_model.clone()));
    app.set_app_version(SharedString::from(env!("CARGO_PKG_VERSION")));
    app.set_zcode_version_label(SharedString::from(format_zcode_version_label()));

    {
        let names = store::list_account_names();
        let items = build_account_items(&names, &HashMap::new(), &HashSet::new());
        let active_now = items
            .iter()
            .find(|a| a.is_active)
            .map(|a| a.name.to_string())
            .unwrap_or_default();
        let mut st = state.lock().unwrap();
        st.all_accounts = items;
        st.last_known_active = active_now;
    }
    apply_accounts_to_ui(&app, &state);
    apply_rotation_to_ui(&app);
    apply_rotation_logs_to_ui(&app);
    apply_domains_to_ui(&app);
    load_imap_fields_to_ui(&app);

    {
        let weak_dom = app.as_weak();
        cmds_buat::set_domain_changed_hook(Some(Arc::new(move || {
            let w = weak_dom.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(a) = w.upgrade() {
                    apply_domains_to_ui(&a);
                }
            });
        })));
    }

    // Opsional: env untuk membuka tab tertentu (verifikasi visual)
    if let Ok(tab_str) = std::env::var("ZR_START_TAB") {
        if let Ok(t) = tab_str.trim().parse::<i32>() {
            if (0..=6).contains(&t) {
                app.set_active_tab(t);
                if t == TAB_TAMBAH_AKUN {
                    spawn_check_ip(app.as_weak(), state.clone(), rt.clone(), false);
                }
            }
        }
    }
    if std::env::var_os("ZR_TEST_FILTER_MENU").is_some() {
        app.set_filter_menu_open(true);
    }
    if std::env::var_os("ZR_TEST_DOMAIN_MODAL").is_some() {
        app.set_active_tab(TAB_TAMBAH_AKUN);
        app.set_domain_modal_open(true);
        if let Ok(sub) = std::env::var("ZR_TEST_DOMAIN_TAB") {
            if let Ok(idx) = sub.trim().parse::<i32>() {
                app.set_domain_modal_tab(idx.clamp(0, 2));
            }
        }
    }
    if let Ok(toast_msg) = std::env::var("ZR_TEST_TOAST") {
        let msg = toast_msg.trim().to_string();
        if !msg.is_empty() {
            app.set_toast_text(SharedString::from(msg));
            app.set_toast_kind(1);
            app.set_toast_visible(true);
        }
    }
    if let Ok(prompt_spec) = std::env::var("ZR_TEST_PROMPT") {
        let raw = prompt_spec.trim();
        if !raw.is_empty() {
            let (_k, title, msg, ok_lbl, cancel_lbl, show_input, is_alert) = parse_prompt_spec(raw);
            app.set_prompt_title(SharedString::from(title));
            app.set_prompt_message(SharedString::from(msg));
            app.set_prompt_input(SharedString::new());
            app.set_prompt_show_input(show_input);
            app.set_prompt_is_alert(is_alert);
            app.set_prompt_ok_label(SharedString::from(ok_lbl));
            app.set_prompt_cancel_label(SharedString::from(cancel_lbl));
            app.set_prompt_open(true);
        }
    }

    // ---- Hook Output Log ----
    let weak_log = app.as_weak();
    logging::set_ui_output_hook(Some(Arc::new(move |line: &str| {
        let now = Local::now().format("%H:%M:%S").to_string();
        let level = classify_log_level(line);
        let text = line.to_string();
        let w = weak_log.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = w.upgrade() {
                let model = app.get_live_logs();
                if let Some(vec_model) = model.as_any().downcast_ref::<VecModel<LogLineItem>>() {
                    vec_model.push(LogLineItem {
                        time: SharedString::from(now),
                        text: SharedString::from(text),
                        level,
                    });
                    while vec_model.row_count() > MAX_LIVE_LOGS {
                        vec_model.remove(0);
                    }
                }
            }
        });
    })));

    // ---- Hook Prompt Interaktif ----
    let weak_prompt = app.as_weak();
    let state_prompt = state.clone();
    logging::set_ui_prompt_hook(Some(Arc::new(move |q: &str| {
        let (kind, title_s, msg_s, ok_s, cancel_s, show_input, is_alert) = parse_prompt_spec(q);

        let (tx, rx) = mpsc::channel::<String>();
        {
            let mut st = state_prompt.lock().unwrap();
            st.ip_limit_popup_open = false;
            st.pending_prompt = Some(PendingPrompt { kind, tx });
        }

        let w = weak_prompt.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = w.upgrade() {
                app.set_prompt_title(SharedString::from(title_s));
                app.set_prompt_message(SharedString::from(msg_s));
                app.set_prompt_input(SharedString::new());
                app.set_prompt_show_input(show_input);
                app.set_prompt_is_alert(is_alert);
                app.set_prompt_ok_label(SharedString::from(ok_s));
                app.set_prompt_cancel_label(SharedString::from(cancel_s));
                app.set_prompt_open(true);
            }
        });

        rx.recv().unwrap_or_default()
    })));

    // =========================================================================
    // CALLBACKS
    // =========================================================================

    {
        let weak = app.as_weak();
        app.on_drag_window(move || {
            if let Some(a) = weak.upgrade() {
                a.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_resize_window(move |dir| {
            let rd = match dir.as_str() {
                "n" => Some(ResizeDirection::North),
                "s" => Some(ResizeDirection::South),
                "e" => Some(ResizeDirection::East),
                "w" => Some(ResizeDirection::West),
                "nw" => Some(ResizeDirection::NorthWest),
                "ne" => Some(ResizeDirection::NorthEast),
                "sw" => Some(ResizeDirection::SouthWest),
                "se" => Some(ResizeDirection::SouthEast),
                _ => None,
            };
            if let (Some(rd), Some(a)) = (rd, weak.upgrade()) {
                a.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(rd);
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_minimize_window(move || {
            if let Some(a) = weak.upgrade() {
                a.window().with_winit_window(|w| {
                    w.set_minimized(true);
                });
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_toggle_maximize(move || {
            if let Some(a) = weak.upgrade() {
                let mut next_max = false;
                a.window().with_winit_window(|w| {
                    next_max = !w.is_maximized();
                    w.set_maximized(next_max);
                });
                a.set_is_maximized(next_max);
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_close_window(move || {
            if let Some(a) = weak.upgrade() {
                let _ = a.hide();
            }
        });
    }

    // ---- Katalog MCP / CLI / Skills ----
    {
        refresh_katalog(app.as_weak(), state.clone(), true);
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_search_changed(move |q| {
                state.lock().unwrap().catalog_search = q.to_string();
                if let Some(app) = weak.upgrade() {
                    apply_catalog_to_ui(&app, &state);
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_set_filter(move |mode| {
                state.lock().unwrap().catalog_filter = mode;
                if let Some(app) = weak.upgrade() {
                    app.set_catalog_filter(mode);
                    apply_catalog_to_ui(&app, &state);
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_open_detail(move |id| {
                let found = {
                    let st = state.lock().unwrap();
                    st.all_catalog.iter().find(|r| r.id == id.as_str()).map(to_catalog_item)
                };
                if let (Some(item), Some(app)) = (found, weak.upgrade()) {
                    app.set_catalog_detail_item(item);
                    app.set_catalog_detail_open(true);
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_catalog_install(move |id| {
                katalog_job(weak.clone(), state.clone(), rt.clone(), id.to_string(), true);
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_catalog_uninstall(move |id| {
                katalog_job(weak.clone(), state.clone(), rt.clone(), id.to_string(), false);
            });
        }
        app.on_catalog_open_repo(move |id| integrasi::buka_repo(&id));
        app.on_catalog_open_folder(move |tab| integrasi::buka_folder(tab));
        {
            let weak = app.as_weak();
            let state = state.clone();
            app.on_catalog_reload(move || refresh_katalog(weak.clone(), state.clone(), true));
        }
    }

    // ---- Subagents ZCode (Built-in) ----
    {
        apply_subagents_to_ui(&app);
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_subagents_reload(move || {
                if let Some(app) = weak.upgrade() {
                    apply_subagents_to_ui(&app);
                    show_toast(weak.clone(), state.clone(), rt.clone(), String::from("Built-in subagents dimuat ulang."), 0);
                }
            });
        }
        app.on_subagents_open_folder(move || subagents::open_state_folder());
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_subagents_set_builtin_model(move |name, mode, reas| {
                match subagents::set_builtin_model(&name, &mode, &reas) {
                    Ok(msg) => {
                        if let Some(app) = weak.upgrade() {
                            apply_subagents_to_ui(&app);
                        }
                        show_toast(weak.clone(), state.clone(), rt.clone(), msg, 1);
                    }
                    Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
                }
            });
        }
        {
            let weak = app.as_weak();
            let state = state.clone();
            let rt = rt.clone();
            app.on_subagents_set_count(move |name, count| {
                match subagents::set_agent_count(&name, count) {
                    Ok(msg) => {
                        if let Some(app) = weak.upgrade() {
                            apply_subagents_to_ui(&app);
                        }
                        show_toast(weak.clone(), state.clone(), rt.clone(), msg, 1);
                    }
                    Err(e) => show_toast(weak.clone(), state.clone(), rt.clone(), e, 3),
                }
            });
        }
    }

    // Cek IP tiap kali masuk tab Tambah Akun (perbarui status IP tanpa auto-popup;
    // popup batas 5 akun hanya muncul saat user mengklik tombol Buat Akun)
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_tab_changed(move |tab| {
            let switched = {
                let mut st = state.lock().unwrap();
                let changed = st.last_tab != tab;
                st.last_tab = tab;
                if changed && (3..=5).contains(&tab) {
                    st.catalog_search.clear();
                    st.catalog_filter = 0;
                }
                changed
            };
            if switched {
                if let Some(app) = weak.upgrade() {
                    app.set_catalog_detail_open(false);
                    if (3..=5).contains(&tab) {
                        app.set_catalog_search(SharedString::new());
                        app.set_catalog_filter(0);
                        apply_catalog_to_ui(&app, &state);
                    }
                }
            }
            if (3..=5).contains(&tab) {
                refresh_katalog(weak.clone(), state.clone(), false);
            }
            if tab == 6 {
                if let Some(app) = weak.upgrade() {
                    apply_subagents_to_ui(&app);
                }
            }
            if tab == TAB_TAMBAH_AKUN {
                if let Some(app) = weak.upgrade() {
                    apply_domains_to_ui(&app);
                }
                spawn_check_ip(weak.clone(), state.clone(), rt.clone(), false);
            } else {
                let mut st = state.lock().unwrap();
                if st.ip_limit_popup_open {
                    st.ip_limit_popup_open = false;
                    if let Some(app) = weak.upgrade() {
                        app.set_prompt_open(false);
                    }
                }
            }
        });
    }

    // Prompt response (mendukung prompt Buat Akun maupun popup batas 5 akun IP)
    {
        let weak = app.as_weak();
        let state = state.clone();
        let rt = rt.clone();
        app.on_prompt_respond(move |accepted, input| {
            let (pending, is_ip_popup) = {
                let mut st = state.lock().unwrap();
                if let Some(p) = st.pending_prompt.take() {
                    (Some(p), false)
                } else if st.ip_limit_popup_open {
                    if !accepted {
                        st.ip_limit_popup_open = false;
                    }
                    (None, true)
                } else {
                    (None, false)
                }
            };

            if let Some(p) = pending {
                if let Some(app) = weak.upgrade() {
                    app.set_prompt_open(false);
                }
                let ans = match p.kind {
                    PromptKind::IpRetry => if accepted { String::new() } else { String::from("b") },
                    PromptKind::YesNo => if accepted { String::from("y") } else { String::from("n") },
                    PromptKind::Text => if accepted { input.to_string() } else { String::new() },
                };
                let _ = p.tx.send(ans);
            } else if is_ip_popup {
                if accepted {
                    spawn_check_ip(weak.clone(), state.clone(), rt.clone(), true);
                } else if let Some(app) = weak.upgrade() {
                    app.set_prompt_open(false);
                }
            } else if let Some(app) = weak.upgrade() {
                app.set_prompt_open(false);
            }
        });
    }

    {
        let weak = app.as_weak();
        app.on_dismiss_toast(move || {
            if let Some(app) = weak.upgrade() {
                app.set_toast_visible(false);
            }
        });
    }

    {
        let weak = app.as_weak();
        app.on_clear_logs(move || {
            if let Some(app) = weak.upgrade() {
                let model = app.get_live_logs();
                if let Some(vec_model) = model.as_any().downcast_ref::<VecModel<LogLineItem>>() {
                    vec_model.clear();
                }
            }
        });
    }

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
                domains: Vec::new(),
                mode: custom_mail::DomainMode::CustomFirst,
                imap_host: host.trim().to_string(),
                imap_port: port,
                imap_user: user.trim().to_string(),
                imap_password: pass.trim().to_string(),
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

    // ---- Background Live Monitor (ringan, setiap 2 detik) ----
    let weak_bg = app.as_weak();
    let state_bg = state.clone();
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    rt.spawn(async move {
        let mut tick = 0u64;
        loop {
            if tick > 0 {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_millis(2000)) => {}
                }
            }
            tick = tick.wrapping_add(1);
            let check_ver = tick % 15 == 0;
            let (zcode_up, active_now, zcode_ver_opt) = tokio::task::spawn_blocking(move || {
                let up = zproc::is_zcode_running();
                let act = store::detect_active_account().map(|(n, _)| n).unwrap_or_default();
                let ver = if check_ver { Some(format_zcode_version_label()) } else { None };
                (up, act, ver)
            })
            .await
            .unwrap_or((false, String::new(), None));

            let active_changed = {
                let st = state_bg.lock().unwrap();
                !active_now.is_empty() && active_now != st.last_known_active
            };

            if active_changed {
                reload_accounts_from_cache(weak_bg.clone(), state_bg.clone());
            }

            let w = weak_bg.clone();
            let reload_logs = active_changed || tick % 5 == 0;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(app) = w.upgrade() {
                    app.set_zcode_running(zcode_up);
                    if let Some(v) = zcode_ver_opt {
                        app.set_zcode_version_label(SharedString::from(v));
                    }
                    apply_rotation_to_ui(&app);
                    if reload_logs {
                        apply_rotation_logs_to_ui(&app);
                    }
                }
            });
        }
    });

    let _ = app.run();

    let _ = stop_tx.send(true);
    if let Some(p) = state.lock().unwrap().pending_prompt.take() {
        let _ = p.tx.send(String::from("b"));
    }
    rotasi::hentikan_watcher();
    cmds_buat::set_slot_progress_hook(None);
    cmds_buat::set_ip_status_hook(None);
    cmds_buat::set_domain_changed_hook(None);
    logging::set_ui_output_hook(None);
    logging::set_ui_prompt_hook(None);
    logging::set_gui_mode(false);
    winutil::pasang_build_baru_jika_ada();
}

#[cfg(test)]
mod tests {
    use super::{compute_smart_window_size, parse_catalog_progress, parse_prompt_spec, PromptKind};

    #[test]
    fn parse_catalog_progress_extracts_percent_size_and_phase() {
        assert_eq!(
            parse_catalog_progress("Mengunduh Chrome 158: 48.2 MB / 151.0 MB (32%)", true),
            (String::from("Unduh 32%"), 32, true)
        );
        assert_eq!(
            parse_catalog_progress("Downloading playwright (40.6MiB)", true),
            (String::from("40.6MiB"), -1, true)
        );
        assert_eq!(
            parse_catalog_progress("Mengekstrak arsip…", true),
            (String::from("Ekstrak…"), -1, false)
        );
        assert_eq!(
            parse_catalog_progress("cargo install sedang mengompilasi…", true),
            (String::from("Kompilasi…"), -1, false)
        );
        assert_eq!(
            parse_catalog_progress("Menghapus Ghidra…", false),
            (String::from("Menghapus…"), -1, false)
        );
    }

    #[test]
    fn smart_window_size_fits_laptops_and_large_monitors() {
        // Laptop 14" 1080p @ 150% DPI -> area kerja logis ~1280 x 672
        let (w, h) = compute_smart_window_size(1280.0, 672.0);
        assert!((720.0..=780.0).contains(&w), "w={w}");
        assert!((480.0..=520.0).contains(&h), "h={h}");
        assert!(h <= 672.0 - 46.0);

        // Laptop 1366x768 @ 100% -> area kerja ~1366 x 720
        let (w2, h2) = compute_smart_window_size(1366.0, 720.0);
        assert!((740.0..=820.0).contains(&w2), "w2={w2}");
        assert!((490.0..=540.0).contains(&h2), "h2={h2}");

        // Monitor 24" 1080p @ 100% -> area kerja 1920 x 1032
        let (w3, h3) = compute_smart_window_size(1920.0, 1032.0);
        assert!((780.0..=840.0).contains(&w3), "w3={w3}");
        assert!((510.0..=560.0).contains(&h3), "h3={h3}");

        // Monitor 2K 2560x1440 @ 100% -> tetap buka ringkas (<=900x600)
        let (w4, h4) = compute_smart_window_size(2560.0, 1392.0);
        assert!((820.0..=900.0).contains(&w4), "w4={w4}");
        assert!((530.0..=600.0).contains(&h4), "h4={h4}");
    }

    #[test]
    fn parse_prompt_spec_handles_ip_retry_and_legacy_prompts() {
        let (kind, title, msg, ok, cancel, input, alert) =
            parse_prompt_spec("IP_RETRY::Ganti IP Diperlukan — IP Dibatasi||IP 1.2.3.4 kena HTTP 429");
        assert_eq!(kind, PromptKind::IpRetry);
        assert_eq!(title, "Ganti IP Diperlukan — IP Dibatasi");
        assert_eq!(msg, "IP 1.2.3.4 kena HTTP 429");
        assert_eq!(ok, "Periksa Ulang");
        assert_eq!(cancel, "Batalkan");
        assert!(!input);
        assert!(alert);

        let (k2, _, _, _, _, _, a2) =
            parse_prompt_spec("       [Enter] Periksa ulang  |  [B] Batalkan: ");
        assert_eq!(k2, PromptKind::IpRetry);
        assert!(a2);

        let (k3, _, _, ok3, cancel3, input3, a3) = parse_prompt_spec("Lanjut? [Y/n]:");
        assert_eq!(k3, PromptKind::YesNo);
        assert_eq!(ok3, "Ya");
        assert_eq!(cancel3, "Tidak");
        assert!(!input3);
        assert!(!a3);
    }
}
