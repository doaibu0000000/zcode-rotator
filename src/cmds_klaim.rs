// cmds_klaim.rs — KLAIM PLAN VIA API (zr klaim [nomor|nama])
// Endpoint billing/claim menuntut verifikasi captcha Aliyun: hasil geseran
// manusia di jendela kecil dikirim ke server sebagai header
// X-Aliyun-Captcha-Verify-Param (+ region). Konfigurasi captcha & id plan
// diambil dari /api/v1/client/configs (sama seperti aplikasi). Port cmdKlaim
// dari zcode-rotator.js.
use crate::browser;
use crate::logging::{self, outln};
use crate::net::{self, ReqSpec};
use crate::store::{self, AResult};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

pub async fn fetch_zcode_client_configs() -> Value {
    let ver = net::zcode_app_version();
    let spec = ReqSpec::get(format!(
        "https://zcode.z.ai/api/v1/client/configs?app_version={}&platform={}",
        ver,
        net::client_platform_key()
    ))
    .header("User-Agent", format!("ZCode/{}", ver))
    .header("Accept", "application/json")
    .timeout(15000);
    match net::smart_fetch(spec).await {
        Ok(r) => serde_json::from_str::<Value>(&r.text)
            .ok()
            .and_then(|j| j.get("data").and_then(|d| d.get("configs")).cloned())
            .unwrap_or_else(|| json!({})),
        Err(_) => json!({}),
    }
}

/// POST billing/claim dengan deviceMid EKSPLISIT (aman dari task latar).
pub async fn claim_plan_via_api_with_mid(jwt: &str, plan_id: &str, captcha_param: &str, captcha_region: &str, mid: &str) -> (u16, Option<Value>, String) {
    let mut spec = net::balance_headers_spec_with_mid(
        net::Method::POST,
        "https://zcode.z.ai/api/v1/zcode-plan/billing/claim",
        jwt,
        mid,
    )
    .header("Content-Type", "application/json")
    .header("X-Aliyun-Captcha-Verify-Param", captcha_param)
    .body(json!({ "plan_id": plan_id }).to_string());
    if !captcha_region.is_empty() {
        spec = spec.header("X-Aliyun-Captcha-Verify-Region", captcha_region);
    }
    match net::smart_fetch(spec).await {
        Ok(r) => (r.status, serde_json::from_str(&r.text).ok(), r.text),
        Err(e) => (0, None, e.msg),
    }
}

/// POST billing/claim (deviceMid dari device aktif / fallback PC).
pub async fn claim_plan_via_api(jwt: &str, plan_id: &str, captcha_param: &str, captcha_region: &str) -> (u16, Option<Value>, String) {
    let mid = crate::device::active_device_mid().unwrap_or_else(net::zcode_device_mid);
    claim_plan_via_api_with_mid(jwt, plan_id, captcha_param, captcha_region, &mid).await
}

