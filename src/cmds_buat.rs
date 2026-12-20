// cmds_buat.rs — BUAT AKUN BARU OTOMATIS (menu [4]): email acak tmail.pk,
// sign up z.ai via jendela CDP (captcha digeser manusia), verifikasi otomatis.
// Port cmdBuat/buatSatuAkun dari zcode-rotator.js.
//
// SUPER CEPAT (rombak):
//  - jendela signup dibuka BERSAMAAN dengan pembuatan mailbox (hemat 3-8 dtk);
//  - profil user dipakai langsung dari respons finalisasi (hemat 1 roundtrip);
//  - --count N: signup dijalankan PARALEL (hingga 3 jendela sekaligus, mode
//    tanpa proxy) — captcha digeser berturut-turut di tiap jendela; finalisasi
//    API tiap akun dikerjakan berurutan begitu jendelanya selesai.
use crate::browser;
use crate::cfg;
use crate::flows;
use crate::logging::{self, outln};
use crate::net;
use crate::store::{self, AResult};
use crate::zproc;
use serde_json::Value;

#[derive(Clone)]
pub struct BuatFlags {
    pub count: usize,
    pub switch_flag: Option<bool>,
    pub name: Option<String>,
    pub timeout_sec: u64,
    pub manual: bool,
    pub password: Option<String>,
    pub proxy: String,
    /// None = tanya user dulu; Some(true) = mode manual (tanpa proxy, IP diganti
    /// user via mode pesawat/hotspot); Some(false) = pakai pool proxy.
    pub ip_manual: Option<bool>,
    /// --count eksplisit -> pertanyaan jumlah akun dilewati.
    pub count_given: bool,
}

pub fn parse_buat_flags(rest: &[String]) -> BuatFlags {
    let mut f = BuatFlags { count: 1, switch_flag: None, name: None, timeout_sec: 0, manual: false, password: None, proxy: String::new(), ip_manual: None, count_given: false };
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "--switch" {
            f.switch_flag = Some(true);
        } else if a == "--no-switch" {
            f.switch_flag = Some(false);
        } else if a == "--count" {
            let n = rest.get(i + 1).and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).max(1);
            f.count = n;
            f.count_given = true;
            i += 1;
        } else if a == "--mode" {
            match rest.get(i + 1).map(|s| s.trim().to_lowercase()) {
                Some(m) if m == "manual" || m == "manual-ip" => f.ip_manual = Some(true),
                Some(m) if m == "proxy" => f.ip_manual = Some(false),
                _ => {}
            }
            i += 1;
        } else if a == "--name" {
            f.name = rest.get(i + 1).cloned().filter(|s| !s.is_empty());
            i += 1;
        } else if a == "--timeout" {
            let n = rest.get(i + 1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0).max(30);
            f.timeout_sec = n;
            i += 1;
        } else if a == "--manual" {
            f.manual = true;
        } else if a == "--password" {
            f.password = rest.get(i + 1).cloned().filter(|s| !s.is_empty());
            i += 1;
        } else if a == "--proxy" {
            f.proxy = rest.get(i + 1).cloned().unwrap_or_default();
            i += 1;
        }
        i += 1;
    }
    f
}

struct BuatResult {
    meta: Value,
}

/// Sinyal "jendela signup ditutup user": dinyalakan signup_phase yang
/// mendeteksi jendelanya ditutup; cmd_buat lalu berhenti mengantre akun
/// berikutnya dan failover proxy tidak membuka jendela pengganti.
static USER_CLOSED_WINDOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FIRST_AKTIF_PRINTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CREATE_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CREATE_CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_CREATE_CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn create_cancel_notify() -> std::sync::Arc<tokio::sync::Notify> {
    static N: std::sync::OnceLock<std::sync::Arc<tokio::sync::Notify>> = std::sync::OnceLock::new();
    N.get_or_init(|| std::sync::Arc::new(tokio::sync::Notify::new())).clone()
}

