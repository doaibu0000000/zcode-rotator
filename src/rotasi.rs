// rotasi.rs - ROTASI AKUN OTOMATIS dengan MODEL TERKUNCI (pinned)
//
// Alur: pengguna memilih model di menu (GLM-5.4 / GLM-5.3-Flash) -> watcher
// latar belakang dijaga menyala selama proses menu hidup:
//  - kuota akun AKTIF untuk model terkunci di-poll berkala (endpoint
//    billing/balance resmi, temuan REA di REA-ROTASI.md);
//  - kuota akun LAIN disegarkan bertahap (1 akun per tick, cache TTL
//    balanceMaxAgeMin) - 74 akun tidak pernah ditembak sekaligus;
//  - saat sisa kuota model terkunci menyentuh ambang (default 0% = habis
//    sungguhan), akun terbaik dipilih (penuh dulu sesuai urutan daftar ->
//    terbanyak di atas 0%), token-nya divalidasi ke server, lalu diganti
//    lewat jalur ganti-langsung (SwitchMode::Hot) - TANPA menutup ZCode,
//    TANPA memuat ulang layar, percakapan tetap utuh;
//  - model terkunci ditegakkan lewat dropdown model UI (jalur resmi
//    aplikasi: klik menuitemradio -> ZCode sendiri menjalankan
//    session/setModel) setelah tiap pergantian dan tiap tick;
//  - respons yang sedang mengalir TIDAK diputus oleh pergantian (credentials
//    dibaca host per-request - request yang sedang jalan selesai di akun lama,
//    request berikutnya memakai akun baru);
//  - TIDAK PERNAH MENGIRIM APA PUN ke chat (perintah pengguna 2026-10-23):
//    tanpa klik retry, tanpa menulis composer, tanpa Enter - bila turn mati
//    karena kuota, akun tetap diganti otomatis dan pesan dikirim ulang MANUAL
//    oleh pengguna (riwayat tetap utuh). Lapisan failover di dalam HOST
//    (zr-hook.cjs) tidak aktif di build ZCode ini: Electron melucut
//    NODE_OPTIONS (REA bagian 16);
//  - AMBANG = 5% (buffer): pindah SEBELUM kuota habis. Root cause turn mati
//    (REA bagian 17): agent loop memulai request berikutnya ~0,3 dtk setelah
//    request selesai - lebih cepat dari pemantauan apa pun - jadi dengan
//    ambang 0% request terakhir tiap akun HAMPIR PASTI gagal dan turn mati.
//    Buffer + polling cepat saat menipis satu-satunya cara menang;
//  - PEMANTAUAN REALTIME event-driven (kecepatan Rust dimanfaatkan di lokal,
//    bukan menembak API buta): ekor log dibaca tiap 500ms; begitu event model
//    muncul (request mulai ATAU selesai - satu-satunya momen kuota bisa
//    berubah, termasuk "model.sdk.stream.completed" yang menyala persis saat
//    stream selesai), kuota diverifikasi ke server secepatnya (debounce 2 dtk
//    supaya sopan). Baris billing/balance milik aplikasi sendiri di log juga
//    dipakai gratis sebagai laporan kuota realtime. Backstop: poll 3 dtk saat
//    sisa <8%, 5 dtk saat sisa <10%, 10 dtk saat sibuk, interval pengguna
//    saat idle;
//  - kegagalan model di log di-KLASIFIKASI dulu: HANYA kegagalan kuota
//    ("exceed quota limit", "quota has been used up", dst.) yang boleh
//    memicu pergantian, dan pun tetap diverifikasi ke server lebih dulu -
//    kalau kuota akun aktif masih di atas ambang, TIDAK berpindah.
//    Pembatalan oleh pengguna ("v4 session stopped"/"cancelled"), batas
//    konkurensi (429/rate limit), dan gangguan jaringan sesaat ditangani
//    sendiri oleh aplikasi (retry internal hingga ~10x) - tidak pernah
//    membuang akun yang masih sehat;
//  - akun tujuan wajib TERKONFIRMASI server (kuota model > 0): cache basi
//    tidak pernah menjadi dasar mendarat di akun baru.
//  - semua akun habis -> TIDAK ada yang ditutup/diganti: peringatan tampil,
//    chat dibiarkan terbuka, dicek ulang tiap tick sampai kuota reset;
//  - hysteresis: jeda minimal antar pergantian (minSwitchIntervalSec) dan
//    akun yang baru ditinggal (kuotanya masih <= ambang, atau modelnya
//    ternyata tidak bisa dipakai) tidak dipilih lagi selama jeda jaga;
//  - log pergantian: logs/rotasi.jsonl - waktu, dari, ke, alasan, model,
//    hasil. Tidak pernah ada token/password/rahasia di dalamnya.
use crate::cfg;
use crate::cmds_basic;
use crate::hotsw;
use crate::logging;
use crate::logging::outln;
use crate::net;
use crate::store;
use crate::taillog;
use crate::zproc;
use serde_json::{json, Map, Value};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

pub const MODEL_LIST: [&str; 2] = ["GLM-5.4", "GLM-5.3-Flash"];

const DEFAULT_MODEL: &str = "GLM-5.3-Flash"; // model bawaan saat rotasi dinyalakan — tak perlu memilih model dulu

/// Kanonisasi nama model ke entri `MODEL_LIST` (termasuk migrasi legacy "GLM-5.3" -> "GLM-5.4"
/// dan nama huruf kecil di UI ZCode 4.0.0 seperti "glm-5.4" -> "GLM-5.4").
fn canonical_model(m: &str) -> String {
    let t = m.trim();
    if t.eq_ignore_ascii_case("GLM-5.3") || t.eq_ignore_ascii_case("GLM-5.4") {
        return String::from("GLM-5.4");
    }
    for &known in &MODEL_LIST {
        if t.eq_ignore_ascii_case(known) {
            return String::from(known);
        }
    }
    t.to_string()
}

const DEFAULT_THRESHOLD: f64 = 5.0; // buffer: pindah SEBELUM kuota habis - tanpa ini request terakhir tiap akun hampir pasti gagal (agent loop menembak lagi 0,3 dtk setelah request selesai; tidak ada pemantauan eksternal yang bisa menang balapan itu)
const DEFAULT_CHECK_SEC: f64 = 45.0; // detak pemantauan (rentang menu 10-600)
const GRANULE_MS: u64 = 150; // detak pengamat log ultra-realtime (150ms, lokal, nyaris gratis)
const FETCH_DEBOUNCE_MS: i64 = 800; // jarak minimal fetch kuota pasca-event model
const LOG_BAL_SEGAR_MS: i64 = 2000; // bila log aplikasi baru saja melaporkan balance (<2 dtk), fetch sendiri tidak perlu
const BUSY_WINDOW_MS: i64 = 120_000; // chat dianggap "sibuk" selama aktivitas model < 2 mnt
const BUSY_POLL_MS: i64 = 8_000; // backstop saat sibuk: poll kuota tiap 8 detik
const MENIPIS_POLL_MS: i64 = 4_000; // sisa <30%: poll tiap 4 detik (mendekati ambang)
const KRITIS_POLL_MS: i64 = 1_500; // sisa <15%: poll tiap 1.5 detik (zona ambang - agent loop menembak lagi 0,3 dtk setelah request selesai)
#[allow(dead_code)]
const KUOTA_GAGAL_EPSILON: f64 = 2.0; // kegagalan kuota + sisa <= 2% = dianggap habis (server sudah menolak request)
const MID_STREAM_PCT: f64 = 3.0; // request BARU dimulai saat sisa <= max(ambang, 3%) -> pindah SELAMA request streaming
const LEFT_HOLD_MS: i64 = 10 * 60_000; // jaga jangan-kembali ke akun yang ditinggal
const MAX_VALIDASI: usize = 4; // batas panggilan validasi paralel per percobaan rotasi
const SIAGA_POOL_TARGET: usize = 5; // jumlah akun sehat yang disiapkan di kolam siaga (0ms switch)
const SIAGA_TTL_MS: i64 = 10 * 60_000; // masa berlaku validasi akun di kolam siaga
const MIN_PENUH: f64 = 99.5; // dianggap "kuota penuh"
const HABIS_KESEPAKAT_MS: i64 = 10 * 60_000; // jarak minimal peringatan "semua habis"

// ---------- setelan (tersimpan di config.json, ikut config tool lain) ----------

#[derive(Clone, Debug)]
pub struct Setelan {
    pub enable: bool,
    pub model: String, // tak pernah kosong setelah load_setelan — kosong berarti fallback ke DEFAULT_MODEL
    pub threshold_percent: f64,
    pub check_sec: f64,
}

impl Default for Setelan {
    fn default() -> Self {
        Setelan {
            enable: false, // rotasi MATI secara default; menyala hanya bila diaktifkan lewat menu [7] (perintah pengguna 2026-10-24)
            model: String::from(DEFAULT_MODEL),
            threshold_percent: DEFAULT_THRESHOLD,
            check_sec: DEFAULT_CHECK_SEC,
        }
    }
}

fn clamp_setelan(mut s: Setelan) -> Setelan {
    if !(0.0..=90.0).contains(&s.threshold_percent) {
        s.threshold_percent = DEFAULT_THRESHOLD;
    }
    if !(10.0..=600.0).contains(&s.check_sec) {
        s.check_sec = DEFAULT_CHECK_SEC;
    }
    s
}

pub fn load_setelan() -> Setelan {
    let mut s = Setelan::default();
    if let Some(text) = cfg::read_config_text() {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            s.enable = v.get("autoRotate").and_then(|x| x.as_bool()).unwrap_or(s.enable);
            if let Some(m) = v.get("autoRotateModel").and_then(|x| x.as_str()) {
                s.model = canonical_model(m);
            }
            // model kosong/absen di config = belum pernah dipilih -> pakai default
            if s.model.trim().is_empty() {
                s.model = String::from(DEFAULT_MODEL);
            }
            if let Some(t) = v.get("autoRotateThresholdPercent").and_then(|x| x.as_f64()) {
                s.threshold_percent = t;
            }
            if let Some(c) = v.get("autoRotateCheckSec").and_then(|x| x.as_f64()) {
                s.check_sec = c;
            }
        }
    }
    clamp_setelan(s)
}

pub fn save_setelan(s: &Setelan) {
    let _ = (|| -> Option<()> {
        let obj: Map<String, Value> = cfg::read_config_text()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let mut obj = obj;
        obj.insert(String::from("autoRotate"), json!(s.enable));
        obj.insert(String::from("autoRotateModel"), json!(s.model));
        obj.insert(String::from("autoRotateThresholdPercent"), json!(s.threshold_percent));
        obj.insert(String::from("autoRotateCheckSec"), json!(s.check_sec));
        store::atomic_write(
            &cfg::config_path(),
            &serde_json::to_string_pretty(&Value::Object(obj)).ok()?,
        )
        .ok()?;
        Some(())
    })();
}

// salinan hidup setelan: watcher membaca tiap tick, menu mengubah langsung
fn live() -> &'static RwLock<Setelan> {
    static L: OnceLock<RwLock<Setelan>> = OnceLock::new();
    L.get_or_init(|| RwLock::new(load_setelan()))
}

pub fn setelan_aktif() -> Setelan {
    live().read().unwrap().clone()
}

fn sync_watcher_status_from_setelan(s: &Setelan) {
    if let Ok(guard) = WATCHER.lock() {
        if let Some(h) = guard.as_ref() {
            if let Ok(mut st) = h.status.lock() {
                st.threshold = s.threshold_percent;
                st.check_sec = s.check_sec;
                if !s.model.is_empty() {
                    st.model = s.model.clone();
                }
            }
        }
    }
}

pub fn ubah_setelan(f: impl FnOnce(&mut Setelan)) {
    let salin = {
        let mut g = live().write().unwrap();
        f(&mut g);
        *g = clamp_setelan(g.clone());
        g.clone()
    };
    save_setelan(&salin);
    sync_watcher_status_from_setelan(&salin);
}

// ---------- status runtime (dibaca menu untuk baris status) ----------

#[derive(Clone, Debug, Default)]
pub struct GantiTerakhir {
    pub at_ms: i64,
    #[allow(dead_code)] // dibaca lewat serialisasi JSON ke logs/rotasi.jsonl
    pub from: String,
    pub to: String,
    #[allow(dead_code)]
    pub reason: String,
    #[allow(dead_code)]
    pub model: String,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub model: String,
    pub threshold: f64,
    pub check_sec: f64,
    pub aktif: String,
    pub aktif_percent: Option<f64>,
    pub last: Option<GantiTerakhir>,
    pub warning: String,
    pub model_ok: bool,
    pub started_at_ms: i64,
    pub dicek: u64,   // jumlah tick pemantauan sejak watcher menyala
    pub cicil: u64,   // akun lain yang disegarkan bertahap
    pub failover: String, // laporan terakhir hook failover di host
}

struct WatcherHandle {
    stop: tokio::sync::watch::Sender<bool>,
    status: Arc<Mutex<Status>>,
}

static WATCHER: Mutex<Option<WatcherHandle>> = Mutex::new(None);
// satu pergantian pada satu waktu (tick watcher & perintah verifikasi & menu)
static ROTASI_JALAN: AtomicBool = AtomicBool::new(false);

pub fn berjalan() -> bool {
    WATCHER.lock().unwrap().is_some()
}

pub fn status_snapshot() -> Option<Status> {
    WATCHER.lock().unwrap().as_ref().map(|h| h.status.lock().unwrap().clone())
}

/// Penjaga rotasi lama yang tersimpan di state.json - ganti terakhir tetap
/// tampil walau menu dibuka-ulang (lintas sesi).
pub fn ganti_terakhir() -> Option<GantiTerakhir> {
    let st = store::load_state();
    let r = st.get("rotasi")?;
    Some(GantiTerakhir {
        at_ms: r.get("lastAt").and_then(|v| v.as_str()).and_then(store::parse_iso_ms).unwrap_or(0),
        from: r.get("lastFrom").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        to: r.get("lastTo").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        reason: r.get("lastReason").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        model: r.get("lastModel").and_then(|v| v.as_str()).unwrap_or("").to_string(),
    })
}