/// Plan terkini akun (raw dari billing/balance).
pub async fn fetch_raw_plans(jwt: &str) -> Vec<String> {
    let bal_url = net::zcode_balance_url();
    let spec = net::balance_headers_spec(net::Method::GET, &bal_url, jwt);
    let Ok(r) = net::smart_fetch(spec).await else { return Vec::new() };
    let Ok(j) = serde_json::from_str::<Value>(&r.text) else { return Vec::new() };
    j.get("data")
        .and_then(|d| d.get("plans"))
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("plan_id").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Preview dengan deviceMid EKSPLISIT (aman dipanggil dari task latar).
pub async fn fetch_claim_preview_with_mid(jwt: &str, mid: &str) -> (u16, Vec<Value>) {
    let url = format!(
        "https://zcode.z.ai/api/v1/zcode-plan/billing/preview?app_version={}&platform={}",
        net::zcode_app_version(),
        net::client_platform_key()
    );
    let spec = net::balance_headers_spec_with_mid(net::Method::GET, &url, jwt, mid);
    match net::smart_fetch(spec).await {
        Ok(r) => {
            let plans = serde_json::from_str::<Value>(&r.text)
                .ok()
                .and_then(|j| j.get("data").and_then(|d| d.get("plans")).and_then(|p| p.as_array()).cloned())
                .unwrap_or_default();
            (r.status, plans)
        }
        Err(_) => (0, Vec::new()),
    }
}

/// Plan terkini yang bisa diklaim akun ini (cara aplikasi: billing/preview).
pub async fn fetch_claim_preview(jwt: &str) -> (u16, Vec<Value>) {
    let mid = crate::device::active_device_mid().unwrap_or_else(net::zcode_device_mid);
    fetch_claim_preview_with_mid(jwt, &mid).await
}

/// Plan terbaik untuk diklaim: prioritas tertinggi (id mengandung "start"
/// menang bila prioritas sama) + ringkasan grant unit-nya.
pub fn pick_claim_plan(plans: &[Value]) -> Option<(String, String, String)> {
    let mut best: Option<(i64, bool, &Value)> = None;
    for p in plans {
        let id = p.get("plan_id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let prio = p.get("priority").and_then(|v| v.as_i64()).unwrap_or(0);
        let is_start = id.to_lowercase().contains("start");
        let better = match &best {
            None => true,
            Some((bp, bs, _)) => prio > *bp || (prio == *bp && is_start && !*bs),
        };
        if better {
            best = Some((prio, is_start, p));
        }
    }
    let (_, _, p) = best?;
    let id = p.get("plan_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let name = p
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let grants: Vec<String> = p
        .get("entitlements")
        .and_then(|e| e.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let g = e.get("grant_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let s = e.get("show_name").and_then(|v| v.as_str()).unwrap_or("");
                    if g > 0.0 && !s.is_empty() {
                        Some(format!("{} {}", s, g as u64))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Some((id, name, grants.join(", ")))
}

pub async fn cmd_klaim(args: &[String]) -> AResult<()> {
    let plan_arg = args
        .iter()
        .position(|a| a == "--plan")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let semua = args.iter().any(|a| a == "--semua" || a == "--all");
    browser::clean_stale_login_profiles();
    let names = store::list_account_names();
    if names.is_empty() {
        outln("Belum ada akun tersimpan.");
        logging::set_exit_code(1);
        return Ok(());
    }
    if semua {
        // klaim semua akun: yang preview-nya masih kosong dilewati tanpa captcha
        for n in &names {
            outln("");
            outln(&format!("  ===== {} =====", n));
            let _ = klaim_for_account(n, &plan_arg).await;
        }
        outln("");
        outln("  Selesai. Akun yang masih \"belum ada plan\" berarti tawarannya BELUM dibuat");
        outln("  server (normal untuk akun baru, dibuat beberapa menit kemudian) —");
        outln("  ulangi: zr klaim --semua 5-15 menit lagi.");
        return Ok(());
    }
    let target = args
        .iter()
        .find(|a| !a.starts_with("--") && a.as_str() != plan_arg)
        .cloned();
    let mut name = match &target {
        Some(t) => store::resolve_account_name(t, &names),
        None => store::detect_active_account().map(|(n, _)| n),
    };
    if name.is_none() && target.is_some() {
        outln(&format!(
            "[x] Akun \"{}\" tidak ditemukan. Gunakan: zr klaim <nomor|nama>",
            target.unwrap_or_default()
        ));
        logging::set_exit_code(1);
        return Ok(());
    }
    if name.is_none() {
        store::print_account_list(&names);
        let pick = logging::prompt("Klaim plan untuk akun nomor (Enter = batal): ").trim().to_string();
        if pick.is_empty() {
            return Ok(());
        }
        name = store::resolve_account_name(&pick, &names);
        if name.is_none() {
            outln("[x] Pilihan tidak dikenali.");
            logging::set_exit_code(1);
            return Ok(());
        }
    }
    let name = name.unwrap();
    klaim_for_account(&name, &plan_arg).await
}

/// Klaim untuk SATU akun: identitas per akun (deviceMid/proxy) -> preview
/// (dipoll, tawaran dibuat server asinkron) -> captcha -> POST claim.
async fn klaim_for_account(name: &str, plan_arg: &str) -> AResult<()> {
    store::acquire_login_lock();
    let acc = store::load_account(&name)?;
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        outln("[x] Snapshot ini tidak berisi token ZCode yang bisa dibaca.");
        logging::set_exit_code(1);
        return Ok(());
    }
    outln("");
    outln(&format!(
        "  KLAIM PLAN VIA API — {} (snapshot \"{}\")",
        store::display_name(store::account_identity(&acc.cred_obj).as_ref(), &name),
        name
    ));
    outln("  -----------------------------------------------------------");

    // device milik akun harus AKTIF dulu supaya preview & klaim membawa
    // X-Device-Mid milik akun ini (bukan ID PC)
    let mut dev = crate::device::ensure_for_account(&name, &acc.meta);
    crate::device::set_active(Some(dev.clone()));
    outln(&format!("  [DEV] DeviceMid akun: {}", dev.device_mid));

    // Klaim selalu koneksi LANGSUNG — pool proxy Webshare kini KHUSUS
    // menu [4] "Buat akun baru", tidak dipakai fitur lain.
    logging::set_active_proxy("");
    outln("  [IP] Klaim lewat koneksi langsung (proxy hanya untuk menu [4]).");
    match net::exit_ip(8000).await {
        Some(ip) => outln(&format!("        IP keluar : {}", ip)),
        None => outln("        [!] Cek IP keluar gagal — jaringan bermasalah"),
    }

    // ===== replikasi sesi-start aplikasi: panggilan billing pertama akun =====
    // Di aplikasi asli, billing/balance adalah panggilan pertama saat sesi akun
    // dibuat — saat itulah server menyediakan tawaran Start Plan untuk device
    // tersebut. Tanpa ini, deviceMid akun tidak pernah "terlihat" server.
    let bal_url = net::zcode_balance_url();
    let bal_spec = net::balance_headers_spec_with_mid(
        net::Method::GET,
        &bal_url,
        &jwt,
        &dev.device_mid,
    );
    let _ = net::smart_fetch(bal_spec).await;

    // ===== plan_id dari PREVIEW AKUN (cara aplikasi) =====
    outln("  Cek plan yang bisa diklaim untuk akun ini (billing/preview) ...");
    let mut preview = fetch_claim_preview(&jwt).await;
    if preview.0 == 200 && preview.1.is_empty() {
        // tawaran dibuat server beberapa saat setelah akun jadi — poll CEPAT
        // (2 dtk, total ±150 dtk): begitu tawaran muncul, captcha langsung
        // terbuka — tanpa jeda 15 dtk antar cek
        let t0 = logging::now_ms();
        let mut rotated = false;
        let mut last_report = t0;
        while logging::now_ms() - t0 < 150_000 {
            crate::zproc::sleep_ms(2000).await;
            preview = fetch_claim_preview(&jwt).await;
            if !(preview.0 == 200 && preview.1.is_empty()) {
                break;
            }
            if !rotated && logging::now_ms() - t0 > 75_000 {
                // asuransi di tengah: deviceMid dirotasi + balance ulang —
                // replikasi "device baru" penuh untuk akun yang sama
                rotated = true;
                dev.device_mid = crate::net::generate_uuid_v4();
                let mut patch = serde_json::Map::new();
                patch.insert(String::from("deviceProfile"), dev.to_json());
                store::save_account_meta(name, &patch);
                crate::device::set_active(Some(dev.clone()));
                outln(&format!("  [i] DeviceMid dirotasi: {} — balance ulang ...", dev.device_mid));
                let bal_url = net::zcode_balance_url();
                let bal_spec = net::balance_headers_spec_with_mid(
                    net::Method::GET,
                    &bal_url,
                    &jwt,
                    &dev.device_mid,
                );
                let _ = net::smart_fetch(bal_spec).await;
            }
            if logging::now_ms() - last_report >= 10_000 {
                last_report = logging::now_ms();
                outln(&format!(
                    "  [i] menunggu tawaran server ({}s) ...",
                    (logging::now_ms() - t0) / 1000
                ));
            }
        }
    }
    let plan_id;
    match preview {
        (200, ref plans) if !plans.is_empty() => {
            let (pid, pname, grants) = pick_claim_plan(plans).unwrap();
            plan_id = if plan_arg.is_empty() { pid.clone() } else { plan_arg.to_string() };
            if !plan_arg.is_empty() && !plans.iter().any(|p| p.get("plan_id").and_then(|v| v.as_str()) == Some(plan_arg)) {
                outln(&format!("  [!] --plan {} tidak ada di daftar akun ini — dipakai apa adanya.", plan_arg));
            }
            outln(&format!("  Plan  : {} ({})", plan_id, if pname.is_empty() { "-" } else { &pname }));
            if !grants.is_empty() {
                outln(&format!("  Isi   : {}", grants));
            }
        }
        (200, _) => {
            outln("  [x] Server belum membuat tawaran plan untuk akun ini (sudah dipoll ±150 dtk).");
            outln("      POLA TERBUKTI: akun yang diaktivasi lewat IP proxy datacenter tidak");
            outln("      mendapat grant plan. Resep yang SELALU berhasil:");
            outln("        1. hotspot seluler + mode pesawat on/off (IP bersih baru)");
            outln("        2. zr buat (mode Manual)  →  watcher mengurus klaim otomatis");
            crate::device::set_active(None);
            logging::set_active_proxy("");
            logging::set_exit_code(1);
            return Ok(());
        }
        (st, _) => {
            outln(&format!("  [!] Preview tidak terbaca (HTTP {}) — pakai cara lama.", st));
            if plan_arg.is_empty() {
                let cfgs = fetch_zcode_client_configs().await;
                plan_id = cfgs
                    .get("startPlanPreview")
                    .and_then(|s| s.get("planId"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| String::from("zcode-v3-start-plan"));
            } else {
                plan_id = plan_arg.to_string();
            }
            outln(&format!("  Plan  : {} (fallback)", plan_id));
        }
    }

    let mut scene = String::from("11xygtvd");
    let mut prefix = String::from("no8xfe");
    let mut region = String::from("sgp");
    let cfgs = fetch_zcode_client_configs().await;
    if let Some(cap) = cfgs.get("captcha") {
        if let Some(sid) = cap.get("sceneId").and_then(|v| v.as_str()) {
            scene = sid.to_string();
            prefix = cap.get("prefix").and_then(|v| v.as_str()).unwrap_or("no8xfe").to_string();
            region = cap.get("region").and_then(|v| v.as_str()).unwrap_or("sgp").to_string();
        }
    }
    outln(&format!(
        "  Captcha: scene {} ({}) — digeser Anda di jendela kecil",
        scene, region
    ));
    let label = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), &name);
    let param = captcha_window::open(
        &label,
        "Klaim Plan ZCode",
        &format!("Geser captcha untuk mengklaim plan <b>{}</b>.", plan_id),
        &scene,
        &prefix,
        &region,
        180_000,
        &logging::get_active_proxy(),
    )
    .await;
    let Some(param) = param else {
        crate::device::set_active(None);
        logging::set_active_proxy("");
        outln("[x] Captcha tidak diselesaikan (timeout). Ulangi: zr klaim");
        logging::set_exit_code(1);
        return Ok(());
    };
    outln("  [OK] Captcha diterima — mengklaim ke server ...");
    let (status, j, _text) = claim_plan_via_api(&jwt, &plan_id, &param, &region).await;
    // identitas device/proxy akun dipakai sampai klaim selesai — baru dilepas
    crate::device::set_active(None);
    logging::set_active_proxy("");
    let j = j.unwrap_or_else(|| json!({}));
    let has_plan = j
        .get("data")
        .and_then(|d| d.get("plan"))
        .map(|p| !p.is_null())
        .unwrap_or(false);
    if status == 200 && j.get("code").and_then(|v| v.as_i64()) == Some(0) && has_plan {
        let pid = j
            .get("data")
            .and_then(|d| d.get("plan"))
            .and_then(|p| p.get("plan_id"))
            .and_then(|v| v.as_str())
            .unwrap_or(&plan_id);
        outln(&format!("  [OK] Plan BERHASIL diklaim: {}", pid));
    } else {
        let msg = j
            .get("message")
            .or_else(|| j.get("msg"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("HTTP {}", status));
        outln(&format!("  [x] Klaim ditolak server: {}", msg));
        let re_eligible = regex::Regex::new(r"(?i)eligible").unwrap();
        let re_gone = regex::Regex::new(r"(?i)no longer|not exist").unwrap();
        let re_target = regex::Regex::new(r"(?i)target").unwrap();
        if re_target.is_match(&msg) {
            outln("      Server tidak menemukan target klaim (id plan ini tidak aktif untuk akun).");
            outln("      Tunggu sebentar lalu ulangi: zr klaim — tool otomatis memakai id dari");
            outln("      daftar preview akun; bila daftarnya kosong, tawarannya memang belum ada.");
        } else if j.get("code").and_then(|v| v.as_i64()) == Some(1004) || re_eligible.is_match(&msg) {
            outln("      Server belum menganggap akun ini memenuhi syarat plan. DeviceMid & proxy");
            outln("      akun ini sudah otomatis diputar — bila masih ditolak: IP proxy untuk");
            outln("      akun ini mungkin juga sudah terpakai klaim (tambah proxy baru di");
            outln("      proxy.json / tunggu jendela waktunya), lalu ulangi: zr klaim");
            outln("      CATATAN: klaim lewat APLIKASI ZCode memakai ID device PC yang sama");
            outln("      untuk semua akun — selalu klaim lewat tool ini (zr klaim).");
        } else if j.get("code").and_then(|v| v.as_i64()) == Some(1001) || re_gone.is_match(&msg) {
            outln("      Id plan tidak tersedia untuk akun ini. Coba id lain: zr klaim --plan <plan_id>");
        }
        logging::set_exit_code(1);
        return Ok(());
    }
    let plans = fetch_raw_plans(&jwt).await;
    outln(&format!(
        "  Plan akun sekarang: {}",
        if plans.is_empty() { String::from("-") } else { plans.join(", ") }
    ));
    outln(&format!(
        "  Sekarang bisa dipakai: menu [1] (Ganti Akun ZCode) atau: zr switch {}",
        name
    ));
    Ok(())
}

// ---------------------------------------------------------------------------
// Jendela captcha: server HTTP lokal satu halaman + browser kecil.
// ---------------------------------------------------------------------------

pub(crate) mod captcha_window {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

    /// Scene captcha Aliyun untuk SIGNUP/SIGNIN chat.z.ai (halaman /auth) —
    /// terverifikasi dari HAR chat.z.ai 2026-12-20 (entries 7/12/15/19):
    /// SceneId "36qgs6xb", prefix "no8xfe", region "sgp", mode "embed",
    /// language "en", UpLang=true, CaptchaType "INPAINTING" (300x300).
    pub const CHAT_AUTH_SCENE: &str = "36qgs6xb";
    pub const CHAT_AUTH_PREFIX: &str = "no8xfe";
    pub const CHAT_AUTH_REGION: &str = "sgp";

    static LAST_CLOSED_BY_USER: AtomicBool = AtomicBool::new(false);
    static WIN_SLOT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    pub(crate) fn reset_window_slots() {
        WIN_SLOT.store(0, Ordering::Relaxed);
    }

    /// Apakah pemanggilan terakhir `open_ex` / `open_chat_auth` dibatalkan
    /// karena pengguna menutup jendela captcha?
    pub(crate) fn last_closed_by_user() -> bool {
        LAST_CLOSED_BY_USER.load(Ordering::SeqCst)
    }

    /// Jendela kecil khusus captcha auth chat.z.ai (signup & signin via request).
    pub(crate) async fn open_chat_auth(
        acc_label: &str,
        title: &str,
        timeout_ms: u64,
        proxy_url: &str,
    ) -> Option<String> {
        open_ex(
            acc_label,
            title,
            "",
            CHAT_AUTH_SCENE,
            CHAT_AUTH_PREFIX,
            CHAT_AUTH_REGION,
            timeout_ms,
            proxy_url,
            "embed",
            true,
        )
        .await
    }

    /// Versi popup + captchaVerifyCallback — dipakai klaim/bind zcode.z.ai.
    pub(crate) async fn open(
        acc_label: &str,
        title: &str,
        desc_html: &str,
        cap_scene: &str,
        cap_prefix: &str,
        cap_region: &str,
        timeout_ms: u64,
        proxy_url: &str,
    ) -> Option<String> {
        open_ex(
            acc_label, title, desc_html, cap_scene, cap_prefix, cap_region,
            timeout_ms, proxy_url, "popup", false,
        )
        .await
    }

    /// Cache SDK `AliyunCaptcha.js` (~226 KB) di RAM + disk (`~/.zcode-rotator/tmp/AliyunCaptcha.js`)
    /// agar disajikan lokal dari `127.0.0.1` dalam <1 ms tanpa unduh ulang dari `o.alicdn.com`.
    fn aliyun_sdk_bytes() -> Option<Arc<Vec<u8>>> {
        static CACHE: std::sync::OnceLock<Mutex<Option<Arc<Vec<u8>>>>> = std::sync::OnceLock::new();
        static FETCHING: AtomicBool = AtomicBool::new(false);
        let slot = CACHE.get_or_init(|| Mutex::new(None));
        if let Some(b) = slot.lock().unwrap().clone() {
            return Some(b);
        }
        let disk_path = logging::tmp_dir().join("AliyunCaptcha.js");
        let mut cached_arc: Option<Arc<Vec<u8>>> = None;
        let mut need_refresh = true;
        if let Ok(bytes) = std::fs::read(&disk_path) {
            if bytes.len() >= 50_000 {
                let arc = Arc::new(bytes);
                *slot.lock().unwrap() = Some(arc.clone());
                cached_arc = Some(arc);
                if let Ok(meta) = std::fs::metadata(&disk_path) {
                    if let Ok(mod_t) = meta.modified() {
                        if mod_t.elapsed().unwrap_or(Duration::from_secs(999_999)) < Duration::from_secs(24 * 3600) {
                            need_refresh = false;
                        }
                    }
                }
            }
        }
        if need_refresh && !FETCHING.swap(true, Ordering::SeqCst) {
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                if let Ok(rt) = rt {
                    rt.block_on(async move {
                        let spec = crate::net::ReqSpec::get(
                            "https://o.alicdn.com/captcha-frontend/aliyunCaptcha/AliyunCaptcha.js",
                        )
                        .timeout(20000);
                        if let Ok(r) = crate::net::smart_fetch(spec).await {
                            let bytes = r.text.into_bytes();
                            if bytes.len() >= 50_000 {
                                let _ = std::fs::write(&disk_path, &bytes);
                                if let Some(s) = CACHE.get() {
                                    *s.lock().unwrap() = Some(Arc::new(bytes));
                                }
                            }
                        }
                        FETCHING.store(false, Ordering::SeqCst);
                    });
                } else {
                    FETCHING.store(false, Ordering::SeqCst);
                }
            });
        }
        cached_arc
    }

    /// `cap_mode` "popup" (captcha muncul setelah klik tombol) atau "embed"
    /// (captcha langsung tampil — seperti halaman /auth chat.z.ai).
    /// `use_success_cb` = pakai callback `success` SDK (param bertanda tangan
    /// isSign, persis integrasi web asli); false = captchaVerifyCallback.
    pub(crate) struct Session {
        rx: Arc<Mutex<mpsc::Receiver<(String, mpsc::Sender<bool>)>>>,
        notify: Arc<tokio::sync::Notify>,
        page_loaded: Arc<AtomicBool>,
        last_ping_ms: Arc<AtomicI64>,
        closed_by_user: Arc<AtomicBool>,
        param_received: Arc<AtomicBool>,
        page_html: Arc<Mutex<String>>,
        base_title: String,
        desc_html: String,
        cap_scene: String,
        cap_prefix: String,
        cap_region: String,
        cap_mode: String,
        use_success_cb: bool,
        child: Arc<Mutex<Option<std::process::Child>>>,
        child_pid: Option<u32>,
        profile: std::path::PathBuf,
        stop_server: Arc<AtomicBool>,
        port: u16,
    }

    fn kill_child_tree(pid: u32) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        #[cfg(unix)]
        {
            unsafe {
                let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        #[cfg(all(not(windows), not(unix)))]
        {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status();
        }
    }

    impl Session {
        pub(crate) fn open_chat_auth(acc_label: &str, title: &str, proxy_url: &str) -> Option<Self> {
            Self::open_ex(
                acc_label,
                title,
                "",
                CHAT_AUTH_SCENE,
                CHAT_AUTH_PREFIX,
                CHAT_AUTH_REGION,
                proxy_url,
                "embed",
                true,
            )
        }

        pub(crate) fn open_ex(
            acc_label: &str,
            title: &str,
            desc_html: &str,
            cap_scene: &str,
            cap_prefix: &str,
            cap_region: &str,
            proxy_url: &str,
            cap_mode: &str,
            use_success_cb: bool,
        ) -> Option<Self> {
            LAST_CLOSED_BY_USER.store(false, Ordering::SeqCst);
            let _ = aliyun_sdk_bytes();
            let (tx, rx) = mpsc::channel::<(String, mpsc::Sender<bool>)>();
            let rx = Arc::new(Mutex::new(rx));
            let notify = Arc::new(tokio::sync::Notify::new());
            let page_loaded = Arc::new(AtomicBool::new(false));
            let last_ping_ms = Arc::new(AtomicI64::new(logging::now_ms()));
            let closed_by_user = Arc::new(AtomicBool::new(false));
            let param_received = Arc::new(AtomicBool::new(false));
            let child_slot: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
            let page_html = Arc::new(Mutex::new(build_page(
                acc_label,
                title,
                desc_html,
                cap_scene,
                cap_prefix,
                cap_region,
                cap_mode,
                use_success_cb,
            )));
            let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
            let port = listener.local_addr().ok()?.port();
            let stop_server = Arc::new(AtomicBool::new(false));
            let srv_stop = stop_server.clone();
            let server_tx = tx.clone();
            let srv_notify = notify.clone();
            let srv_loaded = page_loaded.clone();
            let srv_ping = last_ping_ms.clone();
            let srv_closed = closed_by_user.clone();
            let srv_param_received = param_received.clone();
            let srv_child = child_slot.clone();
            let srv_page = page_html.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    if srv_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let page = srv_page.clone();
                    let tx = server_tx.clone();
                    let notify = srv_notify.clone();
                    let loaded = srv_loaded.clone();
                    let ping = srv_ping.clone();
                    let closed = srv_closed.clone();
                    let param_rec = srv_param_received.clone();
                    let child_bg = srv_child.clone();
                    std::thread::spawn(move || {
                        handle_conn(stream, page, tx, notify, loaded, ping, closed, param_rec, child_bg);
                    });
                }
            });

            let url = format!("http://127.0.0.1:{}/", port);
            let slot_seq = WIN_SLOT.fetch_add(1, Ordering::Relaxed);
            let slot = slot_seq % 5;
            let profile = logging::tmp_dir().join(format!(
                "zr-captcha-{}-{}-{}-{}",
                std::process::id(),
                port,
                slot_seq,
                logging::now_ms()
            ));
            let shared_cache = logging::tmp_dir().join(format!("captcha-http-cache-{}", slot));
            let _ = std::fs::create_dir_all(&shared_cache);
            let (wx, wy) = match slot {
                0 => (15, 30),
                1 => (340, 30),
                2 => (665, 30),
                3 => (175, 175),
                _ => (500, 175),
            };
            browser::write_profile_prefs(&profile);
            let mut child: Option<std::process::Child> = None;
            if let Some(exe) = browser::find_browser_exe() {
                let mut cmd = std::process::Command::new(exe);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000);
                }
                #[cfg(unix)]
                if unsafe { libc::geteuid() == 0 } {
                    cmd.arg("--no-sandbox");
                }
                let effective_proxy = if proxy_url.is_empty() {
                    String::new()
                } else {
                    net::proxy_for_use(proxy_url)
                };
                let mut has_proxy = false;
                if !effective_proxy.is_empty() {
                    if let Ok(u) = url::Url::parse(&net::normalize_proxy(&effective_proxy)) {
                        if let Some(h) = u.host_str().filter(|s| !s.is_empty()) {
                            cmd.arg(format!("--proxy-server={}:{}", h, u.port_or_known_default().unwrap_or(80)));
                            has_proxy = true;
                        }
                    }
                }
                if !has_proxy {
                    cmd.arg("--no-proxy-server");
                }
                child = cmd
                    .arg(format!("--user-data-dir={}", profile.display()))
                    .arg(format!("--disk-cache-dir={}", shared_cache.display()))
                    .arg("--disk-cache-size=104857600")
                    .arg(format!("--app={}", url))
                    .arg("--window-size=316,400")
                    .arg(format!("--window-position={},{}", wx, wy))
                    .arg("--no-first-run")
                    .arg("--no-default-browser-check")
                    .arg("--no-experiments")
                    .arg("--disable-sync")
                    .arg("--disable-extensions")
                    .arg("--disable-default-apps")
                    .arg("--disable-background-networking")
                    .arg("--disable-component-update")
                    .arg("--disable-client-side-phishing-detection")
                    .arg("--disable-domain-reliability")
                    .arg("--disable-session-crashed-bubble")
                    .arg("--hide-crash-restore-bubble")
                    .arg("--password-store=basic")
                    .arg("--disable-features=Translate,TranslateUI,MediaRouter,PreloadMedia,LiveCaption,AutofillServerCommunication,msSmartScreenProtection,msWebOOUI,msPdfOOUI")
                    .arg("--force-dark-mode")
                    .arg("--enable-features=WebContentsForceDark")
                    .arg("--webrtc-ip-handling-policy=disable_non_proxied_udp")
                    .arg("--test-type")
                    .arg("--mute-audio")
                    .arg("--log-level=3")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok();
            }
            let child_pid = child.as_ref().map(|c| c.id());
            if child.is_some() {
                browser::register_live_browser(&child, &profile.to_string_lossy());
                *child_slot.lock().unwrap() = child;
            } else {
                outln(&format!("  [!] Browser tidak ditemukan — buka manual di browser Anda: {}", url));
            }
            Some(Self {
                rx,
                notify,
                page_loaded,
                last_ping_ms,
                closed_by_user,
                param_received,
                page_html,
                base_title: title.to_string(),
                desc_html: desc_html.to_string(),
                cap_scene: cap_scene.to_string(),
                cap_prefix: cap_prefix.to_string(),
                cap_region: cap_region.to_string(),
                cap_mode: cap_mode.to_string(),
                use_success_cb,
                child: child_slot,
                child_pid,
                profile,
                stop_server,
                port,
            })
        }

        pub(crate) fn set_label(&self, acc_label: &str) {
            let updated = build_page(
                acc_label,
                &self.base_title,
                &self.desc_html,
                &self.cap_scene,
                &self.cap_prefix,
                &self.cap_region,
                &self.cap_mode,
                self.use_success_cb,
            );
            *self.page_html.lock().unwrap() = updated;
        }

        pub(crate) fn was_closed_by_user(&self) -> bool {
            self.closed_by_user.load(Ordering::Relaxed)
        }

        /// Cek cepat apakah jendela captcha ditutup manual oleh user sebelum
        /// captcha selesai. Bila captcha sudah selesai (`param_received`), browser
        /// memang sengaja menutup seketika — bukan pembatalan user.
        pub(crate) fn is_window_gone(&mut self) -> bool {
            if self.param_received.load(Ordering::Relaxed) {
                return false;
            }
            if self.closed_by_user.load(Ordering::Relaxed) {
                return true;
            }
            if let Ok(mut guard) = self.child.lock() {
                if let Some(c) = guard.as_mut() {
                    if let Ok(Some(_)) = c.try_wait() {
                        let loaded = self.page_loaded.load(Ordering::Relaxed);
                        let idle_ms = logging::now_ms() - self.last_ping_ms.load(Ordering::Relaxed);
                        if (loaded && idle_ms > 2500) || (!loaded && idle_ms > 8000) {
                            self.closed_by_user.store(true, Ordering::Relaxed);
                            return true;
                        }
                    }
                }
            }
            false
        }

        pub(crate) async fn next_param(
            &mut self,
            timeout_ms: u64,
        ) -> Option<(String, mpsc::Sender<bool>)> {
            let started = std::time::Instant::now();
            let cancel_notify = crate::cmds_buat::create_cancel_notify();
            loop {
                if crate::cmds_buat::is_create_cancelled() {
                    return None;
                }
                match self.rx.lock().unwrap().try_recv() {
                    Ok((v, v_tx)) if !v.is_empty() => return Some((v, v_tx)),
                    Ok(_) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return None,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                if !self.param_received.load(Ordering::Relaxed) {
                    if self.closed_by_user.load(Ordering::Relaxed) {
                        LAST_CLOSED_BY_USER.store(true, Ordering::SeqCst);
                        outln("  [i] Jendela captcha ditutup — dibatalkan sebelum captcha selesai.");
                        return None;
                    }
                    if let Ok(mut guard) = self.child.lock() {
                        if let Some(c) = guard.as_mut() {
                            if let Ok(Some(_)) = c.try_wait() {
                                let loaded = self.page_loaded.load(Ordering::Relaxed);
                                let idle_ms = logging::now_ms() - self.last_ping_ms.load(Ordering::Relaxed);
                                if (loaded && idle_ms > 3500) || (!loaded && started.elapsed() > Duration::from_secs(8)) {
                                    self.closed_by_user.store(true, Ordering::Relaxed);
                                    LAST_CLOSED_BY_USER.store(true, Ordering::SeqCst);
                                    outln("  [i] Jendela captcha ditutup — dibatalkan sebelum captcha selesai.");
                                    return None;
                                }
                            }
                        }
                    }
                }
                if started.elapsed() >= Duration::from_millis(timeout_ms) {
                    return None;
                }
                tokio::select! {
                    _ = self.notify.notified() => {}
                    _ = cancel_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(45)) => {}
                }
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.stop_server.store(true, Ordering::SeqCst);
            let child_opt = {
                let mut g = self.child.lock().unwrap();
                browser::unregister_live_browser(&g);
                g.take()
            };
            let pid_opt = child_opt.as_ref().map(|c| c.id()).or(self.child_pid);
            // Bunuh proses utama browser SEGERA secara sinkron (0ms, persis referensi v4.0.0)
            // agar jendela langsung menghilang tanpa menunggu taskkill/TcpStream.
            let child_to_reap = child_opt.map(|mut c| {
                if c.try_wait().ok().flatten().is_none() {
                    let _ = c.kill();
                }
                c
            });
            let prof = self.profile.to_string_lossy().to_string();
            let port = self.port;
            std::thread::spawn(move || {
                let _ = std::net::TcpStream::connect_timeout(
                    &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                    Duration::from_millis(50),
                );
                if let Some(mut c) = child_to_reap {
                    let _ = c.wait();
                }
                if let Some(pid) = pid_opt {
                    kill_child_tree(pid);
                }
                std::thread::sleep(Duration::from_millis(300));
                for _ in 0..4 {
                    if std::fs::remove_dir_all(&prof).is_ok() {
                        break;
                    }
                    browser::kill_browser_by_profile(&prof);
                    std::thread::sleep(Duration::from_millis(300));
                }
            });
        }
    }

    /// `cap_mode` "popup" (captcha muncul setelah klik tombol) atau "embed"
    /// (captcha langsung tampil — seperti halaman /auth chat.z.ai).
    /// `use_success_cb` = pakai callback `success` SDK (param bertanda tangan
    /// isSign, persis integrasi web asli); false = captchaVerifyCallback.
    pub(crate) async fn open_ex(
        acc_label: &str,
        title: &str,
        desc_html: &str,
        cap_scene: &str,
        cap_prefix: &str,
        cap_region: &str,
        timeout_ms: u64,
        proxy_url: &str,
        cap_mode: &str,
        use_success_cb: bool,
    ) -> Option<String> {
        let mut sess = Session::open_ex(
            acc_label,
            title,
            desc_html,
            cap_scene,
            cap_prefix,
            cap_region,
            proxy_url,
            cap_mode,
            use_success_cb,
        )?;
        let (param, v_tx) = sess.next_param(timeout_ms).await?;
        let _ = v_tx.send(true);
        Some(param)
    }

    #[cfg(test)]
    pub(super) fn handle_conn_for_test(
        s: std::net::TcpStream,
        page: Arc<Mutex<String>>,
        tx: mpsc::Sender<(String, mpsc::Sender<bool>)>,
        notify: Arc<tokio::sync::Notify>,
        page_loaded: Arc<AtomicBool>,
        last_ping_ms: Arc<AtomicI64>,
        closed_by_user: Arc<AtomicBool>,
        param_received: Arc<AtomicBool>,
        child: Arc<Mutex<Option<std::process::Child>>>,
    ) {
        handle_conn(s, page, tx, notify, page_loaded, last_ping_ms, closed_by_user, param_received, child);
    }

    fn handle_conn(
        mut s: std::net::TcpStream,
        page: Arc<Mutex<String>>,
        tx: mpsc::Sender<(String, mpsc::Sender<bool>)>,
        notify: Arc<tokio::sync::Notify>,
        page_loaded: Arc<AtomicBool>,
        last_ping_ms: Arc<AtomicI64>,
        closed_by_user: Arc<AtomicBool>,
        param_received: Arc<AtomicBool>,
        child: Arc<Mutex<Option<std::process::Child>>>,
    ) {
        let _ = s.set_read_timeout(Some(Duration::from_millis(4000)));
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = 0usize;
        loop {
            match s.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = find_header_end(&buf) {
                        header_end = pos;
                        break;
                    }
                    if buf.len() > 1024 * 1024 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if header_end == 0 {
            return;
        }
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let req_line = head.lines().next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path_q = parts.next().unwrap_or("");
        let path = path_q.split('?').next().unwrap_or("");
        let content_length = head
            .to_lowercase()
            .lines()
            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().to_string()))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < header_end + 4 + content_length {
            match s.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
        if method == "GET" && (path == "/" || path_q.starts_with("/?")) {
            page_loaded.store(true, Ordering::Relaxed);
            last_ping_ms.store(logging::now_ms(), Ordering::Relaxed);
            let html = page.lock().unwrap().clone();
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                html.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.write_all(html.as_bytes());
            let _ = s.flush();
        } else if method == "GET" && path == "/aliyun.js" {
            last_ping_ms.store(logging::now_ms(), Ordering::Relaxed);
            if let Some(bytes) = aliyun_sdk_bytes() {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/javascript; charset=utf-8\r\ncache-control: public, max-age=86400\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.write_all(&bytes);
                let _ = s.flush();
            } else {
                let _ = s.write_all(
                    b"HTTP/1.1 302 Found\r\nlocation: https://o.alicdn.com/captcha-frontend/aliyunCaptcha/AliyunCaptcha.js\r\nconnection: close\r\n\r\n",
                );
                let _ = s.flush();
            }
        } else if method == "GET" && path == "/ping" {
            last_ping_ms.store(logging::now_ms(), Ordering::Relaxed);
            let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n");
            let _ = s.flush();
        } else if method == "POST" && path == "/closed" {
            if !param_received.load(Ordering::Relaxed) {
                closed_by_user.store(true, Ordering::Relaxed);
                notify.notify_one();
            }
            let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n");
            let _ = s.flush();
        } else if method == "POST" && path == "/param" {
            let body = buf[header_end + 4..].to_vec();
            let param = String::from_utf8_lossy(&body).trim().to_string();
            if param.is_empty() {
                last_ping_ms.store(logging::now_ms(), Ordering::Relaxed);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\nconnection: close\r\n\r\nRETRY",
                );
                let _ = s.flush();
                return;
            }
            param_received.store(true, Ordering::SeqCst);
            let (v_tx, _v_rx) = mpsc::channel::<bool>();
            let _ = tx.send((param, v_tx));
            notify.notify_one();
            // Langsung balas OK (0ms) agar window.close() di browser langsung menutup
            // jendela captcha seketika tanpa menunggu mailbox/signup di latar.
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\nconnection: close\r\n\r\nOK",
            );
            let _ = s.flush();
            // Pengaman 80ms: bila Chrome/Edge belum sempat keluar dari window.close(),
            // tutup proses browser langsung supaya jendela hitam tidak pernah menggantung.
            let child_bg = child.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                let killed = {
                    let mut g = child_bg.lock().unwrap();
                    if let Some(c) = g.as_mut() {
                        if c.try_wait().ok().flatten().is_none() {
                            browser::unregister_live_browser(&g);
                            let mut c = g.take().unwrap();
                            let pid = c.id();
                            let _ = c.kill();
                            Some((c, pid))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((mut c, pid)) = killed {
                    let _ = c.wait();
                    kill_child_tree(pid);
                }
            });
        } else {
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nconnection: close\r\n\r\n");
        }
    }

    fn find_header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|w| w == b"\r\n\r\n")
    }

    fn build_page(
        acc_label: &str,
        title: &str,
        _desc_html: &str,
        scene: &str,
        prefix: &str,
        region: &str,
        mode: &str,
        use_success_cb: bool,
    ) -> String {
        let win_title = if acc_label.is_empty() {
            title.to_string()
        } else {
            format!("{} — {}", title, acc_label)
        };
        let (widget, init) = if use_success_cb {
            (
                r#"<div id="captcha-wrap"><div id="captcha-element"></div></div>"#,
                format!(
                    r#"initAliyunCaptcha({{
  SceneId: '{scene}', prefix: '{prefix}', mode: '{mode}',
  element: '#captcha-element',
  region: '{region}', language: 'en', timeout: 10000,
  slideStyle: {{ width: 300, height: 36 }},
  upLang: {{
    en: {{
      START_VERIFY: 'Click to start verification',
      POPUP_TITLE: 'Please complete security verification',
      SLIDE_TIP: 'Please drag slider right',
      CHECK_BOX_TIP: 'Confirm you are not a robot',
      PUZZLE_TIP: 'Please drag the slider to complete the puzzle',
      INPAINTING_TIP: 'Please drag the slider to restore the complete image',
      VERIFYING: 'Verifying...',
      SUCCESS: 'Slide successful!',
      SLIDE_FAIL: 'Verification failed, please refresh and try again',
      CAPTCHA_FAIL: 'Verification failed, please try again!',
      CONGESTION: 'Network congestion, please refresh and try again',
      CAPTCHA_COMPLETED: 'Slide completed',
      FINISH_CAPTCHA: 'Please complete verification first!'
    }}
  }},
  success: async (p) => {{
    try {{
      const dec = atob(String(p || '').trim());
      if (dec.indexOf('securityToken') === -1 || dec.indexOf('"failover":true') !== -1) {{
        setTimeout(() => location.reload(), 120);
        return;
      }}
    }} catch (e) {{}}
    window.__sentParam = true;
    try {{
      const r = await fetch('/param', {{ method: 'POST', headers: {{ 'content-type': 'text/plain' }}, body: String(p) }});
      const txt = (await r.text()).trim();
      if (txt === 'RETRY') {{
        window.__sentParam = false;
        location.reload();
        return;
      }}
    }} catch (e) {{}}
    try {{ window.close(); }} catch (e) {{}}
  }},
  fail: () => {{}},
  getInstance: (i) => {{ window.captchaInstance = i; }}
}});"#
                ),
            )
        } else {
            (
                r#"<div id="captcha-wrap">
  <div id="captcha-element"></div>
  <button id="captcha-button" style="padding:8px 18px;border:0;border-radius:6px;background:#2563eb;color:#fff;font-size:13px;cursor:pointer">Verify</button>
</div>"#,
                format!(
                    r#"initAliyunCaptcha({{
  SceneId: '{scene}', prefix: '{prefix}', mode: '{mode}',
  element: '#captcha-element', button: '#captcha-button',
  region: '{region}', language: 'en',
  captchaVerifyCallback: async (captchaVerifyParam) => {{
    try {{
      const dec = atob(String(captchaVerifyParam || '').trim());
      if (dec.indexOf('"failover":true') !== -1) {{
        setTimeout(() => location.reload(), 150);
        return {{ captchaResult: false }};
      }}
    }} catch (e) {{}}
    window.__sentParam = true;
    try {{ await fetch('/param', {{ method: 'POST', headers: {{ 'content-type': 'text/plain' }}, body: String(captchaVerifyParam) }}); }} catch (e) {{}}
    setTimeout(() => {{ try {{ window.close(); }} catch (e) {{}} }}, 10);
    return {{ captchaResult: true }};
  }},
  onBizResultCallback: () => {{}},
  getInstance: (i) => {{ window.captchaInstance = i; }}
}});"#
                ),
            )
        };
        format!(
            r#"<!doctype html><html><head><meta charset="utf-8"><title>{win_title}</title>
<link rel="preconnect" href="https://g.alicdn.com" crossorigin>
<link rel="preconnect" href="https://{prefix}.captcha-open-southeast.aliyuncs.com" crossorigin>
<link rel="preconnect" href="https://{prefix}-verify.captcha-open-southeast.aliyuncs.com" crossorigin>
<link rel="preconnect" href="https://cloudauth-device-dualstack.ap-southeast-1.aliyuncs.com" crossorigin>
<link rel="preconnect" href="https://static-captcha-sgp.aliyuncs.com" crossorigin>
<style>
  html, body {{
    margin: 0; padding: 0; width: 100%; height: 100%;
    overflow: hidden; background: #141414; color: #bbb;
    font-family: 'Segoe UI', system-ui, sans-serif;
    display: flex; flex-direction: column;
    align-items: center; justify-content: center;
    user-select: none;
  }}
  #zr-loader {{
    position: fixed; inset: 0;
    display: flex; flex-direction: column;
    align-items: center; justify-content: center;
    gap: 10px; color: #9ca3af; font-size: 13px;
    z-index: 10; pointer-events: none;
  }}
  .zr-spin {{
    width: 26px; height: 26px;
    border: 2.5px solid #2e2e2e;
    border-top-color: #3b82f6;
    border-radius: 50%;
    animation: zrspin 0.65s linear infinite;
  }}
  @keyframes zrspin {{ to {{ transform: rotate(360deg); }} }}
  #captcha-wrap {{
    display: flex; flex-direction: column;
    align-items: center; justify-content: center;
  }}
  body.zr-puzzle-open #zr-loader,
  body.zr-puzzle-open #aliyunCaptcha-captcha-wrapper,
  body.zr-puzzle-open #captcha-button {{
    opacity: 0 !important;
    pointer-events: none !important;
    visibility: hidden !important;
  }}
  #aliyunCaptcha-captcha-wrapper, #captcha-button {{
    position: fixed !important;
    bottom: 8px !important;
    left: 50% !important;
    transform: translateX(-50%) !important;
    z-index: 1 !important;
    opacity: 0.01 !important;
  }}
  #aliyunCaptcha-window-float, #aliyunCaptcha-window-popup {{
    position: fixed !important;
    top: 50% !important;
    left: 50% !important;
    right: auto !important;
    bottom: auto !important;
    margin: 0 !important;
    padding: 0 !important;
    border: none !important;
    box-shadow: none !important;
    background: transparent !important;
    transform: translate(-50%, -50%) !important;
    z-index: 2147483647 !important;
  }}
  .aliyunCaptcha-top,
  #aliyunCaptcha-title,
  #aliyunCaptcha-certifyId,
  #aliyunCaptcha-btn-close {{
    display: none !important;
    height: 0 !important;
    margin: 0 !important;
    padding: 0 !important;
  }}
  #aliyunCaptcha-img-box {{
    margin: 0 0 4px 0 !important;
  }}
  #aliyunCaptcha-sliding-body {{
    margin: 0 !important;
  }}