pub fn is_create_cancelled() -> bool {
    CREATE_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
        && CREATE_CANCELLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn was_last_create_cancelled() -> bool {
    LAST_CREATE_CANCELLED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Batalkan sesi pembuatan akun GUI yang sedang berjalan secara instan.
pub fn cancel_create_gui() {
    if CREATE_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        CREATE_CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
        create_cancel_notify().notify_waiters();
    }
}

struct CreateRunGuard;
impl CreateRunGuard {
    fn enter() -> Self {
        CREATE_CANCELLED.store(false, std::sync::atomic::Ordering::SeqCst);
        LAST_CREATE_CANCELLED.store(false, std::sync::atomic::Ordering::SeqCst);
        CREATE_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}
impl Drop for CreateRunGuard {
    fn drop(&mut self) {
        let was_cancelled = CREATE_CANCELLED.load(std::sync::atomic::Ordering::SeqCst);
        LAST_CREATE_CANCELLED.store(was_cancelled, std::sync::atomic::Ordering::SeqCst);
        CREATE_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
        CREATE_CANCELLED.store(false, std::sync::atomic::Ordering::SeqCst);
        create_cancel_notify().notify_waiters();
    }
}

const IP_HISTORY_TTL_MS: i64 = 24 * 60 * 60 * 1000;

fn ip_used_count_from_state(st: &Value, ip: &str, now_ms: i64) -> u64 {
    if ip.trim().is_empty() {
        return 0;
    }
    let mut used = 0u64;
    if st.get("lastSignupIp").and_then(|v| v.as_str()) == Some(ip) {
        used = used.max(st.get("lastSignupIpCount").and_then(|v| v.as_u64()).unwrap_or(0));
    }
    if let Some(entry) = st.get("signupIpHistory").and_then(|h| h.get(ip)) {
        let updated = entry.get("updatedAt").and_then(|v| v.as_i64()).unwrap_or(0);
        if updated > 0 && now_ms.saturating_sub(updated) < IP_HISTORY_TTL_MS {
            used = used.max(entry.get("count").and_then(|v| v.as_u64()).unwrap_or(0));
        }
    }
    used
}

pub fn ip_used_count(ip: &str) -> u64 {
    let st = store::load_state();
    ip_used_count_from_state(&st, ip, logging::now_ms())
}

fn prompt_ip_retry(title: &str, message: &str) -> bool {
    if is_create_cancelled() {
        return false;
    }
    let q = if logging::is_gui_mode() {
        format!("IP_RETRY::{}||{}", title, message)
    } else {
        String::from("       [Enter] Periksa ulang  |  [B] Batalkan: ")
    };
    let j = logging::prompt(&q);
    !j.trim().eq_ignore_ascii_case("b") && !is_create_cancelled()
}

/// Callback opsional agar GUI bisa menyegarkan hitungan akun & slot IP segera
/// setiap satu akun selesai dibuat (tidak menunggu semua 5 slot beres).
type SlotProgressHook = std::sync::Arc<dyn Fn() + Send + Sync>;

fn slot_progress_hook() -> &'static std::sync::Mutex<Option<SlotProgressHook>> {
    static H: std::sync::OnceLock<std::sync::Mutex<Option<SlotProgressHook>>> = std::sync::OnceLock::new();
    H.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn set_slot_progress_hook(hook: Option<SlotProgressHook>) {
    *slot_progress_hook().lock().unwrap() = hook;
}

fn notify_slot_saved() {
    let hook = slot_progress_hook().lock().unwrap().clone();
    if let Some(h) = hook {
        h();
    }
}

/// Callback opsional agar GUI memperbarui tampilan IP & sisa slot secara live
/// saat IP diperiksa ulang lewat popup.
type IpStatusHook = std::sync::Arc<dyn Fn(String, u64, usize) + Send + Sync>;

fn ip_status_hook() -> &'static std::sync::Mutex<Option<IpStatusHook>> {
    static H: std::sync::OnceLock<std::sync::Mutex<Option<IpStatusHook>>> = std::sync::OnceLock::new();
    H.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn set_ip_status_hook(hook: Option<IpStatusHook>) {
    *ip_status_hook().lock().unwrap() = hook;
}

fn notify_ip_status(ip: &str, used: u64, remaining: usize) {
    let hook = ip_status_hook().lock().unwrap().clone();
    if let Some(h) = hook {
        h(ip.to_string(), used, remaining);
    }
}

/// Callback opsional agar GUI langsung memperbarui badge & daftar domain blokir
/// begitu ada domain baru yang terkena jeda 1 minggu.
type DomainChangedHook = std::sync::Arc<dyn Fn() + Send + Sync>;

fn domain_changed_hook() -> &'static std::sync::Mutex<Option<DomainChangedHook>> {
    static H: std::sync::OnceLock<std::sync::Mutex<Option<DomainChangedHook>>> =
        std::sync::OnceLock::new();
    H.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn set_domain_changed_hook(hook: Option<DomainChangedHook>) {
    *domain_changed_hook().lock().unwrap() = hook;
}

fn notify_domain_changed() {
    let hook = domain_changed_hook().lock().unwrap().clone();
    if let Some(h) = hook {
        h();
    }
}

fn user_closed_window() -> bool {
    USER_CLOSED_WINDOW.load(std::sync::atomic::Ordering::Relaxed)
}

/// Enter di pertanyaan "Pilih Metode" = batal bersih. Menu [4] memakai tanda
/// ini untuk melompati jeda "[Enter] kembali ke menu" dan langsung menggambar
/// ulang menu utama.
pub static METODE_BATAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hasil fase signup: mailbox + link verifikasi + identitas device akun.
struct SignupWork {
    email: String,
    mail_pw: String,
    mail_token: String,
    mail_source: flows::MailSource,
    zai_password: String,
    dev: crate::device::DeviceProfile,
    link: String,
    pre_init: Option<flows::CliFlowInit>,
}

/// Domain email yang pernah DITOLAK z.ai ("EMAIL_DOMAIN_BLOCKED" / "This email
/// domain is not supported") — disimpan di state agar putaran berikutnya TIDAK
/// mengulanginya selama 1 minggu penuh (7 hari).
/// Setelah lewat 7 hari penuh, domain otomatis dilepas dari daftar blokir agar
/// bisa dicoba kembali; bila saat dicoba lagi masih ditolak z.ai, otomatis
/// dijeda 1 minggu lagi.
pub(crate) const BLOCKED_DOMAIN_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

fn domain_block_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

/// Format sisa masa jeda blokir domain menjadi teks singkat berbahasa Indonesia.
pub(crate) fn fmt_cooldown_remaining(ms: i64) -> String {
    let rem_sec = (ms.max(0) / 1000) as u64;
    let days = rem_sec / 86_400;
    let hours = (rem_sec % 86_400) / 3_600;
    let mins = (rem_sec % 3_600) / 60;
    if days > 0 {
        if hours > 0 {
            format!("{} hari {} jam", days, hours)
        } else {
            format!("{} hari", days)
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{} jam {} mnt", hours, mins)
        } else {
            format!("{} jam", hours)
        }
    } else {
        format!("{} mnt", mins.max(1))
    }
}

/// Fungsi murni (dapat diuji unit-test): bersihkan entri yang sudah lewat 1 minggu
/// dan kembalikan daftar `(domain, unlock_at_ms, remaining_ms)` + flag `dirty`.
fn blocked_entries_from_state(st: &mut Value, now: i64) -> (Vec<(String, i64, i64)>, bool) {
    let mut dirty = false;
    let obj = store::state_obj_mut(st);
    let mut all_domains: Vec<String> = Vec::new();
    if let Some(arr) = obj.get("zaiBlockedMailDomains").and_then(|v| v.as_array()) {
        for x in arr {
            if let Some(s) = x.as_str() {
                let d = s.trim().to_lowercase();
                if !d.is_empty() && !all_domains.contains(&d) {
                    all_domains.push(d);
                }
            }
        }
    }
    let at_map = obj
        .get("zaiBlockedMailDomainsAt")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for k in at_map.keys() {
        let d = k.trim().to_lowercase();
        if !d.is_empty() && !all_domains.contains(&d) {
            all_domains.push(d);
            dirty = true;
        }
    }

    let mut active_names: Vec<String> = Vec::new();
    let mut active_info: Vec<(String, i64, i64)> = Vec::new();
    let mut clean_at = serde_json::Map::new();

    for d in all_domains {
        let ts = at_map
            .get(&d)
            .or_else(|| {
                at_map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&d))
                    .map(|(_, v)| v)
            })
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if ts <= 0 {
            clean_at.insert(d.clone(), serde_json::json!(now));
            active_names.push(d.clone());
            active_info.push((d, now + BLOCKED_DOMAIN_TTL_MS, BLOCKED_DOMAIN_TTL_MS));
            dirty = true;
        } else {
            let elapsed = now.saturating_sub(ts);
            if elapsed < BLOCKED_DOMAIN_TTL_MS {
                let rem = BLOCKED_DOMAIN_TTL_MS - elapsed;
                clean_at.insert(d.clone(), serde_json::json!(ts));
                active_names.push(d.clone());
                active_info.push((d, ts + BLOCKED_DOMAIN_TTL_MS, rem));
            } else {
                // Sudah lewat 1 minggu penuh -> otomatis lepas agar bisa dipakai lagi!
                dirty = true;
            }
        }
    }

    if clean_at.len() != at_map.len() {
        dirty = true;
    }
    if dirty {
        obj.insert(
            String::from("zaiBlockedMailDomains"),
            serde_json::json!(active_names),
        );
        obj.insert(
            String::from("zaiBlockedMailDomainsAt"),
            Value::Object(clean_at),
        );
    }
    active_info.sort_by_key(|(_, _, rem)| *rem);
    (active_info, dirty)
}