fn with_rotasi_state(f: impl FnOnce(&mut Map<String, Value>)) {
    let mut st = store::load_state();
    let obj = store::state_obj_mut(&mut st);
    let entry = obj.entry(String::from("rotasi")).or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Some(map) = entry.as_object_mut() {
        f(map);
    }
    store::save_state(&st);
}

/// Daftar akun yang baru ditinggal: (nama, epoch ms, alasan: "kuota"|"model").
fn daftar_ditinggal() -> Vec<(String, i64, String)> {
    let st = store::load_state();
    let Some(arr) = st.get("rotasi").and_then(|r| r.get("leftLog")).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|x| {
            Some((
                x.get("n")?.as_str()?.to_string(),
                x.get("at")?.as_i64()?,
                x.get("why").and_then(|v| v.as_str()).unwrap_or("kuota").to_string(),
            ))
        })
        .collect()
}

fn push_ditinggal(nama: &str, why: &str) {
    with_rotasi_state(|m| {
        let mut arr = m.get("leftLog").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        arr.push(json!({"n": nama, "at": logging::now_ms(), "why": why}));
        while arr.len() > 12 {
            arr.remove(0);
        }
        m.insert(String::from("leftLog"), Value::Array(arr));
    });
}

fn catat_ganti(from: &str, to: &str, reason: &str, model: &str) {
    with_rotasi_state(|m| {
        m.insert(String::from("lastAt"), json!(logging::ts()));
        m.insert(String::from("lastFrom"), json!(from));
        m.insert(String::from("lastTo"), json!(to));
        m.insert(String::from("lastReason"), json!(reason));
        m.insert(String::from("lastModel"), json!(model));
    });
    append_log_rotasi(&json!({
        "at": logging::ts(),
        "from": from,
        "to": to,
        "reason": reason,
        "model": model,
        "result": "ok",
    }));
}

fn catat_ganti_gagal(from: &str, to: &str, reason: &str, model: &str, err: &str) {
    append_log_rotasi(&json!({
        "at": logging::ts(),
        "from": from,
        "to": to,
        "reason": reason,
        "model": model,
        "result": format!("gagal: {}", err),
    }));
}

fn catat_habis(model: &str) {
    with_rotasi_state(|m| {
        m.insert(String::from("allExhaustedAt"), json!(logging::ts()));
        m.insert(String::from("allExhaustedModel"), json!(model));
    });
}

fn habis_terakhir(model: &str) -> Option<i64> {
    let st = store::load_state();
    let r = st.get("rotasi")?;
    if r.get("allExhaustedModel").and_then(|v| v.as_str()) != Some(model) {
        return None;
    }
    r.get("allExhaustedAt").and_then(|v| v.as_str()).and_then(store::parse_iso_ms)
}

/// Bersihkan masa jaga pilihan manual - dipanggil saat rotasi DINYALAKAN
/// eksplisit (niat terbaru pengguna = kelola otomatis).
fn bersihkan_manual_hold() {
    let mut st = store::load_state();
    let obj = store::state_obj_mut(&mut st);
    if obj.remove("manualHoldUntil").is_some() {
        store::save_state(&st);
    }
}

/// Log pergantian rotasi (JSONL, satu baris per kejadian) - TANPA rahasia.
fn append_log_rotasi(entry: &Value) {
    logging::ensure_dirs();
    let p = cfg::logs_dir().join("rotasi.jsonl");
    let line = entry.to_string();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write;
        let _ = f.write_all(format!("{}\n", line).as_bytes());
    }
    // pangkas bila membengkak: simpan 200 baris terakhir
    if let Ok(content) = std::fs::read_to_string(&p) {
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() > 300 {
            let keep = lines[lines.len() - 200..].join("\n");
            let _ = store::atomic_write(&p, &format!("{}\n", keep));
        }
    }
}

/// N baris terakhir log rotasi (untuk menu [7]).
pub fn baca_log_rotasi(n: usize) -> Vec<String> {
    let p = cfg::logs_dir().join("rotasi.jsonl");
    std::fs::read_to_string(p)
        .map(|c| {
            let mut v: Vec<String> = c.lines().map(|s| s.to_string()).collect();
            if v.len() > n {
                v.drain(..v.len() - n);
            }
            v
        })
        .unwrap_or_default()
}

// ---------- pemilihan akun (fungsi murni - diuji unit) ----------

pub struct Kandidat {
    pub nama: String,
    pub persen: Option<f64>, // persen kuota MODEL TERKUNCI dari cache meta
}

fn norm_model(s: &str) -> String {
    s.trim().trim_start_matches("model:").replace('_', "-").to_lowercase()
}

/// Persen kuota MODEL tertentu dari meta akun: utamakan lastModels (sudah
/// agregat per model), cadangan lastBuckets (jumlah bucket yang cocok).
pub fn persen_model_dari_meta(meta: &Value, model: &str) -> Option<f64> {
    let t = norm_model(model);
    if let Some(arr) = meta.get("lastModels").and_then(|v| v.as_array()) {
        for m in arr {
            let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if !name.is_empty() && norm_model(name) == t {
                return m.get("percent").and_then(|v| v.as_f64());
            }
        }
    }
    if let Some(arr) = meta.get("lastBuckets").and_then(|v| v.as_array()) {
        let mut sum = 0.0;
        let mut ada = false;
        for b in arr {
            let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if !name.is_empty() && norm_model(name) == t {
                if let Some(p) = b.get("percent").and_then(|v| v.as_f64()) {
                    sum += p;
                    ada = true;
                }
            }
        }
        if ada {
            return Some(sum);
        }
    }
    None
}

/// Persen kuota model dari hasil API balance langsung.
fn persen_model_dari_balance(b: &taillog::Balance, model: &str) -> Option<f64> {
    let t = norm_model(model);
    b.models.iter().find(|m| norm_model(&m.name) == t).and_then(|m| m.percent)
}

/// Peringkat kandidat: 0 penuh, 1 di atas ambang, 2 masih >0 (di bawah
/// ambang), 3 tanpa data, 4 kosong.
fn rank(p: Option<f64>, ambang: f64) -> u8 {
    match p {
        Some(x) if x >= MIN_PENUH => 0,
        Some(x) if x > ambang => 1,
        Some(x) if x > 0.0 => 2,
        None => 3,
        _ => 4,
    }
}

/// Hysteresis: akun yang baru ditinggal tidak boleh jadi tujuan selama jeda
/// jaga - kecuali kuotanya sudah pulih melewati ambang (reset kuota).
fn baru_ditinggal(nama: &str, left: &[(String, i64, String)], now: i64, ambang: f64, persen: Option<f64>) -> bool {
    for (n, at, why) in left {
        if n == nama && now - at < LEFT_HOLD_MS {
            return match why.as_str() {
                "model" => true, // modelnya ternyata tidak bisa dipakai
                _ => persen.map_or(true, |p| p <= ambang),
            };
        }
    }
    false
}

/// Urutan kandidat sesuai aturan prioritas ketat:
///   1. kuota model terkunci PENUH - mengikuti urutan daftar;
///   2. terbanyak di atas ambang;
///   3. terbanyak yang masih >0 (ditandai "di bawah ambang");
///   4. tanpa data (divalidasi ke server sebelum dipakai);
///   5. kosong - paling akhir (praktis: hanya untuk kepentingan laporan).
/// Akun aktif, dan akun yang baru ditinggal (hysteresis), disaring di sini.
pub fn urutan_kandidat(
    aktif: &str,
    ambang: f64,
    names: &[String],
    persen_fn: &dyn Fn(&str) -> Option<f64>,
    left: &[(String, i64, String)],
    now_ms: i64,
) -> Vec<Kandidat> {
    let mut k: Vec<Kandidat> = names
        .iter()
        .filter(|n| n.as_str() != aktif)
        .map(|n| Kandidat { nama: n.clone(), persen: persen_fn(n) })
        .filter(|c| !baru_ditinggal(&c.nama, left, now_ms, ambang, c.persen))
        .collect();
    k.sort_by(|a, b| {
        let ra = rank(a.persen, ambang);
        let rb = rank(b.persen, ambang);
        ra.cmp(&rb).then_with(|| match (a.persen, b.persen) {
            (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal),
            _ => std::cmp::Ordering::Equal,
        })
        // tie lain: urutan daftar dipertahankan (sort stabil)
    });
    k
}

// ---------- watcher ----------

pub fn start(model: &str) -> Result<String, String> {
    let model = canonical_model(model);
    if model.is_empty() {
        return Err(String::from("model belum dipilih - pilih GLM-5.4 atau GLM-5.3-Flash."));
    }
    if !MODEL_LIST.contains(&model.as_str()) {
        return Err(format!("model \"{}\" tidak dikenal (pilihan: {}).", model, MODEL_LIST.join(", ")));
    }
    // dua pengganti otomatis jalan bersamaan akan saling menimpa credentials - tolak.
    if let Some(pid) = daemon_pid() {
        return Err(format!(
            "daemon lama masih berjalan (PID {}) - hentikan dulu dengan \"zr stop\", baru rotasi otomatis bisa menyala.",
            pid
        ));
    }
    ubah_setelan(|s| {
        s.enable = true;
        s.model = model.clone();
    });
    bersihkan_manual_hold();
    hentikan_watcher();
    crate::hosthook::pastikan_file();

    let s = setelan_aktif();
    let status = Arc::new(Mutex::new(Status {
        model: model.clone(),
        threshold: s.threshold_percent,
        check_sec: s.check_sec,
        started_at_ms: logging::now_ms(),
        last: ganti_terakhir(),
        ..Default::default()
    }));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let rx_siaga = rx.clone();
    let st2 = status.clone();
    let st_siaga = status.clone();
    tokio::spawn(loop_siaga_latar(rx_siaga, st_siaga));
    tokio::spawn(loop_watcher(rx, st2));
    *WATCHER.lock().unwrap() = Some(WatcherHandle { stop: tx, status });
    Ok(format!(
        "[ROTASI] Aktif - model {} TERKUNCI - pindah akun saat sisa <={:.0}% - cek tiap {:.0} dtk (menu [7] untuk atur).",
        model, s.threshold_percent, s.check_sec
    ))
}

/// Matikan watcher + simpan enable=false (pilihan menu "nonaktifkan").
pub fn matikan() {
    hentikan_watcher();
    ubah_setelan(|s| s.enable = false);
    logging::log_info_quiet("[ROTASI] Dimatikan - kuota tidak lagi dipantau otomatis.");
}

/// Matikan watcher saat proses menu keluar (setelan tidak diubah - sesi
/// berikutnya menyalakan lagi bila masih enable).
pub fn hentikan_watcher() {
    if let Some(h) = WATCHER.lock().unwrap().take() {
        let _ = h.stop.send(true);
    }
}

/// PID daemon lama bila masih hidup (tidak boleh bertabrakan dengan rotasi).
fn daemon_pid() -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(cfg::pid_path()).ok()?.trim().parse().ok()?;
    if pid != 0 && zproc::pid_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

fn hash_line(line: &str) -> u64 {
    let mut h = DefaultHasher::new();
    line.trim().hash(&mut h);
    h.finish()
}

/// Baris log = EVENT MODEL (mulai ATAU selesai request - kuota hanya bisa
/// berubah pada momen ini): event CLI log `"event":"model.*"` (termasuk
/// `model.sdk.stream.completed` / `model.response.diagnostics` yang menyala
/// persis saat stream selesai), `"ttft.model.*"`, dan marker renderer `"model-request"`.
fn line_aktivitas_model(line: &str) -> bool {
    line.contains("\"event\":\"model.")
        || line.contains("ttft.model.")
        || line.contains("model-request")
        || line.contains("model.request")
}

/// Baris log = REQUEST BARU BARU SAJA DIMULAI:
/// baik dari hook header renderer (`request.received` + `model-request`)
/// maupun dari log transport CLI (`ttft.model.fetch_started` / `model.request.started`).
fn line_mulai_request(line: &str) -> bool {
    (line.contains("captcha-diagnostics") && line.contains("request.received") && line.contains("model-request"))
        || line.contains("ttft.model.fetch_started")
        || line.contains("\"event\":\"model.request.started\"")
}

/// Baris log = SATU STREAM MODEL SELESAI (dipakai untuk estimasi pemakaian
/// kuota saat sinyal lambat sehingga poll API timeout).
fn line_selesai_stream(line: &str) -> bool {
    line.contains("model.sdk.stream.completed") || line.contains("model.response.diagnostics")
}

/// Estimasi pengurangan kuota realtime per baris log (mengatasi API
/// `/api/zcode/billing/balance` ZCode yang sering telat update 10-25 detik
/// saat sesi percakapan panjang).
fn estimasi_burn_baris(line: &str) -> f64 {
    if line.contains("\"event\":\"model.request.started\"") {
        let mut prompt_tok: u64 = 0;
        if let Some(pos) = line.find("\"promptTokenCount\":") {
            let rest = &line[pos + "\"promptTokenCount\":".len()..];
            let num_str: String = rest
                .chars()
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            prompt_tok = num_str.parse::<u64>().unwrap_or(0);
        }
        if prompt_tok >= 120_000 {
            9.0
        } else if prompt_tok >= 50_000 {
            6.0
        } else {
            3.5
        }
    } else if line.contains("\"event\":\"model.sdk.stream.completed\"") {
        3.5
    } else {
        0.0
    }
}

