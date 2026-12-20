// gui/mod.rs — Controller Desktop Slint + Rust (entry run_desktop, shared state & submodul)
mod handlers_accounts;
mod handlers_create;
mod handlers_domain;
mod handlers_system;
mod state_sync;
mod window;

#[allow(unused_imports)]
use state_sync::*;
#[allow(unused_imports)]
use window::*;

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


/// Entry point aplikasi desktop Slint + Full Rust.
pub fn run_desktop(rt: tokio::runtime::Handle) {
    let Some(_single_instance_guard) = winutil::acquire_gui_single_instance_or_focus() else {
        return;
    };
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
        rt.spawn(custom_mail::cf_api::auto_upgrade_worker_if_outdated());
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
                            if a.get_domain_detail_open() {
                                a.set_domain_detail_open(false);
                            } else {
                                a.set_domain_modal_open(false);
                            }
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
    load_worker_fields_to_ui(&app);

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
        if let Ok(det) = std::env::var("ZR_TEST_DOMAIN_DETAIL") {
            let d = det.trim().to_string();
            if !d.is_empty() {
                app.set_domain_modal_tab(0);
                handlers_domain::open_domain_detail_and_inspect(&app.as_weak(), &rt, d);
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

    handlers_system::wire_system_callbacks(&app, &state, &rt);
    handlers_accounts::wire_account_and_rotation_callbacks(&app, &state, &rt);
    handlers_create::wire_create_callbacks(&app, &state, &rt);
    handlers_domain::wire_domain_callbacks(&app, &state, &rt);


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