</style>
</head>
<body>
<div id="zr-loader"><div class="zr-spin"></div><div>Memuat captcha...</div></div>
{widget}
<script>window.AliyunCaptchaConfig={{region:'{region}',prefix:'{prefix}'}};</script>
<script src="/aliyun.js"></script>
<script>
try {{
  const dw0 = 300 - window.innerWidth;
  const dh0 = 360 - window.innerHeight;
  if (dw0 !== 0 || dh0 !== 0) window.resizeBy(dw0, dh0);
}} catch (e) {{}}
{init}
setInterval(() => {{
  if (!window.__sentParam) fetch('/ping').catch(() => {{}});
}}, 1200);
window.addEventListener('beforeunload', () => {{
  if (!window.__sentParam) {{
    try {{ navigator.sendBeacon('/closed', '1'); }} catch (e) {{}}
  }}
}});
const __zrAutoOpen = setInterval(() => {{
  if (window.__sentParam) {{ clearInterval(__zrAutoOpen); return; }}
  const floatWin = document.getElementById('aliyunCaptcha-window-float');
  const popWin = document.getElementById('aliyunCaptcha-window-popup');
  const floatOpen = floatWin && !floatWin.classList.contains('aliyunCaptcha-hidden') && floatWin.offsetParent !== null;
  const popOpen = popWin && !popWin.classList.contains('aliyunCaptcha-hidden') && popWin.offsetParent !== null;
  if (floatOpen || popOpen) {{
    document.body.classList.add('zr-puzzle-open');
    if (!window.__zrSized) {{
      window.__zrSized = true;
      try {{
        const dw = 300 - window.innerWidth;
        const dh = 360 - window.innerHeight;
        if (dw !== 0 || dh !== 0) window.resizeBy(dw, dh);
      }} catch (e) {{}}
    }}
    return;
  }}
  const capBody = document.getElementById('aliyunCaptcha-captcha-body');
  if (capBody) {{
    try {{ capBody.click(); }} catch (e) {{}}
  }}
  const btn = document.getElementById('captcha-button');
  if (btn && (popWin || window.captchaInstance)) {{
    try {{ btn.click(); }} catch (e) {{}}
  }}
}}, 45);
</script></body></html>"#,
        )
    }
}