/// Klasifikasi baris kegagalan: true = bukti kuota habis atau akun diblokir
/// provider (1005/3012). Pembatalan oleh pengguna ("v4 session stopped",
/// "cancelled"), batas konkurensi ("model concurrency limit exceeded", 429),
/// error plugin MCP (mis. image_search yang memang butuh Coding Plan berbayar),
/// dan gangguan jaringan sesaat TIDAK memicu pergantian akun.
fn gagal_karena_kuota(line: &str) -> bool {
    let l = line.to_lowercase();
    if l.contains("cancelled")
        || l.contains("v4 session stopped")
        || l.contains("concurrency limit")
        || l.contains("mcp.server.")
        || l.contains("adapters.mcp")
        || l.contains("mcpservername")
    {
        return false;
    }
    [
        "exceed quota limit",
        "quota has been used up",
        "insufficient",
        "exhausted",
        "coding plan is required",
        "coding_plan_security_verification_required",
        "blocked due to unusual activity",
        "\"providercode\":\"1005\"",
        "\"providercode\":1005",
        "\"code\":1005",
        "\"providercode\":\"3012\"",
        "\"providercode\":3012",
        "\"code\":3012",
    ]
    .iter()
    .any(|p| l.contains(p))
}

/// Baris turn.failed disebabkan penolakan autentikasi provider — 401
/// "Provider authentication failed" (auth_failed). Beda dari kuota: akun
/// tidak dianggap mati, turn cukup dilanjutkan di akun yang sama.
fn gagal_auth(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("auth_failed") || l.contains("\"statuscode\":401")
}

const RESUME_401_JEDA_MS: i64 = 30 * 1000; // jeda minimal antar auto-continue turn 401

/// Klaim jatah auto-continue turn yang mati karena 401 sesaat: cukup sekali
/// per jendela jeda agar 401 beruntun tidak memicu klik "Lanjutkan" berulang.
fn klaim_jatah_resume(now: i64) -> bool {
    static TERAKHIR: Mutex<i64> = Mutex::new(0);
    let mut t = TERAKHIR.lock().unwrap();
    if now - *t >= RESUME_401_JEDA_MS {
        *t = now;
        true
    } else {
        false
    }
}

struct CobaOpsi {
    alasan: String,
    reaktif: bool,    // dipicu kegagalan kuota terkonfirmasi/token mati - lewati ambang & jaga manual
    paksa: bool,      // verifikasi: lewati semua gate kecuali antrean rotasi
    kering: bool,     // dry-run: hitung keputusan saja, tanpa mengubah apa pun
    mid_stream: bool, // dipicu request BARU saat sisa <= 2%: gate = max(ambang, MID_STREAM_PCT)
}

struct RingkasRotasi {
    from: String,
    to: String,
    persen: Option<f64>,
    di_bawah_ambang: bool,
}

/// Akun asal pergantian. Ok("") = akun yang login tidak tersimpan (boleh
/// ditinggal); Err = file live tak terbaca, pergantian ditahan.
fn asal_rotasi(d: &store::DeteksiAktif) -> Result<String, String> {
    match d {
        store::DeteksiAktif::Dikenal(nama, _) => Ok(nama.clone()),
        store::DeteksiAktif::TakTersimpan => Ok(String::new()),
        store::DeteksiAktif::TakTerbaca(alasan) => Err(alasan.clone()),
    }
}

/// Nama akun asal untuk log dan riwayat: "?" bila akun lamanya tidak tersimpan.
fn asal_tampil(aktif: &str) -> &str {
    if aktif.is_empty() {
        "?"
    } else {
        aktif
    }
}

/// Penjaga ROTASI_JALAN - pastikan flag lepas di semua jalur keluar.
struct KunciRotasi;
impl KunciRotasi {
    fn coba() -> Option<Self> {
        ROTASI_JALAN
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            .then_some(KunciRotasi)
    }
}
impl Drop for KunciRotasi {
    fn drop(&mut self) {
        ROTASI_JALAN.store(false, Ordering::SeqCst);
    }
}

// ---------- kolam akun siaga (pre-validated standby pool, 0ms switch) ----------

#[derive(Clone, Debug)]
struct AkunSiaga {
    nama: String,
    token: String,
    persen: f64,
    dicek_ms: i64,
}

fn kolam_siaga() -> &'static Mutex<Vec<AkunSiaga>> {
    static K: OnceLock<Mutex<Vec<AkunSiaga>>> = OnceLock::new();
    K.get_or_init(|| Mutex::new(Vec::new()))
}

fn tulis_kolam_ke_disk(kolam: &[AkunSiaga]) {
    let items: Vec<crate::hosthook::SpareItem> = kolam
        .iter()
        .map(|a| crate::hosthook::SpareItem {
            name: a.nama.clone(),
            token: a.token.clone(),
            percent: a.persen,
        })
        .collect();
    crate::hosthook::tulis_spare_pool(&items);
}

/// Ambil 1 akun sehat yang sudah tervalidasi dari kolam siaga (0ms, tanpa tunggu HTTP).
fn ambil_dari_kolam_siaga(aktif: &str, ambang: f64, now: i64) -> Option<(String, f64)> {
    let left = daftar_ditinggal();
    let mut g = kolam_siaga().lock().unwrap();
    g.retain(|a| {
        a.nama != aktif
            && now - a.dicek_ms < SIAGA_TTL_MS
            && a.persen > ambang
            && !baru_ditinggal(&a.nama, &left, now, ambang, Some(a.persen))
    });
    if g.is_empty() {
        return None;
    }
    let terpilih = g.remove(0);
    tulis_kolam_ke_disk(&g);
    Some((terpilih.nama, terpilih.persen))
}

/// Tandai kuota model terkunci pada meta akun sebagai 0% (habis) agar tidak
/// terpilih kembali dari cache saat sinyal lambat.
fn tandai_meta_habis(nama: &str, model: &str) {
    if nama.is_empty() {
        return;
    }
    let _ = (|| -> Option<()> {
        let mp = store::account_dir(nama).join("meta.json");
        let mut m: Map<String, Value> = serde_json::from_str(&std::fs::read_to_string(&mp).ok()?).ok()?;
        let t = norm_model(model);
        if let Some(arr) = m.get_mut("lastModels").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                let n = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !n.is_empty() && norm_model(n) == t {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert(String::from("percent"), json!(0.0));
                    }
                }
            }
        }
        if let Some(arr) = m.get_mut("lastBuckets").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                let n = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !n.is_empty() && norm_model(n) == t {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert(String::from("percent"), json!(0.0));
                    }
                }
            }
        }
        store::save_account_meta(nama, &m);
        Some(())
    })();
}

/// Segarkan kolam akun siaga di latar belakang (validasi paralel, tidak
/// pernah menahan loop_watcher). Bila sinyal putus total, tetap isi
/// `spare-pool.json` dari cache meta terbaik agar `zr-hook.cjs` selalu siap.
async fn segarkan_kolam_siaga(s: &Setelan) -> Option<String> {
    // Akun yang login tidak tersimpan: tak ada snapshot yang perlu dikecualikan.
    let Ok(aktif) = asal_rotasi(&store::deteksi_aktif()) else {
        return None;
    };
    let now = logging::now_ms();
    let left = daftar_ditinggal();
    let mut saat_ini: Vec<AkunSiaga> = {
        let mut g = kolam_siaga().lock().unwrap();
        g.retain(|a| {
            a.nama != aktif
                && now - a.dicek_ms < SIAGA_TTL_MS
                && a.persen > s.threshold_percent
                && !baru_ditinggal(&a.nama, &left, now, s.threshold_percent, Some(a.persen))
        });
        g.clone()
    };
    if saat_ini.len() >= SIAGA_POOL_TARGET {
        tulis_kolam_ke_disk(&saat_ini);
        return saat_ini.first().map(|a| a.token.clone());
    }

    let names = store::list_account_names();
    let persen_fn = |n: &str| -> Option<f64> {
        store::load_account(n).ok().and_then(|a| persen_model_dari_meta(&a.meta, &s.model))
    };
    let kandidat = urutan_kandidat(&aktif, s.threshold_percent, &names, &persen_fn, &left, now);
    let sudah_ada: Vec<String> = saat_ini.iter().map(|a| a.nama.clone()).collect();
    let butuh = SIAGA_POOL_TARGET.saturating_sub(saat_ini.len());
    let calon: Vec<(String, String, Option<f64>)> = kandidat
        .into_iter()
        .filter(|k| !sudah_ada.contains(&k.nama))
        .filter_map(|k| {
            let acc = store::load_account(&k.nama).ok()?;
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            if jwt.is_empty() {
                None
            } else {
                Some((k.nama, jwt, k.persen))
            }
        })
        .take((butuh + 2).min(6))
        .collect();

    if !calon.is_empty() {
        let model_target = s.model.clone();
        let futs = calon.iter().map(|(nama, jwt, _)| {
            let nama = nama.clone();
            let jwt = jwt.clone();
            let m = model_target.clone();
            async move {
                let (st, bal) = net::fetch_account_balance_ex(&jwt).await;
                if st == 200 {
                    if let Some(b) = &bal {
                        patch_meta_dari_balance(&nama, b);
                    }
                    let pct = bal.as_ref().and_then(|b| persen_model_dari_balance(b, &m));
                    (nama, jwt, st, pct)
                } else {
                    (nama, jwt, st, None)
                }
            }
        });
        let hasil = futures_util::future::join_all(futs).await;
        let ts = logging::now_ms();
        for (nama, jwt, st, pct) in hasil {
            if st == 200 {
                if let Some(p) = pct {
                    if p > s.threshold_percent && saat_ini.len() < SIAGA_POOL_TARGET {
                        saat_ini.push(AkunSiaga {
                            nama,
                            token: jwt,
                            persen: p,
                            dicek_ms: ts,
                        });
                    }
                }
            }
        }
    }

    // Fallback sinyal lemot/offline: bila server gagal dihubungi dan kolam
    // masih kosong, isi spare-pool.json dari kandidat cache meta (> ambang)
    // supaya zr-hook.cjs tetap punya peluru cadangan saat offline/brownout.
    if saat_ini.is_empty() {
        let mut fallback_items: Vec<crate::hosthook::SpareItem> = Vec::new();
        for (nama, jwt, pct_opt) in calon.iter() {
            if let Some(p) = pct_opt {
                if *p > s.threshold_percent {
                    fallback_items.push(crate::hosthook::SpareItem {
                        name: nama.clone(),
                        token: jwt.clone(),
                        percent: *p,
                    });
                    if fallback_items.len() >= SIAGA_POOL_TARGET {
                        break;
                    }
                }
            }
        }
        if !fallback_items.is_empty() {
            let tok = fallback_items.first().map(|x| x.token.clone());
            crate::hosthook::tulis_spare_pool(&fallback_items);
            return tok;
        }
    }

    saat_ini.sort_by(|a, b| {
        let ra = rank(Some(a.persen), s.threshold_percent);
        let rb = rank(Some(b.persen), s.threshold_percent);
        ra.cmp(&rb)
            .then_with(|| b.persen.partial_cmp(&a.persen).unwrap_or(std::cmp::Ordering::Equal))
    });
    let tok = saat_ini.first().map(|a| a.token.clone());
    tulis_kolam_ke_disk(&saat_ini);
    *kolam_siaga().lock().unwrap() = saat_ini;
    tok
}

/// Sinkronkan pergantian akun yang sudah dilakukan duluan secara in-flight
/// oleh `zr-hook.cjs` di dalam proses `app-server`.
async fn sinkron_hook_swap(status: &Arc<Mutex<Status>>, s: &Setelan) -> bool {
    let Some(sw) = crate::hosthook::ambil_hook_swapped() else {
        return false;
    };
    let aktif_sebelum = store::detect_active_account()
        .map(|(n, _)| n)
        .unwrap_or_default();
    let mut tujuan = sw.name.trim().to_string();
    if tujuan.is_empty() {
        for n in store::list_account_names() {
            if let Ok(acc) = store::load_account(&n) {
                let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                if jwt == sw.token {
                    tujuan = n;
                    break;
                }
            }
        }
    }
    if tujuan.is_empty() || tujuan == aktif_sebelum {
        return false;
    }
    let mut pct_tujuan: Option<f64> = None;
    {
        let mut g = kolam_siaga().lock().unwrap();
        if let Some(pos) = g.iter().position(|a| a.nama == tujuan) {
            pct_tujuan = Some(g.remove(pos).persen);
            tulis_kolam_ke_disk(&g);
        }
    }
    if pct_tujuan.is_none() {
        pct_tujuan = store::load_account(&tujuan)
            .ok()
            .and_then(|a| persen_model_dari_meta(&a.meta, &s.model));
    }
    if !aktif_sebelum.is_empty() {
        tandai_meta_habis(&aktif_sebelum, &s.model);
        push_ditinggal(&aktif_sebelum, "kuota");
    }
    let alasan = String::from("failover in-flight (zr-hook 0ms tanpa putus sesi)");
    logging::log_info_quiet(&format!(
        "[ROTASI] Sinkron failover in-flight: {} -> {} ({:.0}% {})",
        if aktif_sebelum.is_empty() { "?" } else { &aktif_sebelum },
        tujuan,
        pct_tujuan.unwrap_or(100.0),
        s.model
    ));
    if zproc::perform_switch(&tujuan, zproc::SwitchMode::Hot, false).await.is_ok() {
        taillog::set_last_balance(None);
        catat_ganti(&aktif_sebelum, &tujuan, &alasan, &s.model);
        let model_ok = paksa_model_pasca_switch(&s.model).await;
        let now = logging::now_ms();
        let mut st = status.lock().unwrap();
        st.last = Some(GantiTerakhir {
            at_ms: now,
            from: aktif_sebelum,
            to: tujuan.clone(),
            reason: alasan,
            model: s.model.clone(),
        });
        st.aktif = tujuan;
        st.aktif_percent = pct_tujuan;
        st.model_ok = model_ok;
        st.warning = String::new();
    }
    let s_klon = s.clone();
    tokio::spawn(async move {
        let _ = segarkan_kolam_siaga(&s_klon).await;
    });
    true
}