fn remember_blocked_in_state(st: &mut Value, domain: &str, now: i64) -> bool {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return false;
    }
    let obj = store::state_obj_mut(st);
    {
        let arr = obj
            .entry(String::from("zaiBlockedMailDomains"))
            .or_insert_with(|| serde_json::json!([]));
        if let Some(a) = arr.as_array_mut() {
            if !a
                .iter()
                .any(|x| x.as_str().map(|s| s.eq_ignore_ascii_case(&d)).unwrap_or(false))
            {
                a.push(serde_json::json!(d));
            }
        }
    }
    {
        let at_entry = obj
            .entry(String::from("zaiBlockedMailDomainsAt"))
            .or_insert_with(|| serde_json::json!({}));
        if let Some(m) = at_entry.as_object_mut() {
            m.insert(d, serde_json::json!(now));
        }
    }
    true
}

/// Daftar detail domain yang sedang dalam masa jeda blokir 1 minggu:
/// `(domain, unlock_at_ms, remaining_ms)` terurut dari yang paling cepat terbuka kembali.
pub(crate) fn blocked_mail_domains_info() -> Vec<(String, i64, i64)> {
    let _g = domain_block_lock().lock().unwrap();
    let mut st = store::load_state();
    let (info, dirty) = blocked_entries_from_state(&mut st, logging::now_ms());
    if dirty {
        store::save_state(&st);
    }
    info
}

pub(crate) fn blocked_mail_domains() -> Vec<String> {
    blocked_mail_domains_info()
        .into_iter()
        .map(|(d, _, _)| d)
        .collect()
}

/// Cek apakah domain sedang dalam masa jeda blokir 1 minggu; return `Some(sisa_ms)` bila masih diblokir.
pub(crate) fn is_mail_domain_blocked(domain: &str) -> Option<i64> {
    let target = domain.trim().to_lowercase();
    if target.is_empty() {
        return None;
    }
    blocked_mail_domains_info()
        .into_iter()
        .find(|(d, _, _)| d.eq_ignore_ascii_case(&target))
        .map(|(_, _, rem)| rem)
}

/// Info domain paling cepat berakhir jeda 1 minggunya di antara daftar kandidat (untuk pesan status).
pub(crate) fn soonest_blocked_hint(candidates: &[String]) -> Option<String> {
    let info = blocked_mail_domains_info();
    let picked = if candidates.is_empty() {
        info.into_iter().next()
    } else {
        info.into_iter()
            .find(|(d, _, _)| candidates.iter().any(|c| c.eq_ignore_ascii_case(d)))
    };
    picked.map(|(d, _, rem)| format!("{} dalam {}", d, fmt_cooldown_remaining(rem)))
}

pub(crate) fn remember_blocked_mail_domain(domain: &str) {
    let d = domain.trim().to_lowercase();
    if d.is_empty() {
        return;
    }
    {
        let _g = domain_block_lock().lock().unwrap();
        let mut st = store::load_state();
        if remember_blocked_in_state(&mut st, &d, logging::now_ms()) {
            store::save_state(&st);
        }
    }
    notify_domain_changed();
}

#[allow(dead_code)]
pub(crate) fn clear_blocked_mail_domains() {
    {
        let _g = domain_block_lock().lock().unwrap();
        let mut st = store::load_state();
        let obj = store::state_obj_mut(&mut st);
        obj.insert(String::from("zaiBlockedMailDomains"), serde_json::json!([]));
        obj.insert(String::from("zaiBlockedMailDomainsAt"), serde_json::json!({}));
        store::save_state(&st);
    }
    notify_domain_changed();
}

