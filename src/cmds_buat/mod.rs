// cmds_buat/mod.rs — Perintah buat akun otomatis (CLI & GUI), kuota IP & submodul
mod domain_block;
mod pipeline;

#[allow(unused_imports)]
pub(crate) use domain_block::{
    blocked_mail_domains, blocked_mail_domains_info, clear_blocked_mail_domains,
    fmt_cooldown_remaining, is_domain_known_no_plan, is_mail_domain_blocked,
    record_domain_plan_outcome, remember_blocked_mail_domain, soonest_blocked_hint,
    BLOCKED_DOMAIN_TTL_MS,
};
#[allow(unused_imports)]
use domain_block::*;
#[allow(unused_imports)]
use pipeline::*;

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
        if !cc.domains.is_empty() && cc.custom_ready() && cc.mode != crate::custom_mail::DomainMode::TmailOnly {
            let tag = match cc.active_backend() {
                Some(crate::custom_mail::ReceiverBackend::WorkerApi) => "Worker",
                _ => "IMAP",
            };
            format!("  Sumber email: Domain Sendiri ({}, {})", cc.domains.len(), tag)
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