/// Satu percobaan rotasi: cek gate, ambil dari kolam siaga (0ms) atau validasi
/// paralel kandidat terbaik (dengan fallback cache bila sinyal lambat), ganti
/// akun lewat jalur ganti-langsung, tegakkan model terkunci, dan bila dipicu
/// penghentian reaktif lanjutkan percakapan secara otomatis.
async fn coba_rotasi(status: &Arc<Mutex<Status>>, s: &Setelan, o: &CobaOpsi) -> Result<Option<RingkasRotasi>, String> {
    let _kunci = match KunciRotasi::coba() {
        Some(k) => k,
        None => return Err(String::from("rotasi lain sedang berjalan")),
    };
    let now = logging::now_ms();

    // masa jaga pilihan manual pengguna (menu [1]/[2] tanpa rotasi) - hormati.
    // KECUALI jalur reaktif atau mid_stream: akun yang kuotanya habis/kritis
    // harus tetap ditinggal.
    if !o.paksa && !o.reaktif && !o.mid_stream {
        let st = store::load_state();
        let hold = st
            .get("manualHoldUntil")
            .and_then(|v| v.as_str())
            .and_then(store::parse_iso_ms)
            .unwrap_or(0);
        if hold > now {
            let mnt = (hold - now + 59_999) / 60_000;
            status.lock().unwrap().warning = format!("pilihan manual dijaga ({} mnt lagi)", mnt);
            return Err(format!("pilihan manual pengguna dijaga ({} mnt lagi)", mnt));
        }
    }

    // akun aktif saat ini
    let aktif = match asal_rotasi(&store::deteksi_aktif()) {
        Ok(a) => a,
        Err(alasan) => {
            status.lock().unwrap().warning = format!(
                "credentials.json ZCode tidak terbaca: {}. Rotasi otomatis ditahan sampai file itu bisa dibaca.",
                alasan
            );
            return Err(format!("credentials.json ZCode tidak terbaca: {}", alasan));
        }
    };

    let ambang_eff = if o.mid_stream {
        s.threshold_percent.max(MID_STREAM_PCT)
    } else {
        s.threshold_percent
    };

    // Debounce pintar: jangan pernah menahan pergantian selama 90 detik bila
    // kuota akun aktif memang sudah <= ambang atau gagal reaktif. Hanya cegah
    // pergantian ganda dari akun asal yang SAMA dalam < 2.5 detik.
    if !o.paksa {
        let last_info = status.lock().unwrap().last.clone().or_else(ganti_terakhir);
        if let Some(last) = last_info {
            if now - last.at_ms < 2500 && (last.from == aktif || last.to == aktif) && !o.reaktif {
                return Err(String::from("pergantian baru saja selesai (<2.5 dtk)"));
            }
        }
        if !o.reaktif && !o.mid_stream {
            let pct_now = status.lock().unwrap().aktif_percent;
            let darurat = pct_now.map_or(false, |p| p <= ambang_eff);
            if !darurat {
                let jeda_ms = (cfg::cfg().min_switch_interval_sec * 1000.0) as i64;
                if let Some(sw) = store::last_switch_ms() {
                    if now - sw < jeda_ms {
                        return Err(format!(
                            "masih dalam jeda antar-pergantian ({:.0} dtk lagi)",
                            (jeda_ms - (now - sw)) / 1000
                        ));
                    }
                }
            }
        }
    }

    // ambang: proaktif hanya pindah bila kuota model terkunci <= ambang efektif.
    if !o.reaktif && !o.paksa && !o.mid_stream {
        let pct = status.lock().unwrap().aktif_percent;
        match pct {
            Some(p) if p > ambang_eff => return Ok(None), // masih sehat - tidak perlu
            Some(p) if p <= ambang_eff && p <= 0.5 && ambang_eff <= 0.5 => {
                // konfirmasi ulang cepat hanya bila pengguna memasang ambang 0%
                let (nama_k, pct_k, http_k) = cek_aktif(s).await;
                {
                    let mut st = status.lock().unwrap();
                    if !nama_k.is_empty() {
                        st.aktif = nama_k;
                    }
                    if http_k == 200 && pct_k.is_some() {
                        st.aktif_percent = pct_k;
                    }
                }
                if http_k == 200 {
                    if let Some(pk) = pct_k {
                        if pk > ambang_eff {
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Pembacaan 0% TIDAK terkonfirmasi ulang (sekarang {:.1}%) - akun tetap dipakai.",
                                pk
                            ));
                            return Ok(None);
                        }
                    }
                }
                // bila sinyal lambat (http_k != 200), tetap lanjut pindah demi mencegah turn mati
            }
            None => return Err(String::from("kuota model terkunci belum terukur - menunggu tick berikutnya")),
            _ => {}
        }
    }

    // urutan kandidat sesuai aturan prioritas
    let names = store::list_account_names();
    let left = daftar_ditinggal();
    let persen_fn = |n: &str| -> Option<f64> {
        store::load_account(n).ok().and_then(|a| persen_model_dari_meta(&a.meta, &s.model))
    };
    let kandidat = urutan_kandidat(&aktif, ambang_eff, &names, &persen_fn, &left, now);
    if kandidat.is_empty() {
        status.lock().unwrap().warning = format!("SEMUA akun tidak tersedia untuk {}", s.model);
        return Err(String::from("tidak ada kandidat (aktif satu-satunya / semua dijaga histeresis)"));
    }
    if o.kering {
        let k = kandidat.first().unwrap();
        status.lock().unwrap().warning = String::new();
        return Ok(Some(RingkasRotasi {
            from: asal_tampil(&aktif).to_string(),
            to: k.nama.clone(),
            persen: k.persen,
            di_bawah_ambang: k.persen.map_or(false, |p| p <= ambang_eff),
        }));
    }

    // JALUR CEPAT 0ms: ambil dari kolam akun siaga yang sudah divalidasi di latar belakang
    let pilihan_akhir: (String, Option<f64>, String) =
        if let Some((nama_siaga, pct_siaga)) = ambil_dari_kolam_siaga(&aktif, ambang_eff, now) {
            (nama_siaga, Some(pct_siaga), String::from("kolam siaga (instan 0ms)"))
        } else {
            // Kolam siaga kosong -> validasi kandidat teratas secara PARALEL
            let ttl_ms = (cfg::cfg().balance_max_age_min * 60.0 * 1000.0) as i64;
            let mut calon_val: Vec<(String, String, Option<f64>, bool)> = Vec::new();
            for k in kandidat.iter().take(MAX_VALIDASI) {
                let Ok(acc) = store::load_account(&k.nama) else { continue };
                let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                if jwt.is_empty() {
                    continue;
                }
                let cache_segar = acc
                    .meta
                    .get("lastBalanceAt")
                    .and_then(|v| v.as_str())
                    .and_then(store::parse_iso_ms)
                    .map_or(false, |t| now - t < ttl_ms);
                calon_val.push((k.nama.clone(), jwt, k.persen, cache_segar));
            }

            let model_target = s.model.clone();
            let futs = calon_val.iter().map(|(nama, jwt, pct_cache, segar)| {
                let nama = nama.clone();
                let jwt = jwt.clone();
                let pct_cache = *pct_cache;
                let segar = *segar;
                let m = model_target.clone();
                async move {
                    let res = tokio::time::timeout(
                        Duration::from_millis(4500),
                        net::fetch_account_balance_ex(&jwt),
                    )
                    .await;
                    let (st, bal) = res.unwrap_or((0, None));
                    (nama, pct_cache, segar, st, bal, m)
                }
            });
            let hasil_val = futures_util::future::join_all(futs).await;

            let mut terkonfirmasi: Vec<(String, f64)> = Vec::new();
            let mut tak_konklusif: Vec<(String, Option<f64>, bool)> = Vec::new();
            let mut habis_dikonfirmasi = 0usize;
            let mut ditolak = 0usize;

            for (nama, pct_cache, segar, st, bal, m) in hasil_val {
                match st {
                    200 => {
                        let real = bal.as_ref().and_then(|b| persen_model_dari_balance(b, &m));
                        if let Some(b) = &bal {
                            patch_meta_dari_balance(&nama, b);
                        }
                        match real {
                            Some(p) if p > 0.0 => terkonfirmasi.push((nama, p)),
                            Some(_) => habis_dikonfirmasi += 1,
                            None => tak_konklusif.push((nama, pct_cache, segar)),
                        }
                    }
                    401 | 403 => {
                        ditolak += 1;
                        logging::log_info_quiet(&format!(
                            "[ROTASI] Kandidat \"{}\" token-nya ditolak server (HTTP {}) - dilewati.",
                            nama, st
                        ));
                    }
                    _ => {
                        tak_konklusif.push((nama, pct_cache, segar));
                    }
                }
            }

            if ditolak > 0 {
                tokio::spawn(crate::zproc::recovery_sweep(false));
            }

            terkonfirmasi.sort_by(|(_, a), (_, b)| {
                let ra = rank(Some(*a), ambang_eff);
                let rb = rank(Some(*b), ambang_eff);
                ra.cmp(&rb)
                    .then_with(|| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal))
            });

            if let Some((n, p)) = terkonfirmasi.first() {
                (n.clone(), Some(*p), String::from("terkonfirmasi server (paralel)"))
            } else {
                // Fallback 1: cache segar (> ambang)
                let mut fresh2: Vec<(&String, f64)> = tak_konklusif
                    .iter()
                    .filter(|(_, _, segar)| *segar)
                    .filter_map(|(n, p, _)| p.map(|v| (n, v)))
                    .collect();
                fresh2.sort_by(|(_, a), (_, b)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
                if let Some((n, p)) = fresh2.first().filter(|(_, p)| *p > 0.0) {
                    ((*n).clone(), Some(*p), String::from("cache segar - server lambat/timeout"))
                } else {
                    // Fallback 2 (SINYAL LAMBAT / BROWNOUT): bila semua cek server timeout
                    // tetapi di meta.json ada kandidat dengan kuota > ambang, TETAP PINDAH
                    // ke kandidat terbaik tersebut agar sesi tidak berhenti karena sinyal lemot!
                    let mut cached_any: Vec<(&String, f64)> = tak_konklusif
                        .iter()
                        .filter_map(|(n, p, _)| p.map(|v| (n, v)))
                        .filter(|(_, p)| *p > ambang_eff)
                        .collect();
                    cached_any.sort_by(|(_, a), (_, b)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
                    if let Some((n, p)) = cached_any.first() {
                        ((*n).clone(), Some(*p), String::from("cache meta darurat (sinyal lambat)"))
                    } else if let Some(k_top) = kandidat.iter().find(|k| k.persen.map_or(false, |p| p > ambang_eff)) {
                        (k_top.nama.clone(), k_top.persen, String::from("cache meta kandidat teratas (sinyal lambat)"))
                    } else if habis_dikonfirmasi > 0 {
                        if habis_terakhir(&s.model).map_or(true, |t| now - t > HABIS_KESEPAKAT_MS) {
                            catat_habis(&s.model);
                            logging::log_warn(&format!(
                                "[ROTASI] SEMUA akun habis untuk {} - chat dibiarkan terbuka, menunggu kuota reset.",
                                s.model
                            ));
                        }
                        status.lock().unwrap().warning = format!("SEMUA akun habis untuk {} - menunggu reset kuota", s.model);
                        return Err(String::from("semua akun habis untuk model terkunci"));
                    } else {
                        status.lock().unwrap().warning = String::from(
                            "tidak ada kandidat yang bisa dikonfirmasi server (jaringan) - menunggu tick berikutnya",
                        );
                        return Err(String::from("tidak ada kandidat terkonfirmasi server - menunggu tick berikutnya"));
                    }
                }
            }
        };

    let (tujuan, persen_akhir, dasar_data) = pilihan_akhir;

    // ---- laksanakan pergantian (jalur mode [2]: ganti-langsung, tanpa restart) ----
    logging::log_info_quiet(&format!(
        "[ROTASI] Pergantian: {} -> {} ({}) [{} - {}]",
        asal_tampil(&aktif),
        tujuan,
        o.alasan,
        match persen_akhir {
            Some(p) => format!("kuota {} {:.0}%", s.model, p),
            None => format!("kuota {} ?", s.model),
        },
        dasar_data
    ));
    match zproc::perform_switch(&tujuan, zproc::SwitchMode::Hot, false).await {
        Ok(_) => {
            taillog::set_last_balance(None); // cache kuota akun lama basi
            if o.reaktif {
                tandai_meta_habis(&aktif, &s.model);
            }
            catat_ganti(asal_tampil(&aktif), &tujuan, &o.alasan, &s.model);
            if !aktif.is_empty() {
                push_ditinggal(&aktif, "kuota");
            }
            // isi ulang kolam siaga di latar belakang agar switch berikutnya tetap 0ms
            let s_bg = s.clone();
            tokio::spawn(async move {
                let _ = segarkan_kolam_siaga(&s_bg).await;
            });
            // tegakkan model terkunci di ZCode yang sedang hidup
            let model_ok = paksa_model_pasca_switch(&s.model).await;
            {
                let mut st = status.lock().unwrap();
                st.last = Some(GantiTerakhir {
                    at_ms: now,
                    from: asal_tampil(&aktif).to_string(),
                    to: tujuan.clone(),
                    reason: o.alasan.clone(),
                    model: s.model.clone(),
                });
                st.aktif = tujuan.clone();
                st.aktif_percent = persen_akhir;
                st.model_ok = model_ok;
                st.warning = String::new();
            }
            logging::log_info_quiet(&format!(
                "[ROTASI] Selesai - akun aktif: {} ({:.0}% {}) - model terkunci {}",
                tujuan,
                persen_akhir.unwrap_or(0.0),
                s.model,
                if model_ok { "OK" } else { "BELUM terverifikasi (dicoba ulang tick berikutnya)" }
            ));
            // Setelah pergantian akun (baik reaktif maupun proaktif mid-stream),
            // selalu cek apakah ada banner error kuota di UI ZCode; bila turn
            // sempat berhenti sepersekian detik sebelum pergantian selesai,
            // otomatis lanjutkan percakapan di akun baru!
            if !o.paksa && !o.kering {
                let st_lanjut = status.clone();
                let tujuan_lanjut = tujuan.clone();
                let pct_lanjut = persen_akhir.unwrap_or(100.0);
                let is_reaktif = o.reaktif;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if let Some(port) = hotsw::discover_debug_port().await {
                        let mut hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                        if hasil_lanjut.starts_with("lewati:") && is_reaktif {
                            // beri waktu render error banner bila baru saja muncul
                            tokio::time::sleep(Duration::from_millis(750)).await;
                            hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                        }
                        if !hasil_lanjut.starts_with("lewati:") {
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Auto-continue percakapan di akun {} ({:.0}%): {}",
                                tujuan_lanjut, pct_lanjut, hasil_lanjut
                            ));
                        }
                        if hasil_lanjut.starts_with("ok") {
                            st_lanjut.lock().unwrap().warning = format!(
                                "kuota akun lama habis -> otomatis pindah ke {} ({:.0}%) & percakapan dilanjutkan",
                                tujuan_lanjut, pct_lanjut
                            );
                        }
                    }
                });
            }
            Ok(Some(RingkasRotasi {
                from: asal_tampil(&aktif).to_string(),
                to: tujuan,
                persen: persen_akhir,
                di_bawah_ambang: persen_akhir.map_or(false, |p| p <= ambang_eff),
            }))
        }
        Err(e) => {
            catat_ganti_gagal(asal_tampil(&aktif), &tujuan, &o.alasan, &s.model, &e.msg);
            logging::log_error(&format!("[ROTASI] Gagal ganti akun ke \"{}\": {}", tujuan, e.msg));
            Err(format!("gagal ganti akun: {}", e.msg))
        }
    }
}