/// Gerbang anti-burst ringan (350ms) antar panggilan POST /api/v1/auths/signup
/// ketika beberapa jendela captcha diselesaikan hampir bersamaan pada IP yang sama.
async fn signup_stagger_gate() {
    static GATE: std::sync::OnceLock<tokio::sync::Mutex<i64>> = std::sync::OnceLock::new();
    let m = GATE.get_or_init(|| tokio::sync::Mutex::new(0));
    let mut last = m.lock().await;
    let now = logging::now_ms();
    let diff = now - *last;
    if diff < 350 {
        zproc::sleep_ms((350 - diff) as u64).await;
    }
    *last = logging::now_ms();
}

/// FASE 1 — buat mailbox (domain sendiri IMAP atau tmailgo.com) BERSAMAAN (paralel)
/// dengan pembukaan kotak verifikasi captcha ringkas, kirim POST /api/v1/auths/signup
/// via request, dan pantau inbox sampai link verifikasi ketemu. Return None bila gagal.
async fn signup_phase(f: &BuatFlags, _seq: usize, tag: &str, mut dev: crate::device::DeviceProfile) -> Option<SignupWork> {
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
                if m.source == flows::MailSource::CustomImap {
                    outln(&format!(
                        "  {}[OK] Email siap (Domain Sendiri):\n        {:<9}: {}",
                        tag, "Email", m.email
                    ));
                } else {
                    outln(&format!(
                        "  {}[OK] Email acak siap:\n        {:<9}: {}\n        {:<9}: {}",
                        tag, "Email", m.email, "Password", m.password
                    ));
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
                        if mail_source == flows::MailSource::CustomImap {
                            outln(&format!("  {}    Email baru : {} (Domain Sendiri)", tag, email));
                        } else {
                            outln(&format!(
                                "  {}    Email baru : {}\n        Password   : {}",
                                tag, email, mail_pw
                            ));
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
        let jeda_mail: i64 = if mail_source == flows::MailSource::CustomImap {
            if said_submit { 2_500 } else { 5_000 }
        } else if said_submit {
            if elapsed < 80 { 80 } else { 120 }
        } else {
            5000
        };
        let inflight = mail_inflight.load(std::sync::atomic::Ordering::Relaxed);
        let can_poll = if mail_source == flows::MailSource::CustomImap {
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
                if let Some(f) = flows::check_verify_once(mail_source, &email2, &tok2).await {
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
        if said_sent
            && resend_count < 3
            && logging::now_ms() - t0 > match resend_count { 0 => 6_500, 1 => 22_000, _ => 50_000 }
        {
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
        if mail_source == flows::MailSource::CustomImap {
            let imap_u = crate::custom_mail::load_config().imap_user;
            outln(&format!(
                "    Periksa inbox catch-all IMAP ({}) termasuk folder Spam, lalu pastikan MX domain sudah aktif.",
                imap_u
            ));
        } else {
            outln(&format!(
                "    Inbox bisa dibuka manual di tmailgo.com — login: {} / {}",
                email, mail_pw
            ));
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
async fn finalize_phase(f: &BuatFlags, w: SignupWork, auto_switch: bool, tag: &str) -> Option<BuatResult> {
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
            zproc::sleep_ms(if w.mail_source == flows::MailSource::CustomImap { 2_000 } else { 350 }).await;
            for (l, _subj) in flows::list_verify_links(w.mail_source, &email, &w.mail_token).await.into_iter().rev() {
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
            if w.mail_source == flows::MailSource::CustomImap {
                let ccfg = crate::custom_mail::load_config();
                patch.insert(
                    String::from("customDomainMailbox"),
                    serde_json::json!({ "email": email, "imapHost": ccfg.imap_host, "imapUser": ccfg.imap_user }),
                );
                patch.insert(String::from("createdBy"), Value::String(String::from("auto-custom-domain")));
            } else {
                patch.insert(
                    String::from("tmailMailbox"),
                    serde_json::json!({ "email": email, "password": mail_pw }),
                );
                patch.insert(String::from("createdBy"), Value::String(String::from("auto-tmail")));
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
            let pl = baris_status_plan(mname).await;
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
async fn baris_status_plan(mname: &str) -> String {
    let Ok(acc) = store::load_account(mname) else { return String::new() };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return String::new();
    }
    let dev = crate::device::ensure_for_account(mname, &acc.meta);
    let mut attempts_left = 3u32;
    let mut status = 0u16;
    let mut raw_plan: Option<Value> = None;
    let mut buckets_ada = false;
    while attempts_left > 0 {
        attempts_left -= 1;
        let (st, raw) = if attempts_left == 2 {
            // Percobaan pertama memakai hasil paralel dari build_credentials_from_oauth (0ms dari cache RAM)
            net::fetch_account_balance_raw_with_mid_cached(&jwt, &dev.device_mid, 12_000).await
        } else {
            net::fetch_account_balance_raw_with_mid(&jwt, &dev.device_mid).await
        };
        status = st;
        // AMPLOP: plans ada di data.plans (sama seperti preview di cmds_klaim);
        // top-level plans disimpan sebagai fallback — tanpa ini "aktif" tak
        // pernah terbaca meski grant sudah turun.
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
        // tulis ke meta — daftar akun langsung menunjukkan kuota akun baru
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
        zproc::sleep_ms(120).await;
    }
    if buckets_ada || raw_plan.is_some() {
        let pname = raw_plan
            .as_ref()
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("ZCode Start Plan")
            .to_string();
        format!("        {:<9}: {} — aktif otomatis", "Plan", pname)
    } else if status == 200 {
        String::from("        Plan     : Start Plan — belum aktif, dipantau otomatis")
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
async fn buat_satu_akun(f: &BuatFlags, seq: usize, proxies: &[String]) -> Option<BuatResult> {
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
async fn buat_satu_akun_slot(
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

/// Input user "mau buat berapa akun" -> jumlah valid (kosong = 1).
/// Dipakai juga alur daftar-lewat-undangan (cmds_referral) supaya konsisten.
pub(crate) fn parse_jumlah_akun(s: &str) -> Option<usize> {
    let t = s.trim();
    if t.is_empty() {
        return Some(1);
    }
    t.parse::<usize>().ok().filter(|n| *n >= 1)
}

/// Batas pemakaian IP yang sama berturut-turut di mode manual: 5 signup sukses
/// per IP; yang ke-6 dengan IP sama ditolak — wajib ganti IP dulu.
pub(crate) const MAKS_PAKAI_IP_SAMA: u64 = 5;

/// Mode tanpa proxy: cek IP keluar SEBELUM akun dibuat, sekaligus hitung
/// sisa kuota IP saat ini (1..=5). Return `(ip, sisa_slot)`.
pub(crate) async fn pastikan_ip_baru_kuota(_n: usize) -> Option<(String, usize)> {
    loop {
        if is_create_cancelled() {
            return None;
        }
        let Some(ip) = net::exit_ip(8000).await else {
            outln("  [IP] Gagal memeriksa IP. Periksa koneksi internet.");
            if !prompt_ip_retry(
                "Gagal Memeriksa IP",
                "Koneksi internet terputus atau gagal memeriksa alamat IP.\n\nPeriksa jaringan / VPN Anda, lalu klik Periksa Ulang.",
            ) {
                return None;
            }
            continue;
        };
        let terpakai = ip_used_count(&ip);
        if terpakai >= MAKS_PAKAI_IP_SAMA {
            notify_ip_status(&ip, terpakai.min(MAKS_PAKAI_IP_SAMA), 0);
            outln(&format!(
                "  [IP] {} — Batas penggunaan tercapai ({}/{}). Silakan ganti IP.",
                ip, terpakai, MAKS_PAKAI_IP_SAMA
            ));
            let msg = format!(
                "IP Anda ({}) sudah dipakai membuat {}/{} akun.\n\nSetiap IP hanya bisa dipakai maksimal 5 akun — wajib ganti IP dulu (pindah server VPN atau mode pesawat hotspot), lalu klik Periksa Ulang.",
                ip, terpakai, MAKS_PAKAI_IP_SAMA
            );
            if !prompt_ip_retry("Ganti IP Diperlukan — Batas 5 Akun Tercapai", &msg) {
                return None;
            }
            continue;
        }
        let sisa = MAKS_PAKAI_IP_SAMA.saturating_sub(terpakai) as usize;
        notify_ip_status(&ip, terpakai, sisa);
        if terpakai == 0 {
            outln(&format!(
                "  [IP] {} — IP baru terdeteksi | Slot tersedia: {}/{}",
                ip, sisa, MAKS_PAKAI_IP_SAMA
            ));
        } else {
            outln(&format!(
                "  [IP] {} — Slot tersedia: {}/{}",
                ip, sisa, MAKS_PAKAI_IP_SAMA
            ));
        }
        return Some((ip, sisa));
    }
}

pub(crate) async fn pastikan_ip_baru(n: usize) -> Option<String> {
    pastikan_ip_baru_kuota(n).await.map(|(ip, _)| ip)
}

/// Catat IP signup sukses (state lastSignupIp + lastSignupIpCount + signupIpHistory 24 jam):
/// setiap IP maksimal 5 akun — riwayat 24 jam menjaga batas tetap akurat walau user
/// berpindah-pindah IP lalu tidak sengaja kembali ke IP yang sudah penuh 5/5.
pub(crate) fn catat_ip_signup_sukses(ip: &str) {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _g = LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap();
    let mut st = store::load_state();
    let now = logging::now_ms();
    let hitung = ip_used_count_from_state(&st, ip, now) + 1;
    let obj = store::state_obj_mut(&mut st);
    obj.insert(String::from("lastSignupIp"), Value::String(String::from(ip)));
    obj.insert(String::from("lastSignupIpCount"), Value::from(hitung));
    let hist = obj
        .entry(String::from("signupIpHistory"))
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !hist.is_object() {
        *hist = Value::Object(serde_json::Map::new());
    }
    if let Some(map) = hist.as_object_mut() {
        map.retain(|_, v| {
            let ts = v.get("updatedAt").and_then(|x| x.as_i64()).unwrap_or(0);
            ts > 0 && now.saturating_sub(ts) < IP_HISTORY_TTL_MS
        });
        map.insert(
            ip.to_string(),
            serde_json::json!({ "count": hitung, "updatedAt": now }),
        );
    }
    store::save_state(&st);
}

/// zr buat [--count N] [--mode proxy|manual] [--switch|--no-switch] [--name X]
///         [--timeout dtk] [--manual]
pub async fn cmd_buat(args: &[String]) -> AResult<()> {
    let _run_guard = CreateRunGuard::enter();
    let mut f = parse_buat_flags(args);
    store::acquire_login_lock();
    std::thread::spawn(|| browser::clean_stale_login_profiles());
    USER_CLOSED_WINDOW.store(false, std::sync::atomic::Ordering::Relaxed);
    tokio::spawn(async {
        let _ = flows::tmail_domains().await;
    });
    std::thread::spawn(|| {
        for n in store::list_account_names() {
            let _ = store::load_account_meta_only(&n);
        }
    });
    // header kotak gaya menu utama / Tambah Akun + margin atas yang sama —
    // hanya tampilan; alur pembuatan di bawahnya tidak berubah. Layar dibersihkan
    // dulu: tiap putaran (termasuk "Buat Akun Lagi") kembali ke tampilan awal.
    crate::menu::clear_screen();
    crate::menu::top_margin();
    let src_label = {
        let cc = crate::custom_mail::load_config();
        if !cc.domains.is_empty() && cc.imap_ready() && cc.mode != crate::custom_mail::DomainMode::TmailOnly {
            format!("  Sumber email: Domain Sendiri ({})", cc.domains.len())
        } else {
            String::from("  Sumber email: tmailgo.com")
        }
    };
    logging::out_raw(&format!("╭─ PEMBUATAN AKUN OTOMATIS {}╮\n", "─".repeat(14)));
    logging::out_raw(&format!(
        "│{}│\n",
        store::pad_end(&src_label, 40)
    ));
    logging::out_raw(&format!("╰{}╯\n\n", "─".repeat(40)));

    if let Err(e) = flows::ensure_signup_domain_available().await {
        outln(&format!("  [!] {}", e));
        return Ok(());
    }

    // [Tanya 1] jumlah akun — dilewati bila sudah diberi lewat --count
    if !f.count_given {
        outln("  Berapa akun yang ingin dibuat?");
        outln("  Kosongkan / 1 = otomatis munculkan sisa slot IP sekaligus (maks 5).");
        outln("");
        loop {
            let j = logging::prompt("  Jumlah  › ");
            let jt = j.trim();
            if jt == "0" || jt.eq_ignore_ascii_case("b") {
                METODE_BATAL.store(true, std::sync::atomic::Ordering::SeqCst);
                return Ok(());
            }
            match parse_jumlah_akun(&j) {
                Some(n) => {
                    f.count = n;
                    break;
                }
                None => outln("  [x] Isi angka >= 1 (atau 0 untuk kembali)."),
            }
        }
    }

    // Langsung proses dengan Mode Manual IP (tanpa menanyakan metode proxy lagi).
    f.ip_manual = Some(true);
    let proxies: Vec<String> = Vec::new();
    outln("");
    let mut created: Vec<BuatResult> = Vec::new();
    if proxies.is_empty() {
        // Mode Manual IP: buka sekaligus sebanyak sisa slot IP yang tersedia (hingga 5 paralel!)
        let mut done_slots = 0usize;
        let mut first_wave = true;
        while done_slots < f.count {
            let Some((ip, sisa_slot)) = pastikan_ip_baru_kuota(done_slots + 1).await else {
                outln("  [i] Dihentikan sebelum target tercapai.");
                break;
            };
            if first_wave && !f.count_given && f.count == 1 {
                f.count = sisa_slot;
            }
            first_wave = false;
            let wave_size = (f.count - done_slots).min(sisa_slot).max(1);
            FIRST_AKTIF_PRINTED.store(false, std::sync::atomic::Ordering::SeqCst);
            crate::cmds_klaim::captcha_window::reset_window_slots();
            let mut handles = Vec::with_capacity(wave_size);
            for idx in 0..wave_size {
                let seq = done_slots + idx + 1;
                let f_clone = f.clone();
                let ip_clone = ip.clone();
                handles.push(tokio::spawn(async move {
                    buat_satu_akun_slot(f_clone, seq, wave_size, ip_clone).await
                }));
            }
            let mut wave_ok = 0usize;
            for h in handles {
                if let Ok(Some(res)) = h.await {
                    created.push(res);
                    wave_ok += 1;
                }
            }
            done_slots += wave_size;
            if wave_ok == 0 && user_closed_window() {
                outln("  [i] Dihentikan: kotak captcha ditutup.");
                break;
            }
        }
    } else {
        for n in 1..=f.count {
            if f.count > 1 {
                outln(&format!("\n  ===== Akun {}/{} =====", n, f.count));
            }
            // gerbang rotasi IP: bila SEMUA proxy masih jeda 24 jam, berhenti
            // bersih — IP yang sudah membuat akun hari ini tidak dipaksa-pakai
            if !proxies.is_empty() && f.proxy.is_empty() {
                let (siap, _) = crate::cmds_proxy::ready_snapshot();
                if siap == 0 {
                    outln("  [!] Semua proxy Webshare sudah dipakai.");
                    if let Some(ms) = crate::cmds_proxy::earliest_ready_in_ms() {
                        outln(&format!(
                            "      Proxy berikutnya tersedia dalam {}.",
                            crate::cmds_proxy::fmt_sisa(ms)
                        ));
                    }
                    break;
                }
            }
            if let Some(res) = buat_satu_akun(&f, n, &proxies).await {
                created.push(res);
            } else if user_closed_window() {
                outln("  [i] Dihentikan: kotak captcha ditutup.");
                break;
            }
        }
    }
    logging::set_active_proxy("");
    crate::device::set_active(None);
    if created.is_empty() {
        return Ok(());
    }
    outln(&format!(
        "  Selesai: {}/{} akun baru tersimpan.",
        created.len(),
        f.count
    ));
    // akun baru belum punya kuota sampai plan-nya diklaim. Klaim penuh via API
    // TANPA membuka aplikasi ZCode: zr klaim mengambil id plan dari daftar
    // preview akun itu sendiri, lalu captcha + POST claim.
    let new_names: Vec<String> = created
        .iter()
        .filter_map(|c| c.meta.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    if !new_names.is_empty() {
        // klaim langsung tanpa bertanya — akun baru belum punya kuota sampai
        // plan-nya aktif (batal manual: zr klaim). ProgresWatcher tampil dengan
        // awalan [WATCHER] di jendela/proses yang sama. Tanpa referral:
        // menu [4] murni pembuatan akun — referral hanya manual via menu [5].
        crate::cmds_klaim::spawn_claim_watcher(new_names, false);
    }
    // multi-akun + --switch eksplisit -> aktifkan yang terakhir dibuat
    if f.count > 1 && f.switch_flag == Some(true) {
        if let Some(last) = created.last().and_then(|c| c.meta.get("name").and_then(|v| v.as_str()).map(|s| s.to_string())) {
            outln(&format!("  Mengaktifkan akun terakhir (\"{}\") + restart ZCode ...", last));
            if let Err(e) = zproc::perform_switch(&last, zproc::SwitchMode::Restart, true).await {
                outln(&format!("[x] Ganti akun gagal: {} (coba: zr switch {})", e.msg, last));
                logging::set_exit_code(1);
            }
        }
    }
    // Pilihan akhir: semua akun sesuai jumlah sudah dibuat — JANGAN langsung
    // ke menu utama, tawarkan membuat lagi. (Masuk sini hanya bila ada akun
    // yang jadi; gagal semua / jendela ditutup tetap langsung ke menu.)
    outln("");
    outln("  [1] Buat Akun Lagi");
    outln("  [0] Kembali");
    outln("");
    if logging::prompt("  Pilih  › ").trim() == "1" {
        // ulangi seluruh sesi: jumlah & metode ditanya ulang (argumen CLI tidak
        // dibawa — putaran baru murni pilihan user)
        return buat_sesi_lagi().await;
    }
    Ok(())
}

/// Cek status IP keluar & sisa slot untuk GUI (tanpa memblokir prompt).
/// Return `(ip, used_on_this_ip, remaining_slots)`.
pub async fn check_ip_quota_status() -> Option<(String, u64, usize)> {
    let ip = net::exit_ip(8000).await?;
    let terpakai = ip_used_count(&ip).min(MAKS_PAKAI_IP_SAMA);
    let sisa = MAKS_PAKAI_IP_SAMA.saturating_sub(terpakai) as usize;
    Some((ip, terpakai, sisa))
}

/// Entry khusus GUI desktop untuk membuat akun otomatis tanpa ASCII header
/// atau prompt console "Buat Akun Lagi". Mendukung mode Manual IP (paralel
/// maks 5 slot per IP) maupun Pool Proxy Webshare.
/// `count == 0` di mode Manual IP = otomatis pakai seluruh sisa slot IP saat ini.
/// `prefetched_ip` opsional dari pra-cek IP saat klik Buat Akun agar tidak cek IP dua kali.
pub async fn cmd_buat_gui(
    count: usize,
    use_proxy: bool,
    auto_switch: bool,
    mut prefetched_ip: Option<(String, usize)>,
) -> AResult<usize> {
    let _run_guard = CreateRunGuard::enter();
    let mut f = BuatFlags {
        count: if count == 0 { 1 } else { count },
        switch_flag: if auto_switch { Some(true) } else { Some(false) },
        name: None,
        timeout_sec: 0,
        manual: false,
        password: None,
        proxy: String::new(),
        ip_manual: Some(!use_proxy),
        count_given: count > 0,
    };
    store::acquire_login_lock();
    std::thread::spawn(|| browser::clean_stale_login_profiles());
    USER_CLOSED_WINDOW.store(false, std::sync::atomic::Ordering::Relaxed);
    tokio::spawn(async {
        let _ = flows::tmail_domains().await;
    });
    std::thread::spawn(|| {
        for n in store::list_account_names() {
            let _ = store::load_account_meta_only(&n);
        }
    });

    let proxies: Vec<String> = if use_proxy {
        crate::cmds_proxy::load_pool()
    } else {
        Vec::new()
    };
    if use_proxy && proxies.is_empty() {
        outln("[!] Pool proxy Webshare kosong — tambahkan proxy dulu di tab Alat & Pengaturan.");
        return Ok(0);
    }

    if let Err(e) = flows::ensure_signup_domain_available().await {
        outln(&format!("[!] {}", e));
        return Ok(0);
    }

    let mut created: Vec<BuatResult> = Vec::new();
    if !use_proxy {
        let mut done_slots = 0usize;
        let mut first_wave = true;
        while done_slots < f.count {
            if is_create_cancelled() {
                outln("[i] Pembuatan akun dibatalkan.");
                break;
            }
            let (ip, sisa_slot) = if let Some((p_ip, p_rem)) = prefetched_ip.take().filter(|(_, r)| *r > 0) {
                let terpakai = MAKS_PAKAI_IP_SAMA.saturating_sub(p_rem as u64);
                notify_ip_status(&p_ip, terpakai, p_rem);
                if terpakai == 0 {
                    outln(&format!(
                        "  [IP] {} — IP baru terdeteksi | Slot tersedia: {}/{}",
                        p_ip, p_rem, MAKS_PAKAI_IP_SAMA
                    ));
                } else {
                    outln(&format!(
                        "  [IP] {} — Slot tersedia: {}/{}",
                        p_ip, p_rem, MAKS_PAKAI_IP_SAMA
                    ));
                }
                (p_ip, p_rem)
            } else {
                let Some(pair) = pastikan_ip_baru_kuota(done_slots + 1).await else {
                    outln("[i] Pembuatan akun dihentikan sebelum target tercapai.");
                    break;
                };
                pair
            };
            if is_create_cancelled() {
                outln("[i] Pembuatan akun dibatalkan.");
                break;
            }
            if first_wave && !f.count_given {
                f.count = sisa_slot.max(1);
            }
            first_wave = false;
            let wave_size = (f.count - done_slots).min(sisa_slot).max(1);
            FIRST_AKTIF_PRINTED.store(false, std::sync::atomic::Ordering::SeqCst);
            crate::cmds_klaim::captcha_window::reset_window_slots();
            let mut handles = Vec::with_capacity(wave_size);
            for idx in 0..wave_size {
                let seq = done_slots + idx + 1;
                let f_clone = f.clone();
                let ip_clone = ip.clone();
                handles.push(tokio::spawn(async move {
                    buat_satu_akun_slot(f_clone, seq, wave_size, ip_clone).await
                }));
            }
            let mut wave_ok = 0usize;
            for h in handles {
                if let Ok(Some(res)) = h.await {
                    created.push(res);
                    wave_ok += 1;
                }
            }
            done_slots += wave_size;
            if is_create_cancelled() {
                outln("[i] Pembuatan akun dibatalkan.");
                break;
            }
            if wave_ok == 0 && user_closed_window() {
                outln("[i] Dihentikan: kotak captcha ditutup.");
                break;
            }
        }
    } else {
        for n in 1..=f.count {
            if is_create_cancelled() {
                outln("[i] Pembuatan akun dibatalkan.");
                break;
            }
            if f.count > 1 {
                outln(&format!("===== Akun {}/{} =====", n, f.count));
            }
            let (siap, _) = crate::cmds_proxy::ready_snapshot();
            if siap == 0 {
                outln("[!] Semua proxy Webshare masih dalam masa jeda/karantina.");
                if let Some(ms) = crate::cmds_proxy::earliest_ready_in_ms() {
                    outln(&format!(
                        "Proxy berikutnya tersedia dalam {}.",
                        crate::cmds_proxy::fmt_sisa(ms)
                    ));
                }
                break;
            }
            if let Some(res) = buat_satu_akun(&f, n, &proxies).await {
                created.push(res);
                notify_slot_saved();
            } else if is_create_cancelled() {
                outln("[i] Pembuatan akun dibatalkan.");
                break;
            } else if user_closed_window() {
                outln("[i] Dihentikan: kotak captcha ditutup.");
                break;
            }
        }
    }

    logging::set_active_proxy("");
    crate::device::set_active(None);
    if created.is_empty() {
        return Ok(0);
    }
    let total_ok = created.len();
    outln(&format!("[OK] Selesai: {}/{} akun baru tersimpan.", total_ok, f.count));
    let new_names: Vec<String> = created
        .iter()
        .filter_map(|c| c.meta.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    if !new_names.is_empty() {
        crate::cmds_klaim::spawn_claim_watcher(new_names, false);
    }
    if auto_switch {
        if let Some(last) = created
            .last()
            .and_then(|c| c.meta.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
        {
            outln(&format!("Mengaktifkan akun terakhir (\"{}\") + restart ZCode ...", last));
            if let Err(e) = zproc::perform_switch(&last, zproc::SwitchMode::Restart, true).await {
                outln(&format!("[x] Ganti akun gagal: {}", e.msg));
            }
        }
    }
    Ok(total_ok)
}

/// Rekursi sesi buat — lewat `dyn Future` supaya tipe future cmd_buat tidak
/// rekursif tanpa indireksi (E0733). Kedalaman = berapa kali user memilih [1].
fn buat_sesi_lagi() -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::store::AResult<()>>>> {
    Box::pin(cmd_buat(&[]))
}

#[cfg(test)]
mod tests {
    use super::{
        blocked_entries_from_state, fmt_cooldown_remaining, ip_used_count_from_state,
        parse_jumlah_akun, remember_blocked_in_state, BLOCKED_DOMAIN_TTL_MS, IP_HISTORY_TTL_MS,
    };

    #[test]
    fn jumlah_akun_dari_input_user() {
        assert_eq!(parse_jumlah_akun(""), Some(1)); // Enter = default 1
        assert_eq!(parse_jumlah_akun("   "), Some(1));
        assert_eq!(parse_jumlah_akun("3"), Some(3));
        assert_eq!(parse_jumlah_akun(" 12 "), Some(12));
        assert_eq!(parse_jumlah_akun("0"), None);
        assert_eq!(parse_jumlah_akun("-2"), None);
        assert_eq!(parse_jumlah_akun("abc"), None);
        assert_eq!(parse_jumlah_akun("3,5"), None);
    }

    #[test]
    fn riwayat_ip_lima_akun_tetap_akurat() {
        let now = 10_000_000_000i64;
        let st = serde_json::json!({
            "lastSignupIp": "1.1.1.1",
            "lastSignupIpCount": 2,
            "signupIpHistory": {
                "2.2.2.2": { "count": 5, "updatedAt": now - 60_000 },
                "3.3.3.3": { "count": 5, "updatedAt": now - IP_HISTORY_TTL_MS - 1000 }
            }
        });
        assert_eq!(ip_used_count_from_state(&st, "1.1.1.1", now), 2);
        assert_eq!(ip_used_count_from_state(&st, "2.2.2.2", now), 5);
        assert_eq!(ip_used_count_from_state(&st, "3.3.3.3", now), 0);
        assert_eq!(ip_used_count_from_state(&st, "4.4.4.4", now), 0);
    }

    #[test]
    fn blokir_domain_jeda_satu_minggu_dan_jeda_ulang_bila_diblokir_lagi() {
        assert_eq!(BLOCKED_DOMAIN_TTL_MS, 7 * 24 * 3600 * 1000);
        let t0 = 1_800_000_000_000i64;
        let mut st = serde_json::json!({});

        // Hari 0: claude.pk diblokir
        assert!(remember_blocked_in_state(&mut st, "Claude.PK", t0));

        // Hari 6 jam 23: masih diblokir, TIDAK boleh dipakai
        let t_before = t0 + BLOCKED_DOMAIN_TTL_MS - 3_600_000;
        let (active1, _) = blocked_entries_from_state(&mut st, t_before);
        assert_eq!(active1.len(), 1);
        assert_eq!(active1[0].0, "claude.pk");
        assert_eq!(active1[0].2, 3_600_000);
        assert_eq!(fmt_cooldown_remaining(active1[0].2), "1 jam");

        // Hari 7 + 1 detik: otomatis terbuka kembali untuk dicoba lagi
        let t_after_week = t0 + BLOCKED_DOMAIN_TTL_MS + 1_000;
        let (active2, dirty2) = blocked_entries_from_state(&mut st, t_after_week);
        assert!(dirty2);
        assert!(active2.is_empty());

        // Dicoba lagi dan ternyata masih diblokir -> jeda 1 minggu penuh lagi!
        assert!(remember_blocked_in_state(&mut st, "claude.pk", t_after_week));
        let (active3, _) = blocked_entries_from_state(&mut st, t_after_week + 60_000);
        assert_eq!(active3.len(), 1);
        assert_eq!(active3[0].0, "claude.pk");
        assert_eq!(active3[0].2, BLOCKED_DOMAIN_TTL_MS - 60_000);
        assert_eq!(fmt_cooldown_remaining(active3[0].2), "6 hari 23 jam");
    }
}
