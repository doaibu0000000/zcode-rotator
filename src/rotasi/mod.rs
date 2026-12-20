// rotasi/mod.rs — Setelan, status runtime & riwayat rotasi akun otomatis
mod policy;
mod standby;
mod verif;
mod watcher;

#[allow(unused_imports)]
pub use policy::{persen_model_dari_meta, urutan_kandidat, Kandidat};
pub(crate) use policy::is_custom_provider_label;
pub use verif::{cmd_lanjut, cmd_verif};
pub use watcher::{hentikan_watcher, matikan, start};
#[cfg(test)]
use policy::{asal_rotasi, asal_tampil, gagal_karena_kuota, rank};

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