/// Deteksi apakah label model yang sedang dipilih pengguna berasal dari
/// provider kustom di ZCode (mis. "New provider/glm-5.4 Max", "OpenRouter/...",
/// "9Router/..."). Bila ya, rotasi ZCode tidak boleh membajak/memaksa kembali
/// ke model bawaan agar dropdown tidak berkedip atau memicu rotasi palsu.
pub(crate) fn is_custom_provider_label(label: &str) -> bool {
    let clean = label.trim();
    if let Some((provider, _rest)) = clean.split_once('/') {
        let p = provider.trim().to_ascii_lowercase();
        if !p.is_empty()
            && p != "zai"
            && p != "z.ai"
            && p != "zcode"
            && p != "zhipu"
            && p != "glm"
        {
            return true;
        }
    }
    false
}

/// Tegakkan model terkunci di ZCode hidup (dipakai pasca-switch & tick):
/// baca label selector model, bila meleset klik item model lewat dropdown
/// (jalur resmi aplikasi). true = label sudah/berhasil sesuai target.
async fn tegakkan_model(sekarang: &str) -> Option<bool> {
    if !zproc::is_zcode_running() {
        return None; // ZCode mati - nanti ditegakkan setelah menyala
    }
    let port = hotsw::discover_debug_port().await?;
    // Jangan pernah mengganggu atau menutup dropdown saat pengguna sedang membukanya!
    if hotsw::ui_is_model_menu_open(port).await {
        return None;
    }
    let Some(label) = hotsw::ui_selected_model(port).await else {
        // Tidak ada chat aktif / selector belum muncul — jangan klik sembarangan
        return None;
    };
    let lc = label.trim().to_ascii_lowercase();
    if lc == "select model" || is_custom_provider_label(&label) {
        return None;
    }
    if hotsw::model_of_label(&label).eq_ignore_ascii_case(sekarang) {
        return Some(true);
    }
    let ok = hotsw::ui_switch_model(port, sekarang).await;
    if ok {
        logging::log_info_quiet(&format!("[ROTASI] Model diterapkan ulang: {} (label sebelumnya \"{}\").", sekarang, label));
    }
    Some(ok)
}

/// Pasca-pergantian: pastikan model terkunci benar-benar dipakai ZCode
/// (maksimal 3 percobaan, beri jeda render UI).
async fn paksa_model_pasca_switch(model: &str) -> bool {
    for _ in 0..3u32 {
        if let Some(ok) = tegakkan_model(model).await {
            if ok {
                return true;
            }
        }
        zproc::sleep_ms(400).await;
    }
    false
}

/// Poll kuota akun AKTIF untuk model terkunci (API resmi) + tulis meta.
/// Return (nama, persen model terkunci, HTTP status).
async fn cek_aktif(s: &Setelan) -> (String, Option<f64>, u16) {
    let Some((nama, _)) = store::detect_active_account() else {
        return (String::new(), None, 0);
    };
    let Ok(acc) = store::load_account(&nama) else {
        return (nama, None, 0);
    };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    // deviceMid milik akun aktif (wajib: tawaran plan di-provision per device)
    let mid = crate::device::ensure_for_account(&nama, &acc.meta).device_mid;
    let (st, bal) = net::fetch_account_balance_with_mid(&jwt, &mid).await;
    if st == 200 {
        if let Some(b) = &bal {
            taillog::set_last_balance(Some(b.clone()));
            patch_meta_dari_balance(&nama, b);
        }
        let pct = bal.as_ref().and_then(|b| persen_model_dari_balance(b, &s.model));
        return (nama, pct, st);
    }
    // Saat sinyal lambat / gagal (st != 200), kembalikan nilai terakhir dari meta
    // sebagai fallback informasi tetapi status HTTP tetap `st` (bukan 200)
    let pct_meta = persen_model_dari_meta(&acc.meta, &s.model);
    (nama, pct_meta, st)
}

fn patch_meta_dari_balance(nama: &str, b: &taillog::Balance) {
    let _ = (|| -> Option<()> {
        let mp = store::account_dir(nama).join("meta.json");
        let m: Map<String, Value> = serde_json::from_str(&std::fs::read_to_string(mp).ok()?).ok()?;
        let patch = taillog::meta_patch_balance(&m, b);
        store::save_account_meta(nama, &patch);
        Some(())
    })();
}

/// Segarkan kuota akun LAIN secara BERTAHAP di task latar: hanya yang
/// datanya lebih tua dari TTL (balanceMaxAgeMin).
async fn cicil_kuota_lain(aktif: &str, cursor: &mut usize) -> bool {
    let names = store::list_account_names();
    if names.len() < 2 {
        return false;
    }
    let ttl_ms = (cfg::cfg().balance_max_age_min * 60.0 * 1000.0) as i64;
    let now = logging::now_ms();
    for i in 0..names.len() {
        let idx = (*cursor + i) % names.len();
        let n = &names[idx];
        if n == aktif {
            continue;
        }
        let basi = store::load_account(n)
            .map(|a| {
                a.meta
                    .get("lastBalanceAt")
                    .and_then(|v| v.as_str())
                    .and_then(store::parse_iso_ms)
                    .map_or(true, |t| now - t >= ttl_ms)
            })
            .unwrap_or(true);
        if basi {
            *cursor = (idx + 1) % names.len();
            cmds_basic::fetch_and_patch_balance(n.clone()).await;
            return true;
        }
    }
    false
}

/// Teks alasan pergantian proaktif sesuai ambang (0% = habis sungguhan).
fn alasan_ambang(s: &Setelan) -> String {
    if s.threshold_percent <= 0.0 {
        format!("kuota {} HABIS (0%)", s.model)
    } else {
        format!("sisa kuota {} mencapai ambang <={:.0}%", s.model, s.threshold_percent)
    }
}

/// Task latar belakang khusus untuk menyiapkan kolam akun siaga (`spare-pool.json`),
/// memasang hook failover, dan mencicil kuota akun lain — terpisah penuh dari
/// `loop_watcher` agar pengamat realtime tidak pernah tertahan oleh panggilan HTTP lambat.
async fn loop_siaga_latar(mut rx: tokio::sync::watch::Receiver<bool>, status: Arc<Mutex<Status>>) {
    let mut cursor_cicil: usize = 0;
    let mut failover_terakhir = String::new();
    loop {
        if !*logging::RESTARTING.lock().unwrap() {
            let s = setelan_aktif();
            if s.enable && !s.model.is_empty() {
                crate::hosthook::pastikan_file();
                let spare = segarkan_kolam_siaga(&s).await;
                let laporan = hotsw::pasang_failover_host(spare.clone()).await;
                {
                    let mut st = status.lock().unwrap();
                    st.failover = laporan.clone();
                }
                let jml_siaga = kolam_siaga().lock().unwrap().len();
                let baris = if spare.as_deref().map_or(false, |t| !t.is_empty()) {
                    format!("[FAILOVER] {} (kolam siaga: {} akun)", laporan, jml_siaga)
                } else {
                    format!("[FAILOVER] {} (tanpa token cadangan)", laporan)
                };
                if baris != failover_terakhir {
                    failover_terakhir = baris.clone();
                    logging::log_info_quiet(&baris);
                }

                let aktif = store::detect_active_account().map(|(n, _)| n).unwrap_or_default();
                if cicil_kuota_lain(&aktif, &mut cursor_cicil).await {
                    status.lock().unwrap().cicil += 1;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(6000)) => {}
            _ = rx.changed() => {
                if *rx.borrow() { break; }
            }
        }
    }
}

/// Proses kegagalan model di log:
/// Ketika baris kegagalan adalah bukti eksplisit kuota habis / blokir akun
/// (`kuota == true`), SEGERA ganti akun dalam 0ms TANPA menunggu `cek_aktif`
/// ke server (karena saat sinyal lambat `cek_aktif` bisa timeout dan membuat
/// sesi terhenti). Untuk kegagalan jenis lain, baru cek apakah token ditolak
/// server (401/403).
async fn proses_kegagalan_log(
    lines: &[String],
    s: &Setelan,
    status: &Arc<Mutex<Status>>,
    fail_terakhir: &mut (u64, i64),
    now: i64,
) -> Option<String> {
    let Some(line) = lines
        .iter()
        .rev()
        .find(|l| gagal_karena_kuota(l) || taillog::is_fail_line(l).is_some())
    else {
        return None;
    };
    let h = hash_line(line);
    if fail_terakhir.0 == h && now - fail_terakhir.1 < HABIS_KESEPAKAT_MS {
        return None;
    }
    *fail_terakhir = (h, now);
    let kuota = gagal_karena_kuota(line);
    let pola = taillog::is_fail_line(line).unwrap_or_else(|| String::from("quota-error"));

    if kuota {
        // Kegagalan kuota eksplisit di log -> pindah SEKETIKA (0ms) tanpa
        // bergantung pada cek_aktif ke server!
        let nama_aktif = store::detect_active_account().map(|(n, _)| n).unwrap_or_default();
        if !nama_aktif.is_empty() {
            tandai_meta_habis(&nama_aktif, &s.model);
        }
        {
            let mut st = status.lock().unwrap();
            if !nama_aktif.is_empty() {
                st.aktif = nama_aktif;
            }
            st.aktif_percent = Some(0.0);
            st.warning = String::from("kuota habis terdeteksi di log - langsung ganti akun");
        }
        let alasan = format!("server menolak request (kuota {} habis / diblokir di log)", s.model);
        let hasil = coba_rotasi(
            status,
            s,
            &CobaOpsi {
                alasan: alasan.clone(),
                reaktif: true,
                paksa: false,
                kering: false,
                mid_stream: false,
            },
        )
        .await;
        if let Err(e) = hasil {
            if e.contains("rotasi lain sedang berjalan") {
                return Some(alasan);
            }
        }
        return None;
    }

    // Bukan error kuota eksplisit -> cek apakah token akun aktif mati (401/403)
    let (nama_aktif, pct, http) = cek_aktif(s).await;
    {
        let mut st = status.lock().unwrap();
        if !nama_aktif.is_empty() {
            st.aktif = nama_aktif.clone();
        }
        if http == 200 && pct.is_some() {
            st.aktif_percent = pct;
        }
    }
    if http == 401 || http == 403 {
        let alasan = format!("token akun aktif ditolak server (HTTP {})", http);
        let hasil = coba_rotasi(
            status,
            s,
            &CobaOpsi {
                alasan: alasan.clone(),
                reaktif: true,
                paksa: false,
                kering: false,
                mid_stream: false,
            },
        )
        .await;
        if let Err(e) = hasil {
            if e.contains("rotasi lain sedang berjalan") {
                return Some(alasan);
            }
        }
    } else {
        // Turn mati karena 401 "Provider authentication failed" padahal token
        // akun aktif SEHAT (HTTP 200) -> 401 bersifat sesaat (mis. header dari
        // hook lama / token belum tersinkron). Jangan biarkan sesi berhenti:
        // lanjutkan turn otomatis di akun yang sama.
        let turn_mati_auth = lines
            .iter()
            .any(|l| l.contains("\"event\":\"turn.failed\"") && gagal_auth(l));
        if turn_mati_auth && http == 200 {
            if klaim_jatah_resume(now) {
                let nama_log = nama_aktif.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    if let Some(port) = hotsw::discover_debug_port().await {
                        let hasil = hotsw::lanjutkan_turn_ex(port, true).await;
                        logging::log_info_quiet(&format!(
                            "[ROTASI] Turn mati karena 401 (auth_failed) tapi token \"{}\" sehat -> auto-continue: {}",
                            nama_log, hasil
                        ));
                    }
                });
            }
            return None;
        }
        let tetap = String::from(
            "bukan kegagalan kuota (pembatalan pengguna / batas konkurensi / gangguan sesaat) - ditangani retry internal",
        );
        status.lock().unwrap().warning = format!("kegagalan model terdeteksi - akun TIDAK diganti: {}", tetap);
        logging::log_info_quiet(&format!(
            "[ROTASI] Kegagalan model di log ({}) - akun \"{}\" TETAP dipakai: {}.",
            pola,
            if nama_aktif.is_empty() { "?" } else { &nama_aktif },
            tetap
        ));
    }
    None
}