// ---------------------------------------------------------------------------
// WATCHER KLAIM — memantau tawaran plan di latar; captcha terbuka otomatis
// begitu server menyediakannya. Tidak ada lagi blok "menunggu tawaran".
// ---------------------------------------------------------------------------

/// `with_referral`: true hanya untuk watcher yang diluncurkan alur undangan
/// (zr referral --daftar) — onboarding referral (bind + pesan chat) dijalankan
/// setelah plan terklaim. Watcher dari zr buat/menu [4] TIDAK menyentuh
/// referral sama sekali: pembuatan akun murni, referral manual via menu [5].
pub fn spawn_claim_watcher(names: Vec<String>, with_referral: bool) {
    if names.is_empty() {
        return;
    }
    tokio::spawn(async move {
        // senyap: perintah WATCHER tidak perlu pengantar — progres klaim saja
        // yang tampil (mis. "[WATCHER] <akun> sudah punya plan — lewati.")

        // config captcha (sama seperti klaim manual)
        let mut scene = String::from("11xygtvd");
        let mut prefix = String::from("no8xfe");
        let mut region = String::from("sgp");
        let cfgs = fetch_zcode_client_configs().await;
        if let Some(cap) = cfgs.get("captcha") {
            if let Some(sid) = cap.get("sceneId").and_then(|v| v.as_str()) {
                scene = sid.to_string();
                prefix = cap.get("prefix").and_then(|v| v.as_str()).unwrap_or("no8xfe").to_string();
                region = cap.get("region").and_then(|v| v.as_str()).unwrap_or("sgp").to_string();
            }
        }

        // (nama, jwt, device, percobaan-captcha)
        type Pending = (String, String, crate::device::DeviceProfile, u32);
        let mut pending: Vec<Pending> = Vec::new();
        for n in &names {
            let Ok(acc) = store::load_account(n) else { continue };
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            if jwt.is_empty() {
                continue;
            }
            let dev = crate::device::ensure_for_account(n, &acc.meta);
            // pemicu provision: panggilan billing/balance pertama dengan mid akun
            let bal_url = net::zcode_balance_url();
            let spec = net::balance_headers_spec_with_mid(
                net::Method::GET,
                &bal_url,
                &jwt,
                &dev.device_mid,
            );
            let _ = net::smart_fetch(spec).await;
            // sudah punya plan? (mis. diklaim sebelumnya) -> lewati
            if let Some(b) = net::fetch_account_balance_with_mid(&jwt, &dev.device_mid).await.1 {
                if !b.buckets.is_empty() {
                    // Jalur zr buat: status plan sudah dicetak inline di bawah
                    // akun yang baru jadi (tampilkan_status_plan) — di sini diam
                    // saja supaya menu utama tidak menerima barisan
                    // "[WATCHER] ... sudah punya plan — lewati." di prompt.
                    // Jalur referral tetap diberi tahu akunnya dilewati.
                    if with_referral {
                        outln(&format!("\n  [WATCHER] {} sudah punya plan — lewati.", n));
                    }
                    continue;
                }
            }
            outln(&format!("\n  [WATCHER] memantau {} (deviceMid {})", n, dev.device_mid));
            pending.push((n.clone(), jwt, dev, 0));
        }

        let t0 = logging::now_ms();
        while !pending.is_empty() && logging::now_ms() - t0 < 45 * 60_000 {
            let mut outcomes: HashMap<usize, bool> = HashMap::new(); // true = selesai
            for i in 0..pending.len() {
                let (name, jwt, dev, attempts) = &pending[i];
                if *attempts >= 3 {
                    continue;
                }
                let (_, plans) = fetch_claim_preview_with_mid(jwt, &dev.device_mid).await;
                if plans.is_empty() {
                    continue;
                }
                let Some((pid, _pname, _grants)) = pick_claim_plan(&plans) else { continue };
                outln(&format!(
                    "\n  [WATCHER] TAWARAN SIAP untuk {} -> {} — jendela captcha terbuka, SILAKAN GESER ...",
                    name, pid
                ));
                crate::device::set_active(Some(dev.clone()));
                let param = captcha_window::open(
                    name,
                    "Klaim Plan ZCode (otomatis)",
                    &format!("Geser captcha untuk mengklaim plan <b>{}</b>.", pid),
                    &scene,
                    &prefix,
                    &region,
                    180_000,
                    "",
                )
                .await;
                match param {
                    Some(p) => {
                        let (status, j, _text) =
                            claim_plan_via_api_with_mid(jwt, &pid, &p, &region, &dev.device_mid).await;
                        let j = j.unwrap_or_else(|| json!({}));
                        let ok = status == 200
                            && j.get("code").and_then(|v| v.as_i64()) == Some(0)
                            && j.get("data").and_then(|d| d.get("plan")).map(|x| !x.is_null()).unwrap_or(false);
                        if ok {
                            outln(&format!("\n  [WATCHER] [OK] {} BERHASIL diklaim: {}", name, pid));
                            if with_referral {
                                // alur undangan -> sisa onboarding referral (bind +
                                // kirim pesan chat) diselesaikan otomatis
                                crate::cmds_referral::post_claim_onboarding(name).await;
                            }
                            outcomes.insert(i, true);
                        } else {
                            let msg = j
                                .get("message")
                                .or_else(|| j.get("msg"))
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| format!("HTTP {}", status));
                            outln(&format!("\n  [WATCHER] [x] {} ditolak: {}", name, msg));
                            let re_captcha = regex::Regex::new(r"(?i)captcha").unwrap();
                            if re_captcha.is_match(&msg) {
                                outcomes.insert(i, false); // captcha bermasalah — coba lagi nanti
                            } else {
                                outcomes.insert(i, true); // penolakan lain — jangan diulang
                            }
                        }
                    }
                    None => {
                        outln("\n  [WATCHER] captcha tidak diselesaikan — akan dicoba lagi nanti.");
                        outcomes.insert(i, false);
                    }
                }
                crate::device::set_active(None);
            }
            if !outcomes.is_empty() {
                let mut next: Vec<Pending> = Vec::new();
                for (i, p) in pending.into_iter().enumerate() {
                    match outcomes.get(&i) {
                        Some(true) => {} // selesai / tidak diulang
                        _ => {
                            let mut p = p;
                            p.3 += 1;
                            if p.3 < 3 {
                                next.push(p);
                            } else {
                                outln(&format!(
                                    "\n  [WATCHER] {} dilewati setelah 3x captcha — klaim manual: zr klaim {}",
                                    p.0, p.0
                                ));
                            }
                        }
                    }
                }
                pending = next;
                if pending.is_empty() {
                    outln("\n  [WATCHER] Semua akun terklaim ✓");
                    break;
                }
            }
            crate::zproc::sleep_ms(5000).await;
        }
        if !pending.is_empty() {
            outln("\n  [WATCHER] Waktu pantau habis — beberapa akun belum dapat tawaran.");
            outln("  [WATCHER] POLA TERBUKTI: akun yang diaktivasi lewat IP proxy datacenter");
            outln("  [WATCHER] tidak mendapat grant plan. Resep yang SELALU berhasil:");
            outln("  [WATCHER]   1. hotspot seluler + mode pesawat on/off (IP bersih baru)");
            outln("  [WATCHER]   2. zr buat (mode Manual)  →  watcher mengurus klaim otomatis");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::captcha_window;
    use std::io::{Read, Write};
    use std::sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc, Arc, Mutex,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn post_param_replies_ok_immediately_and_ignores_subsequent_closed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let notify = Arc::new(tokio::sync::Notify::new());
        let page_loaded = Arc::new(AtomicBool::new(true));
        let last_ping_ms = Arc::new(AtomicI64::new(0));
        let closed_by_user = Arc::new(AtomicBool::new(false));
        let param_received = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let page = Arc::new(Mutex::new(String::from("<html></html>")));

        let closed_srv = closed_by_user.clone();
        let param_srv = param_received.clone();
        let srv_handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                captcha_window::handle_conn_for_test(
                    stream,
                    page.clone(),
                    tx.clone(),
                    notify.clone(),
                    page_loaded.clone(),
                    last_ping_ms.clone(),
                    closed_srv.clone(),
                    param_srv.clone(),
                    child.clone(),
                );
            }
        });

        let t0 = Instant::now();
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = "test-captcha-token";
        let req = format!(
            "POST /param HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let elapsed = t0.elapsed();

        assert!(resp.ends_with("\r\n\r\nOK"), "expected instant OK, got: {resp}");
        assert!(elapsed < Duration::from_millis(500), "POST /param took too long: {elapsed:?}");
        assert!(param_received.load(Ordering::SeqCst));
        let (got_param, _v_tx) = rx.try_recv().expect("param must be buffered");
        assert_eq!(got_param, body);

        // Simulasi beforeunload /closed setelah window.close() — tidak boleh membatalkan slot
        let mut s2 = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s2.write_all(b"POST /closed HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 1\r\n\r\n1")
            .unwrap();
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).unwrap();
        assert!(!closed_by_user.load(Ordering::SeqCst));

        srv_handle.join().unwrap();
    }
}