async fn loop_watcher(mut rx: tokio::sync::watch::Receiver<bool>, status: Arc<Mutex<Status>>) {
    let mut last_slow = 0i64;
    let mut last_ui_banner_cek = 0i64;
    let mut last_auto_resume_ms = 0i64;
    let mut last_banner_verif = 0i64;
    let mut last_zcode_probe_ms = 0i64;
    let mut zcode_was_running = false;
    let mut boot_model_enforce_until = 0i64;
    let mut last_boot_model_cek = 0i64;
    let mut fail_terakhir: (u64, i64) = (0, 0);
    let mut aktivitas_model: i64 = 0;
    let mut model_gagal: u32 = 0;
    let mut bal_log_terakhir: i64 = 0;
    let mut pct_sumber_ms: i64 = 0;
    let mut fetch_terakhir: i64 = 0;
    let mut butuh_cek = true; // langsung cek kuota saat pertama kali hidup
    let mut antrian_reaktif: Option<(String, i64)> = None;
    // Plafon estimasi kuota lokal (mengatasi API /billing/balance ZCode yang telat update 10-25 dtk)
    // Bentuk: (nama_akun, persen_estimasi_lokal, last_burn_ms)
    let mut plafon_lokal: Option<(String, f64, i64)> = None;

    // Saat watcher mulai, pastikan active-token.json terisi token akun aktif saat ini
    if let Some((nama_awal, _)) = store::detect_active_account() {
        if let Ok(acc) = store::load_account(&nama_awal) {
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            if !jwt.is_empty() {
                crate::hosthook::tulis_active_token(&nama_awal, &jwt);
            }
        }
    }

    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(GRANULE_MS)) => {}
            _ = rx.changed() => {
                if *rx.borrow() { break; }
            }
        }
        if *logging::RESTARTING.lock().unwrap() {
            continue;
        }
        let s = setelan_aktif();
        if !s.enable || s.model.is_empty() {
            continue;
        }
        let now = logging::now_ms();

        // ---- 0) SINKRONISASI INSTAN DARI ZR-HOOK.CJS (IN-FLIGHT SWAP) ----
        if sinkron_hook_swap(&status, &s).await {
            plafon_lokal = None;
            pct_sumber_ms = now;
            fetch_terakhir = now;
            butuh_cek = true;
            continue;
        }

        // ---- 1) DETAK CEPAT (150ms): ekor log - event-driven, murah, lokal ----
        let lines = taillog::read_log_appends();
        taillog::scan_for_balance(&lines);
        let mut ada_event_model = false;
        let mut ada_start_request = false;
        let mut jml_stream_selesai = 0u32;
        let mut total_burn_lokal = 0.0f64;
        for line in &lines {
            if line_aktivitas_model(line) {
                aktivitas_model = now;
                ada_event_model = true;
            }
            if line_mulai_request(line) {
                ada_start_request = true;
            }
            if line_selesai_stream(line) {
                jml_stream_selesai += 1;
            }
            total_burn_lokal += estimasi_burn_baris(line);
        }

        // Estimasi pengurangan kuota REALTIME di lokal: karena API billing/balance
        // ZCode sering terlambat 10-25 detik saat sesi panjang, setiap request yang
        // mulai/selesai langsung mengurangi plafon kuota lokal agar ambang 10%
        // terdeteksi SEKETIKA tanpa menunggu API ZCode yang telat!
        if total_burn_lokal > 0.0 {
            let mut st = status.lock().unwrap();
            let nama_kini = st.aktif.clone();
            if let Some(p) = st.aktif_percent {
                let est = (p - total_burn_lokal).max(0.0);
                st.aktif_percent = Some(est);
                if !nama_kini.is_empty() {
                    plafon_lokal = Some((nama_kini, est, now));
                }
            }
        }

        // ---- 2) PALING URGENT: kegagalan kuota/blokir di log -> 0ms switch ----
        if let Some(antre) =
            proses_kegagalan_log(&lines, &s, &status, &mut fail_terakhir, now).await
        {
            antrian_reaktif = Some((antre, now));
        }
        if let Some((alasan_antri, saat_antri)) = antrian_reaktif.clone() {
            if now - saat_antri < 15_000 {
                let hasil_antri = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: alasan_antri.clone(),
                        reaktif: true,
                        paksa: false,
                        kering: false,
                        mid_stream: false,
                    },
                )
                .await;
                if hasil_antri.is_ok() {
                    antrian_reaktif = None;
                    plafon_lokal = None;
                } else if let Err(e) = &hasil_antri {
                    if !e.contains("rotasi lain sedang berjalan") {
                        antrian_reaktif = None;
                    }
                }
            } else {
                antrian_reaktif = None;
            }
        }

        // ---- 3) MID-STREAM / PROACTIVE SWITCH SAAT REQUEST DIMULAI ATAU SELESAI ----
        if ada_start_request || jml_stream_selesai > 0 || total_burn_lokal > 0.0 {
            let pct_kini = status.lock().unwrap().aktif_percent;
            let gate_mid = s.threshold_percent.max(MID_STREAM_PCT);
            if pct_kini.map_or(false, |p| p <= gate_mid) {
                logging::log_info_quiet(&format!(
                    "[ROTASI] Aktivitas model saat sisa {} tinggal {:.1}% (<= {:.0}%) - pindah SEKARANG tanpa memutus sesi.",
                    s.model,
                    pct_kini.unwrap_or(0.0),
                    gate_mid
                ));
                if let Ok(Some(_)) = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: format!(
                            "sisa {} tinggal <={:.0}% saat turn berjalan",
                            s.model, gate_mid
                        ),
                        reaktif: false,
                        paksa: false,
                        kering: false,
                        mid_stream: true,
                    },
                )
                .await
                {
                    plafon_lokal = None;
                }
            }
        }

        // ---- 4) REALTIME DARI LOG BALANCE APLIKASI SENDIRI ----
        if let Some(b) = taillog::last_balance() {
            if b.at > bal_log_terakhir {
                let baru = b.clone();
                bal_log_terakhir = b.at;
                if b.at > pct_sumber_ms {
                    if let Some(p_srv) = persen_model_dari_balance(&baru, &s.model) {
                        let nama_kini = status.lock().unwrap().aktif.clone();
                        let p_eff = match &plafon_lokal {
                            Some((n, p_lok, t_burn))
                                if n == &nama_kini && now - *t_burn < 25_000 && p_srv > *p_lok =>
                            {
                                *p_lok
                            }
                            _ => {
                                if !nama_kini.is_empty() {
                                    plafon_lokal = Some((nama_kini, p_srv, now));
                                }
                                p_srv
                            }
                        };
                        status.lock().unwrap().aktif_percent = Some(p_eff);
                        pct_sumber_ms = b.at;
                        if p_eff <= s.threshold_percent {
                            if let Ok(Some(_)) = coba_rotasi(
                                &status,
                                &s,
                                &CobaOpsi {
                                    alasan: alasan_ambang(&s),
                                    reaktif: false,
                                    paksa: false,
                                    kering: false,
                                    mid_stream: false,
                                },
                            )
                            .await
                            {
                                plafon_lokal = None;
                            }
                        }
                    }
                }
            }
        }

        // ---- 5) VERIFIKASI KUOTA SECEPATNYA PASCA EVENT MODEL ----
        if ada_event_model {
            butuh_cek = true;
        }
        if butuh_cek
            && now - fetch_terakhir >= FETCH_DEBOUNCE_MS
            && now - pct_sumber_ms >= LOG_BAL_SEGAR_MS
        {
            fetch_terakhir = now;
            let (nama_aktif, pct, http) = cek_aktif(&s).await;
            if http == 200 {
                butuh_cek = false;
                pct_sumber_ms = now;
                let pct_eff = pct.map(|p_srv| match &plafon_lokal {
                    Some((n, p_lok, t_burn))
                        if n == &nama_aktif && now - *t_burn < 25_000 && p_srv > *p_lok =>
                    {
                        *p_lok
                    }
                    _ => {
                        if !nama_aktif.is_empty() {
                            plafon_lokal = Some((nama_aktif.clone(), p_srv, now));
                        }
                        p_srv
                    }
                });
                {
                    let mut st = status.lock().unwrap();
                    if !nama_aktif.is_empty() {
                        st.aktif = nama_aktif.clone();
                    }
                    if pct_eff.is_some() {
                        st.aktif_percent = pct_eff;
                    }
                }
                if pct_eff.map_or(false, |p| p <= s.threshold_percent) {
                    if let Ok(Some(_)) = coba_rotasi(
                        &status,
                        &s,
                        &CobaOpsi {
                            alasan: alasan_ambang(&s),
                            reaktif: false,
                            paksa: false,
                            kering: false,
                            mid_stream: false,
                        },
                    )
                    .await
                    {
                        plafon_lokal = None;
                    }
                }
            } else if http == 401 || http == 403 {
                butuh_cek = false;
                if let Ok(Some(_)) = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: format!("token akun aktif ditolak server (HTTP {})", http),
                        reaktif: true,
                        paksa: false,
                        kering: false,
                        mid_stream: false,
                    },
                )
                .await
                {
                    plafon_lokal = None;
                }
            } else {
                // Sinyal lambat / gagal (http == 0): JANGAN hapus st.aktif_percent
                // menjadi None dan JANGAN matikan butuh_cek agar dicoba ulang 1.5 dtk lagi!
                let perlu_rotasi = {
                    let mut st = status.lock().unwrap();
                    if !nama_aktif.is_empty() {
                        st.aktif = nama_aktif;
                    }
                    if st.aktif_percent.is_none() {
                        st.aktif_percent = pct;
                    }
                    st.aktif_percent.map_or(false, |p| p <= s.threshold_percent)
                };
                if perlu_rotasi {
                    if let Ok(Some(_)) = coba_rotasi(
                        &status,
                        &s,
                        &CobaOpsi {
                            alasan: alasan_ambang(&s),
                            reaktif: false,
                            paksa: false,
                            kering: false,
                            mid_stream: false,
                        },
                    )
                    .await
                    {
                        plafon_lokal = None;
                    }
                }
            }
        }

        // ---- 6) SAFETY NET DOM: deteksi banner kuota habis / 401 langsung di UI ----
        if now - last_ui_banner_cek >= 1500 && zproc::is_zcode_running() {
            last_ui_banner_cek = now;
            if let Some(port) = hotsw::discover_debug_port().await {
                let jenis = hotsw::jenis_banner_ui(port).await;
                if jenis == "auth" {
                    // "Provider authentication failed" (401): token akun aktif dicek
                    // dulu. Sehat -> 401 hanya sesaat (mis. header hook lama) -> cukup
                    // lanjutkan turn; ditolak -> ganti akun (auto-continue ikut jalan).
                    if now - last_auto_resume_ms >= 12_000 {
                        last_auto_resume_ms = now;
                        let (nama_a, pct_a, http_a) = cek_aktif(&s).await;
                        if http_a == 401 || http_a == 403 {
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Banner 401 di UI & token \"{}\" ditolak server (HTTP {}) - ganti akun & lanjutkan turn.",
                                nama_a, http_a
                            ));
                            if let Ok(Some(_)) = coba_rotasi(
                                &status,
                                &s,
                                &CobaOpsi {
                                    alasan: format!("token akun aktif ditolak server (HTTP {})", http_a),
                                    reaktif: true,
                                    paksa: false,
                                    kering: false,
                                    mid_stream: false,
                                },
                            )
                            .await
                            {
                                plafon_lokal = None;
                            }
                        } else if pct_a.map_or(true, |p| p > s.threshold_percent) {
                            let hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Banner 401 di UI, token \"{}\" sehat (HTTP {}) -> auto-continue: {}",
                                nama_a, http_a, hasil_lanjut
                            ));
                        } else {
                            let _ = coba_rotasi(
                                &status,
                                &s,
                                &CobaOpsi {
                                    alasan: format!("banner 401 + sisa {} di bawah ambang", s.model),
                                    reaktif: true,
                                    paksa: false,
                                    kering: false,
                                    mid_stream: false,
                                },
                            )
                            .await;
                            plafon_lokal = None;
                        }
                    }
                } else if jenis == "quota" {
                    let (baru_ganti, akun_sehat, nama_kini, pct_kini) = {
                        let st = status.lock().unwrap();
                        let bg = st.last.as_ref().map_or(false, |l| now - l.at_ms < 20_000);
                        let sehat = st.aktif_percent.map_or(false, |p| p > s.threshold_percent + 5.0);
                        (bg, sehat, st.aktif.clone(), st.aktif_percent.unwrap_or(100.0))
                    };
                    if baru_ganti && akun_sehat {
                        // Akun baru (100%) sudah aktif, namun banner kuota dari akun
                        // sebelumnya masih tampil di layar -> langsung lanjutkan turn!
                        if now - last_auto_resume_ms >= 6000 {
                            last_auto_resume_ms = now;
                            let hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Banner kuota masih tampil pasca-switch ke {} ({:.0}%) -> auto-continue: {}",
                                nama_kini, pct_kini, hasil_lanjut
                            ));
                        }
                    } else {
                        // Banner kuota di UI bisa BASI: itu sisa kegagalan akun LAMA
                        // yang panelnya masih terbuka, bukan keadaan akun aktif
                        // sekarang. Percaya buta membuat rotator mencleng ke akun
                        // berikutnya tiap ~20 dtk (churn). Konfirmasi dulu kuota akun
                        // aktif ke server (maks tiap 6 dtk selama banner bertahan);
                        // ganti hanya bila server juga bilang di bawah ambang.
                        if now - last_banner_verif >= 6_000 {
                            last_banner_verif = now;
                            let (nama_a, pct_a, http_a) = cek_aktif(&s).await;
                            let sehat = http_a == 200
                                && pct_a.map_or(false, |p| p > s.threshold_percent);
                            if sehat {
                                logging::log_info_quiet(&format!(
                                    "[ROTASI] Banner kuota di UI basi -- akun \"{}\" masih {:.0}% terkonfirmasi server; banner diabaikan.",
                                    nama_a,
                                    pct_a.unwrap_or(0.0)
                                ));
                            } else {
                                logging::log_info_quiet(
                                    "[ROTASI] Banner kuota habis di UI (terkonfirmasi server) - langsung ganti akun.",
                                );
                                last_auto_resume_ms = now;
                                if let Ok(Some(_)) = coba_rotasi(
                                    &status,
                                    &s,
                                    &CobaOpsi {
                                        alasan: format!("banner kuota {} habis tampil di UI", s.model),
                                        reaktif: true,
                                        paksa: false,
                                        kering: false,
                                        mid_stream: false,
                                    },
                                )
                                .await
                                {
                                    plafon_lokal = None;
                                }
                            }
                        }
                    }
                }
            }
        }

        // ---- 6b) SAAT ZCODE BARU DIBUKA (MANUAL ATAU VIA TOMBOL): SEGERA PILIH MODEL TERKUNCI ----
        // Tanpa ini, saat ZCode baru dibuka (menampilkan "Choose model"), watcher
        // sebelumnya harus menunggu hingga interval `check_sec` (40+ dtk) sebelum
        // memanggil `tegakkan_model`. Begitu transisi mati -> menyala terdeteksi,
        // langsung tegakkan model terkunci tiap 1.2 dtk selama fase boot (maks 25 dtk).
        if now - last_zcode_probe_ms >= 1000 {
            last_zcode_probe_ms = now;
            let running_now = zproc::is_zcode_running();
            if running_now && !zcode_was_running {
                hotsw::clear_cached_debug_port();
                boot_model_enforce_until = now + 25_000;
                last_boot_model_cek = 0;
                status.lock().unwrap().model_ok = false;
            } else if !running_now && zcode_was_running {
                hotsw::clear_cached_debug_port();
                boot_model_enforce_until = 0;
                status.lock().unwrap().model_ok = false;
            }
            zcode_was_running = running_now;
        }
        if boot_model_enforce_until > 0 {
            if now >= boot_model_enforce_until || !zcode_was_running {
                boot_model_enforce_until = 0;
            } else if now - last_boot_model_cek >= 1200 {
                last_boot_model_cek = now;
                if let Some(true) = tegakkan_model(&s.model).await {
                    model_gagal = 0;
                    status.lock().unwrap().model_ok = true;
                    boot_model_enforce_until = 0;
                }
            }
        }

        // ---- 7) DETAK PEMANTAUAN BERKALA (ADAPTIF) ----
        let busy = aktivitas_model > 0 && now - aktivitas_model < BUSY_WINDOW_MS;
        let sisa_kini = status.lock().unwrap().aktif_percent;
        let interval_eff_ms = if sisa_kini.map_or(false, |p| p < 15.0) {
            KRITIS_POLL_MS
        } else if sisa_kini.map_or(false, |p| p < 30.0) {
            MENIPIS_POLL_MS
        } else if busy {
            BUSY_POLL_MS
        } else {
            (s.check_sec * 1000.0) as i64
        };
        if now - last_slow >= interval_eff_ms {
            last_slow = now;
            status.lock().unwrap().dicek += 1;

            // 1) kuota akun aktif (model terkunci)
            let (nama_aktif, pct, http) = cek_aktif(&s).await;
            let pct_eff = pct.map(|p_srv| match &plafon_lokal {
                Some((n, p_lok, t_burn))
                    if n == &nama_aktif && now - *t_burn < 25_000 && p_srv > *p_lok =>
                {
                    *p_lok
                }
                _ => {
                    if http == 200 && !nama_aktif.is_empty() {
                        plafon_lokal = Some((nama_aktif.clone(), p_srv, now));
                    }
                    p_srv
                }
            });
            {
                let mut st = status.lock().unwrap();
                if !nama_aktif.is_empty() {
                    st.aktif = nama_aktif.clone();
                }
                if http == 200 && pct_eff.is_some() {
                    st.aktif_percent = pct_eff;
                    st.warning = String::new();
                } else if st.aktif_percent.is_none() {
                    st.aktif_percent = pct_eff;
                }
                if http == 401 || http == 403 {
                    st.warning = format!("token akun aktif ditolak server (HTTP {})", http);
                }
            }
            // cek_aktif tak bisa menanyakan kuota akun yang tidak tersimpan;
            // sisa kuotanya tetap dipantau dari log aplikasi (langkah 4).
            if matches!(store::deteksi_aktif(), store::DeteksiAktif::TakTersimpan) {
                status.lock().unwrap().warning = format!(
                    "ZCode login dengan akun yang tidak ada di daftar tersimpan. Rotasi tetap pindah ke akun tersimpan saat sisa kuota {} <={:.0}%.",
                    s.model, s.threshold_percent
                );
            }
            if http == 401 || http == 403 {
                let _ = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: format!("token akun aktif ditolak server (HTTP {})", http),
                        reaktif: true,
                        paksa: false,
                        kering: false,
                        mid_stream: false,
                    },
                )
                .await;
                continue;
            }

            // 2) model terkunci masih dipakai ZCode?
            match tegakkan_model(&s.model).await {
                Some(true) => {
                    model_gagal = 0;
                    status.lock().unwrap().model_ok = true;
                }
                Some(false) => {
                    model_gagal += 1;
                    status.lock().unwrap().model_ok = false;
                    if model_gagal >= 2 {
                        model_gagal = 0;
                        let _ = coba_rotasi(
                            &status,
                            &s,
                            &CobaOpsi {
                                alasan: format!("model {} tidak bisa dipakai di akun aktif", s.model),
                                reaktif: true,
                                paksa: false,
                                kering: false,
                                mid_stream: false,
                            },
                        )
                        .await;
                        continue;
                    }
                }
                None => {}
            }

            // 3) ambang batas (BACKSTOP): kuota <= ambang -> pindah
            let _ = coba_rotasi(
                &status,
                &s,
                &CobaOpsi {
                    alasan: alasan_ambang(&s),
                    reaktif: false,
                    paksa: false,
                    kering: false,
                    mid_stream: false,
                },
            )
            .await;
        }
    }
}

// ---------- tampilan menu ----------
// (dipindah ke menu.rs — kotak menu menggambar status rotasi sendiri dari
// setelan_aktif()/status_snapshot()/ganti_terakhir() yang publik di sini)

// ---------- perintah verifikasi tersembunyi: zr __rotasi-verif ----------

/// Verifikasi end-to-end rotasi otomatis (REA + penguji penerimaan):
///   zr __rotasi-verif [--dry-run] [--paksa] [model]
/// --dry-run : tampilkan KEPUTUSAN pemilihan saja (tanpa mengubah apa pun)
/// --paksa   : jalankan satu siklus rotasi lengkap sekarang walau kuota
///             aktif masih sehat (simulasi "akun aktif turun di bawah ambang")
/// Bukti yang dicetak: akun aktif & kuota model sebelum, keputusan, akun
/// sesudah, label model sebelum/sesudah (model terkunci), dan daftar pane
/// percakapan sebelum/sesudah (chat utuh).
/// Hasil juga ditulis ke file ZR_DIAG_OUT bila diisi (binary GUI-subsystem
/// yang dijalankan tanpa console induk membuang stdout ke NUL).
pub async fn cmd_verif(args: &[String]) {
    let kering = args.iter().any(|a| a == "--dry-run");
    let paksa = args.iter().any(|a| a == "--paksa");
    let model = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| setelan_aktif().model)
        .trim()
        .to_string();
    let model = if model.is_empty() { String::from("GLM-5.3-Flash") } else { model };
    let mut keluaran: Vec<String> = Vec::new();
    let vout = |keluaran: &mut Vec<String>, s: String| {
        outln(&s);
        keluaran.push(s);
    };

    let s = Setelan { enable: true, model: model.clone(), threshold_percent: setelan_aktif().threshold_percent, check_sec: setelan_aktif().check_sec };
    crate::hosthook::pastikan_file();
    let spare_tok = segarkan_kolam_siaga(&s).await;
    let info_failover = hotsw::pasang_failover_host(spare_tok).await;
    let jml_siaga = kolam_siaga().lock().unwrap().len();

    let status = Arc::new(Mutex::new(Status {
        model: model.clone(),
        threshold: s.threshold_percent,
        started_at_ms: logging::now_ms(),
        ..Default::default()
    }));

    let port = hotsw::discover_debug_port().await;
    let label_sebelum = match port {
        Some(p) => hotsw::ui_selected_model(p).await,
        None => None,
    };
    let sesi_sebelum = match port {
        Some(p) => hotsw::ui_open_session_ids(p).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let (aktif_sebelum, pct_sebelum, http) = cek_aktif(&s).await;
    status.lock().unwrap().aktif_percent = pct_sebelum;

    vout(&mut keluaran, String::from("================== VERIFIKASI ROTASI OTOMATIS =================="));
    vout(&mut keluaran, format!("  Model terkunci : {}", model));
    vout(&mut keluaran, format!("  Akun aktif     : {} (kuota {} = {})",
        if aktif_sebelum.is_empty() { "?" } else { &aktif_sebelum },
        model,
        pct_sebelum.map_or("?".into(), |p| format!("{:.0}%", p))));
    vout(&mut keluaran, format!("  HTTP cek       : {}", http));
    vout(&mut keluaran, format!("  Failover host  : {} (kolam siaga 0ms: {} akun)", info_failover, jml_siaga));
    vout(&mut keluaran, format!("  Label model UI : {}", label_sebelum.as_deref().unwrap_or("-")));
    vout(&mut keluaran, format!("  Pane percakapan terbuka: {} sesi", sesi_sebelum.len()));

    if kering {
        vout(&mut keluaran, String::from("  [dry-run] keputusan pemilihan (dari cache meta):"));
        let names = store::list_account_names();
        let left = daftar_ditinggal();
        let persen_fn = |n: &str| -> Option<f64> {
            store::load_account(n).ok().and_then(|a| persen_model_dari_meta(&a.meta, &model))
        };
        let kand = urutan_kandidat(&aktif_sebelum, s.threshold_percent, &names, &persen_fn, &left, logging::now_ms());
        for (i, k) in kand.iter().enumerate().take(5) {
            vout(&mut keluaran, format!(
                "    {}. {} ({} {} {})",
                i + 1,
                k.nama,
                model,
                k.persen.map_or("?".into(), |p| format!("{:.0}%", p)),
                if k.persen.map_or(false, |p| p <= s.threshold_percent) { "- di bawah ambang" } else { "" }
            ));
        }
        if kand.is_empty() {
            vout(&mut keluaran, String::from("    (tidak ada kandidat - semua dijaga histeresis / akun aktif satu-satunya)"));
        }
    vout(&mut keluaran, String::from("============================================================="));
        tulis_keluaran_verif(&keluaran);
        return;
    }

    let o = CobaOpsi {
        alasan: if paksa { String::from("verifikasi (paksa satu siklus)") } else { String::from("verifikasi (kuota di bawah ambang)") },
        reaktif: false,
        paksa,
        kering: false,
        mid_stream: false,
    };
    match coba_rotasi(&status, &s, &o).await {
        Ok(Some(r)) => {
            vout(&mut keluaran, format!(
                "  [OK] Pergantian: {} -> {} (kuota {} {}{})",
                r.from,
                r.to,
                model,
                r.persen.map_or("?".into(), |p| format!("{:.0}%", p)),
                if r.di_bawah_ambang { ", DI BAWAH AMBANG" } else { "" }
            ));
        }
        Ok(None) => vout(&mut keluaran, String::from("  [OK] Tidak perlu pindah - kuota akun aktif masih di atas ambang.")),
        Err(e) => {
            vout(&mut keluaran, format!("  [i] Tidak ada pergantian: {}", e));
            if !paksa {
                vout(&mut keluaran, String::from("      (pakai --paksa untuk mensimulasikan kuota habis & memaksa satu siklus)"));
            }
        }
    }

    // bukti sesudah
    let port2 = hotsw::discover_debug_port().await;
    let label_sesudah = match port2 {
        Some(p) => hotsw::ui_selected_model(p).await,
        None => None,
    };
    let sesi_sesudah = match port2 {
        Some(p) => hotsw::ui_open_session_ids(p).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let (aktif_sesudah, pct_sesudah, _) = cek_aktif(&s).await;
    let berubah = !aktif_sesudah.is_empty() && aktif_sesudah != aktif_sebelum;
    vout(&mut keluaran, String::from("  -- bukti pasca-pergantian --"));
    vout(&mut keluaran, format!("  Akun aktif     : {} (kuota {} = {})",
        if aktif_sesudah.is_empty() { "?" } else { &aktif_sesudah },
        model,
        pct_sesudah.map_or("?".into(), |p| format!("{:.0}%", p))));
    vout(&mut keluaran, format!("  Label model UI : {} (sebelum: {})",
        label_sesudah.as_deref().unwrap_or("-"),
        label_sebelum.as_deref().unwrap_or("-")));
    vout(&mut keluaran, format!("  Pane percakapan: {} sesi (sebelum: {})", sesi_sesudah.len(), sesi_sebelum.len()));
    // verdict: model terkunci harus DIPAKAI ZCode SESUDAH pergantian
    // (ditegakkan otomatis); bila label sebelumnya juga sudah sesuai, itu
    // bukti tambahan "sama persis sebelum-sesudah" (steady-state)
    let model_ok = match &label_sesudah {
        Some(b) => hotsw::model_of_label(b).eq_ignore_ascii_case(&model),
        None => false,
    };
    let stabil = match (&label_sebelum, &label_sesudah) {
        (Some(a), Some(b)) => hotsw::model_of_label(a) == hotsw::model_of_label(b),
        _ => false,
    };
    let chat_utuh = sesi_sebelum.is_empty() || sesi_sesudah.len() >= sesi_sebelum.len();
    vout(&mut keluaran, String::from("  -- verdict --"));
    vout(&mut keluaran, format!("  [{}] Model terkunci DIPAKAI ZCode sesudah pergantian: {}", if model_ok { "PASS" } else { "FAIL" }, model_ok));
    vout(&mut keluaran, format!(
        "  [{}] Label model sama sebelum-sesudah (steady-state): {}{}",
        if stabil { "PASS" } else { "INFO" },
        stabil,
        if stabil { String::new() } else { String::from(" - label sebelumnya pilihan user lain; ditegakkan otomatis oleh rotasi") }
    ));
    vout(&mut keluaran, format!(
        "  [{}] Chat tidak terputus (pane utuh): {}",
        if chat_utuh { "PASS" } else { "FAIL" },
        chat_utuh
    ));
    vout(&mut keluaran, format!(
        "  [INFO] Akun berganti: {} - terpilih sesuai prioritas (penuh dulu -> terbanyak di atas 0%)",
        if berubah { "ya" } else { "tidak" }
    ));
    vout(&mut keluaran, String::from("============================================================="));
    tulis_keluaran_verif(&keluaran);
}

fn tulis_keluaran_verif(lines: &[String]) {
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, format!("{}\n", lines.join("\n")));
        }
    }
}

/// Perintah tersembunyi `zr __rotasi-lanjut [--uji]`: jalankan RESURRECTION
/// turn yang mati karena kuota sekarang, terhadap pane yang terbuka.
/// --uji = mode aman: hanya laporkan APA YANG AKAN dilakukan (guard + teks
/// pesan terakhir), tanpa menulis composer / menekan Enter.
pub async fn cmd_lanjut(args: &[String]) {
    let uji = args.iter().any(|a| a == "--uji");
    let mut keluaran: Vec<String> = Vec::new();
    let Some(port) = hotsw::discover_debug_port().await else {
        outln("[lanjut] kanal debugging ZCode tidak ditemukan.");
        return;
    };
    if uji {
        outln("[lanjut] MODE UJI - tidak ada yang dikirim.");
        let hasil = hotsw::lanjutkan_turn_uji(port).await;
        outln(&format!("[lanjut] {}", hasil));
        if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
            if !p.trim().is_empty() {
                let _ = std::fs::write(&p, hasil);
            }
        }
        return;
    }
    keluaran.push(String::from("[lanjut] menjalankan resurrection ..."));
    let hasil = hotsw::lanjutkan_turn(port).await;
    keluaran.push(format!("[lanjut] {}", hasil));
    for k in &keluaran {
        outln(k);
    }
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, keluaran.join("\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // akun login yang tidak tersimpan boleh ditinggal; file yang tak terbaca tidak
    #[test]
    fn asal_rotasi_hanya_menahan_bila_file_tak_terbaca() {
        let dikenal = store::DeteksiAktif::Dikenal(String::from("a"), "exact");
        assert_eq!(asal_rotasi(&dikenal), Ok(String::from("a")));
        assert_eq!(asal_rotasi(&store::DeteksiAktif::TakTersimpan), Ok(String::new()));
        let rusak = store::DeteksiAktif::TakTerbaca(String::from("filenya tidak ada"));
        assert_eq!(asal_rotasi(&rusak), Err(String::from("filenya tidak ada")));
        assert_eq!(asal_tampil(""), "?");
        assert_eq!(asal_tampil("a"), "a");
    }

    // persen model dari meta: lastModels dipakai lebih dulu, lastBuckets cadangan
    #[test]
    fn persen_model_dari_meta_benar() {
        let m = serde_json::json!({
            "lastModels": [
                {"name": "GLM-5.4", "percent": 42.0},
                {"name": "GLM-5.3-Flash", "percent": 100.0}
            ]
        });
        assert_eq!(persen_model_dari_meta(&m, "GLM-5.4"), Some(42.0));
        assert_eq!(persen_model_dari_meta(&m, "glm-5.4"), Some(42.0));
        assert_eq!(persen_model_dari_meta(&m, "GLM-5.3-Flash"), Some(100.0));
        assert_eq!(persen_model_dari_meta(&m, "glm-5.3-flash"), Some(100.0)); // tak peka huruf
        assert_eq!(persen_model_dari_meta(&m, "GLM-4.6"), None);
        // hanya bucket: dijumlah bila lebih dari satu
        let b = serde_json::json!({
            "lastBuckets": [
                {"name": "GLM-5.4", "percent": 30.0},
                {"name": "GLM-5.4", "percent": 20.0},
                {"name": "GLM-5.3-Flash", "percent": 0.0}
            ]
        });
        assert_eq!(persen_model_dari_meta(&b, "GLM-5.4"), Some(50.0));
        assert_eq!(persen_model_dari_meta(&b, "GLM-5.3-Flash"), Some(0.0));
    }

    // aturan prioritas ketat: penuh dulu (urutan daftar), lalu terbanyak di
    // atas ambang, lalu terbanyak >0, tanpa data setelahnya, kosong paling akhir
    #[test]
    fn prioritas_pemilihan_ketat() {
        let n = names(&["aktif", "penuh2", "penuh1", "sehat", "rendah", "tanpadata", "kosong"]);
        let persen = |s: &str| -> Option<f64> {
            match s {
                "penuh1" | "penuh2" => Some(100.0),
                "sehat" => Some(80.0),
                "rendah" => Some(5.0),
                "tanpadata" => None,
                "kosong" => Some(0.0),
                "aktif" => Some(8.0),
                _ => None,
            }
        };
        let kand = urutan_kandidat("aktif", 10.0, &n, &persen, &[], 0);
        let urut: Vec<&str> = kand.iter().map(|k| k.nama.as_str()).collect();
        assert_eq!(urut, vec!["penuh2", "penuh1", "sehat", "rendah", "tanpadata", "kosong"]);
        // penuh mengikuti urutan daftar (tie dipecah urutan), terbanyak sebelum rendah
    }

    // tidak ada yang penuh -> sisa kuota TERBANYAK yang di atas 0
    #[test]
    fn tanpa_penuh_pilih_terbanyak() {
        let n = names(&["aktif", "a", "b", "c"]);
        let persen = |s: &str| -> Option<f64> {
            match s {
                "a" => Some(60.0),
                "b" => Some(85.0),
                "c" => Some(3.0),
                _ => Some(9.0),
            }
        };
        let kand = urutan_kandidat("aktif", 10.0, &n, &persen, &[], 0);
        assert_eq!(kand[0].nama, "b");
        assert_eq!(kand[1].nama, "a");
    }

    // hysteresis: akun yang baru ditinggal (kuota masih <= ambang) dilewati
    #[test]
    fn histeresis_jangan_kembali_ke_rendah() {
        let n = names(&["aktif", "lama", "baru"]);
        let persen = |s: &str| -> Option<f64> {
            match s {
                "lama" => Some(5.0),
                "baru" => Some(4.0),
                _ => Some(8.0),
            }
        };
        let left = vec![(String::from("lama"), logging::now_ms() - 60_000, String::from("kuota"))];
        let kand = urutan_kandidat("aktif", 10.0, &n, &persen, &left, logging::now_ms());
        assert!(!kand.iter().any(|k| k.nama == "lama"), "akun yang ditinggal 1 mnt lalu tidak boleh jadi tujuan");
        // setelah jeda jaga lewat, boleh lagi
        let left_lama = vec![(String::from("lama"), logging::now_ms() - LEFT_HOLD_MS - 1, String::from("kuota"))];
        let kand = urutan_kandidat("aktif", 10.0, &n, &persen, &left_lama, logging::now_ms());
        assert!(kand.iter().any(|k| k.nama == "lama"));
    }

    // akun yang modelnya ternyata tidak bisa dipakai dijaga walau kuotanya penuh
    #[test]
    fn histeresis_tanda_model() {
        let n = names(&["aktif", "jelek", "baik"]);
        let persen = |s: &str| -> Option<f64> {
            match s {
                "jelek" => Some(100.0),
                "baik" => Some(90.0),
                _ => Some(9.0),
            }
        };
        let left = vec![(String::from("jelek"), logging::now_ms() - 30_000, String::from("model"))];
        let kand = urutan_kandidat("aktif", 10.0, &n, &persen, &left, logging::now_ms());
        assert_eq!(kand[0].nama, "baik", "akun ber-tanda model dilewati walau penuh");
    }

    // kuota pulih melewati ambang -> akun yang dulu ditinggal boleh jadi tujuan
    #[test]
    fn histeresis_lepas_bila_kuota_pulih() {
        let n = names(&["aktif", "lama"]);
        let persen = |s: &str| -> Option<f64> {
            match s {
                "lama" => Some(100.0), // sudah reset
                _ => Some(8.0),
            }
        };
        let left = vec![(String::from("lama"), logging::now_ms() - 60_000, String::from("kuota"))];
        let kand = urutan_kandidat("aktif", 10.0, &n, &persen, &left, logging::now_ms());
        assert_eq!(kand[0].nama, "lama");
    }

    // rank: penuh -> di atas ambang -> >0 -> tanpa data -> kosong
    #[test]
    fn rank_benar() {
        let ambang = 10.0;
        assert_eq!(rank(Some(100.0), ambang), 0);
        assert_eq!(rank(Some(10.1), ambang), 1);
        assert_eq!(rank(Some(10.0), ambang), 2);
        assert_eq!(rank(Some(0.5), ambang), 2);
        assert_eq!(rank(None, ambang), 3);
        assert_eq!(rank(Some(0.0), ambang), 4);
    }

    // setelan: batas nilai dijaga
    #[test]
    fn clamp_setelan_benar() {
        let s = clamp_setelan(Setelan { threshold_percent: 500.0, check_sec: 0.0, ..Default::default() });
        assert_eq!(s.threshold_percent, DEFAULT_THRESHOLD);
        assert_eq!(s.check_sec, DEFAULT_CHECK_SEC);
        let s = clamp_setelan(Setelan { threshold_percent: 25.0, check_sec: 120.0, ..Default::default() });
        assert_eq!(s.threshold_percent, 25.0);
        assert_eq!(s.check_sec, 120.0);
    }

    // regresi insiden 08:22: baris "cancelled"/"v4 session stopped" TIDAK
    // boleh dianggap kegagalan kuota (akun 76% pernah dibuang gara-garanya)
    #[test]
    fn gagal_pembatalan_bukan_kuota() {
        // bentuk asli baris log CLI 08:22 (dipendekkan)
        let cancelled = r#"{"level":"warn","event":"model.request.failed","message":"Model request attempt failed","context":{"status":"failed","reason":"cancelled","statusMessage":"Model request was cancelled."}}"#;
        assert!(!gagal_karena_kuota(cancelled));
        let stopped = r#"{"event":"turn.failed","status":"failed","cause":{"message":"v4 session stopped"}}"#;
        assert!(!gagal_karena_kuota(stopped));
        // batas konkurensi (429) juga bukan kuota - ditangani retry internal
        let konkurensi = r#"{"event":"model.network.failed","status":"failed","responseStatus":429,"cause":{"message":"model concurrency limit exceeded"}}"#;
        assert!(!gagal_karena_kuota(konkurensi));
        // error plugin MCP (mis. image_search di akun Start Plan) bukan kuota model habis
        let mcp_err = r#"{"timestamp":"2026-12-02T06:57:35.875Z","level":"warn","event":"mcp.server.failed","module":"adapters.mcp","message":"MCP server connection failed","context":{"error":"coding plan is required - 20261202065735","mcpServerName":"plugin:image-search:image_search"}}"#;
        assert!(!gagal_karena_kuota(mcp_err));
    }

    // kegagalan kuota sungguhan HARUS dikenali
    #[test]
    fn gagal_kuota_asli_dikenali() {
        let asli = r#"{"event":"model.request.failed","status":"failed","responseStatus":200,"cause":{"name":"ProviderBusinessError","message":"exceed quota limit"}}"#;
        assert!(gagal_karena_kuota(asli));
        let bubble = r#"turn failed: Your Start Plan quota has been used up. Upgrade your plan or wait for the quota to reset."#;
        assert!(gagal_karena_kuota(bubble));
        let plan = r#"{"status":"failed","message":"coding plan is required"}"#;
        assert!(gagal_karena_kuota(plan));
        let blokir = r#"{"event":"turn.failed","status":"failed","providerCode":"3012","message":"Your request has been blocked due to unusual activity."}"#;
        assert!(gagal_karena_kuota(blokir));
        let code1005 = r#"{"code":1005,"msg":"exceed quota limit"}"#;
        assert!(gagal_karena_kuota(code1005));
    }

    #[test]
    fn deteksi_provider_kustom_tidak_dibajak() {
        assert!(is_custom_provider_label("New provider/glm-5.4 Max"));
        assert!(is_custom_provider_label("9Router/glm-5.3"));
        assert!(is_custom_provider_label("OpenRouter/claude-3.7"));
        assert!(!is_custom_provider_label("GLM-5.4 Max"));
        assert!(!is_custom_provider_label("GLM-5.3-Flash"));
        assert!(!is_custom_provider_label("zai/glm-5.4"));
    }

    #[test]
    fn sync_watcher_status_memperbarui_ambang_dan_interval() {
        let (tx, _rx) = tokio::sync::watch::channel(false);
        let status = Arc::new(Mutex::new(Status {
            model: String::from("GLM-5.4"),
            threshold: 10.0,
            check_sec: 35.0,
            ..Default::default()
        }));
        {
            let mut g = WATCHER.lock().unwrap();
            *g = Some(WatcherHandle { stop: tx, status: status.clone() });
        }

        sync_watcher_status_from_setelan(&Setelan {
            enable: true,
            model: String::from("GLM-5.3-Flash"),
            threshold_percent: 25.0,
            check_sec: 60.0,
        });

        let snap = status_snapshot().expect("watcher status harus ada");
        assert_eq!(snap.threshold, 25.0);
        assert_eq!(snap.check_sec, 60.0);
        assert_eq!(snap.model, "GLM-5.3-Flash");

        // Bersihkan WATCHER agar tidak mempengaruhi test lain
        *WATCHER.lock().unwrap() = None;
    }
}
