// store.rs — store akun, meta, state, backup, login-lock (port dari zcode-rotator.js)
use crate::cfg;
use crate::crypt;
use crate::logging;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime};

#[derive(Debug, Clone)]
pub struct AppError {
    pub msg: String,
    pub dup: bool,
}

impl AppError {
    pub fn new(msg: impl Into<String>) -> Self {
        AppError { msg: msg.into(), dup: false }
    }
    pub fn dup(msg: impl Into<String>) -> Self {
        AppError { msg: msg.into(), dup: true }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.msg)
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::new(e.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError::new(e.to_string())
    }
}

pub type AResult<T> = Result<T, AppError>;

#[derive(Clone)]
pub struct Account {
    pub name: String,
    pub raw: String,
    pub cred_obj: Map<String, Value>,
    pub meta: Value,
}

#[derive(Clone)]
pub struct Identity {
    pub info: Value,
    pub fingerprint: String,
}

#[derive(Clone)]
struct CachedAccountEntry {
    cred_mtime: Option<SystemTime>,
    meta_mtime: Option<SystemTime>,
    verified_at: Instant,
    acc: Account,
}

fn account_cache() -> &'static Mutex<HashMap<String, CachedAccountEntry>> {
    static C: OnceLock<Mutex<HashMap<String, CachedAccountEntry>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn identity_cache() -> &'static Mutex<HashMap<String, Identity>> {
    static I: OnceLock<Mutex<HashMap<String, Identity>>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(HashMap::new()))
}

fn meta_only_cache() -> &'static Mutex<HashMap<String, Value>> {
    static M: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn list_names_cache() -> &'static Mutex<Option<(Instant, Option<SystemTime>, Vec<String>)>> {
    static L: OnceLock<Mutex<Option<(Instant, Option<SystemTime>, Vec<String>)>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(None))
}

fn invalidate_list_names_cache() {
    *list_names_cache().lock().unwrap() = None;
}

fn file_mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

pub fn invalidate_account_cache(name: &str) {
    account_cache().lock().unwrap().remove(name);
    meta_only_cache().lock().unwrap().remove(name);
    invalidate_list_names_cache();
}

pub fn account_dir(name: &str) -> PathBuf {
    cfg::accounts_dir().join(name)
}

pub fn list_account_names() -> Vec<String> {
    logging::ensure_dirs();
    let acc_dir = cfg::accounts_dir();
    let dir_mtime = file_mtime(&acc_dir);
    {
        let cache = list_names_cache().lock().unwrap();
        if let Some((at, cm, ref names)) = *cache {
            if at.elapsed().as_millis() < 3000 && cm.is_some() && cm == dir_mtime {
                return names.clone();
            }
        }
    }
    let mut entries: Vec<(String, i64, Option<f64>, bool)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&acc_dir) {
        for e in rd.flatten() {
            if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let cached_meta = {
                let cache = account_cache().lock().unwrap();
                cache.get(&name).map(|c| c.acc.meta.clone())
            }
            .or_else(|| meta_only_cache().lock().unwrap().get(&name).cloned());
            let cred_path = p.join("credentials.json");
            if cached_meta.is_none() && !cred_path.exists() {
                continue;
            }
            // capturedAt dipakai sebagai tie-break urutan (akun dengan kuota
            // sama tampil sesuai waktu dibuat), bukan urutan alfabet folder NTFS
            let meta: Option<Value> = match cached_meta {
                Some(m) => Some(m),
                None => {
                    let loaded: Option<Value> = std::fs::read_to_string(p.join("meta.json"))
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok());
                    if let Some(ref m) = loaded {
                        meta_only_cache().lock().unwrap().insert(name.clone(), m.clone());
                    }
                    loaded
                }
            };
            let captured = meta
                .as_ref()
                .and_then(|m| m.get("capturedAt"))
                .and_then(|v| v.as_str())
                .and_then(parse_iso_ms);
            let (created_ms, needs_backfill) = match captured {
                Some(ms) => (ms, false),
                None => (
                    std::fs::metadata(&cred_path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0),
                    true,
                ),
            };
            if needs_backfill {
                // bekukan capturedAt ke meta: mtime credentials.json berubah
                // setiap snapshot disegarkan — tanpa ini nomor akun melompat dan
                // pilihan nomor bisa menunjuk akun yang lain
                let mut patch = Map::new();
                patch.insert(
                    String::from("capturedAt"),
                    Value::String(
                        chrono::DateTime::from_timestamp_millis(created_ms)
                            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                            .unwrap_or_default(),
                    ),
                );
                save_account_meta(&name, &patch);
            }
            let (score, full) = meta_quota_state(&meta);
            entries.push((name, created_ms, score, full));
        }
    }
    // URUTAN DAFTAR: (1) token MASIH PENUH (semua bucket 100%) di paling atas
    // diurut ABJAD a→z; (2) token SUDAH BERKURANG di bawahnya, urut sisa kuota
    // terbanyak dulu (perilaku lama); (3) tanpa data plan (belum klaim / token
    // ditolak) tetap paling bawah, urut waktu dibuat. Semua perintah bernomor
    // (switch, hapus, klaim, menu) memakai urutan ini, jadi nomor di layar
    // selalu berurutan 1..N dan tidak melompat-lompat.
    entries.sort_by(sort_entries_by_quota);
    let sorted: Vec<String> = entries.into_iter().map(|(n, _, _, _)| n).collect();
    *list_names_cache().lock().unwrap() = Some((Instant::now(), dir_mtime, sorted.clone()));
    sorted
}

/// Komparator urutan daftar tiga kelompok: penuh (abjad a→z) → berkurang
/// (sisa kuota terbanyak dulu) → tanpa plan (paling bawah, urut waktu dibuat).
fn sort_entries_by_quota(
    a: &(String, i64, Option<f64>, bool),
    b: &(String, i64, Option<f64>, bool),
) -> std::cmp::Ordering {
    let group = |e: &(String, i64, Option<f64>, bool)| match e.2 {
        None => 2u8,
        Some(_) => {
            if e.3 {
                0
            } else {
                1
            }
        }
    };
    let (ga, gb) = (group(a), group(b));
    if ga != gb {
        return ga.cmp(&gb);
    }
    match ga {
        0 => a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(&b.0)),
        1 => b
            .2
            .unwrap_or(0.0)
            .partial_cmp(&a.2.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.0.cmp(&b.0)),
        _ => a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)),
    }
}

/// Skor kuota akun dari meta tersimpan: total persen semua bucket token
/// (lastBuckets, fallback lastModels lama, lalu lastPercent). lastPercent
/// null berarti server pernah menjawab "tidak ada plan" — skor None dan
/// akun jatuh paling bawah, walau lastBuckets lama masih tersisa (data
/// basi dari plan yang sudah habis/lewat).
fn meta_quota_score(meta: &Option<Value>) -> Option<f64> {
    let m = meta.as_ref()?;
    if let Some(null) = m.get("lastPercent") {
        if null.is_null() {
            return None; // confirmed belum ada plan
        }
    }
    for key in ["lastBuckets", "lastModels"] {
        if let Some(arr) = m.get(key).and_then(|v| v.as_array()) {
            if !arr.is_empty() {
                return Some(arr.iter().filter_map(|x| x.get("percent").and_then(|v| v.as_f64())).sum());
            }
        }
    }
    m.get("lastPercent").and_then(|v| v.as_f64())
}

/// Skor kuota + status "MASIH PENUH" dari meta. None = belum ada plan.
/// full = true bila SEMUA bucket token masih 100% — token belum terpakai
/// sama sekali (toleransi 0,01% untuk pembulatan persen server).
fn meta_quota_state(meta: &Option<Value>) -> (Option<f64>, bool) {
    let Some(total) = meta_quota_score(meta) else {
        return (None, false);
    };
    let m = match meta.as_ref() {
        Some(m) => m,
        None => return (Some(total), false),
    };
    let semua_bucket = |key: &str| {
        m.get(key)
            .and_then(|v| v.as_array())
            .filter(|a| !a.is_empty())
            .map(|a| {
                a.iter()
                    .all(|x| x.get("percent").and_then(|v| v.as_f64()).unwrap_or(0.0) >= 99.99)
            })
    };
    let full = semua_bucket("lastBuckets")
        .or_else(|| semua_bucket("lastModels"))
        .unwrap_or_else(|| m.get("lastPercent").and_then(|v| v.as_f64()).map(|p| p >= 99.99).unwrap_or(false));
    (Some(total), full)
}

#[allow(dead_code)]
pub fn meta_is_full_quota(meta: &Value) -> bool {
    meta_quota_state(&Some(meta.clone())).1
}

pub fn parse_credentials(raw: &str) -> AResult<Map<String, Value>> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AppError::new(e.to_string()))?;
    match v {
        Value::Object(o) => Ok(o),
        _ => Err(AppError::new(String::from("credentials.json bukan objek JSON"))),
    }
}

pub fn atomic_write(file_path: &Path, content: &str) -> AResult<()> {
    // tmp = filePath + '.tmp-' + pid (persis JS: suffix di akhir nama file)
    let mut s = file_path.as_os_str().to_os_string();
    s.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(s);
    std::fs::write(&tmp, content).map_err(AppError::from)?;
    // rename di Windows sesekali ditolak sesaat (AV/indexer memegang file
    // baru dibuat) — beri beberapa kesempatan; jika tetap gagal, tmp yang
    // tertinggal dibersihkan sweep_stale_tmp pada start berikutnya.
    let mut last: Option<std::io::Error> = None;
    for i in 0..4 {
        match std::fs::rename(&tmp, file_path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(25 * (i + 1)));
            }
        }
    }
    Err(AppError::from(
        last.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "rename gagal")),
    ))
}

/// Buang sisa file tmp write-atomik dari proses yang SUDAH MATI (bentuk
/// `<nama>.tmp-<pid>`). Tanpa ini, proses yang berhenti di antara write tmp
/// dan rename meninggalkan file basi yang menumpuk (mis. config.json.tmp-*).
pub fn sweep_stale_tmp(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let me = std::process::id();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(idx) = name.rfind(".tmp-") else { continue };
        let pid = &name[idx + 5..];
        if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        match pid.parse::<u32>() {
            Ok(p) if p != me => {
                let _ = std::fs::remove_file(e.path());
            }
            _ => {}
        }
    }
}

pub fn backup_live() -> AResult<PathBuf> {
    logging::ensure_dirs();
    let stamp = logging::ts().replace([':', '.'], "-");
    let dest = cfg::backups_dir().join(format!("credentials-{}.json", stamp));
    std::fs::copy(cfg::credentials_path(), &dest).map_err(AppError::from)?;
    let mut all: Vec<String> = std::fs::read_dir(cfg::backups_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    if n.starts_with("credentials-") {
                        Some(n)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    all.sort();
    while all.len() > 30 {
        let first = all.remove(0);
        if std::fs::remove_file(cfg::backups_dir().join(&first)).is_err() {
            break;
        }
    }
    Ok(dest)
}

pub fn account_identity(cred_obj: &Map<String, Value>) -> Option<Identity> {
    let key = cred_obj
        .keys()
        .find(|k| k.starts_with("oauth:") && k.ends_with(":user_info"))?;
    let v = cred_obj.get(key)?;
    let enc = v.as_str()?;
    {
        let cache = identity_cache().lock().unwrap();
        if let Some(id) = cache.get(enc) {
            return Some(id.clone());
        }
    }
    let raw = crypt::decrypt_value(enc).ok()?;
    let info: Value = serde_json::from_str(&raw).ok()?;
    let fp = Sha256::digest(raw.as_bytes());
    let fingerprint: String = fp.iter().map(|b| format!("{:02x}", b)).collect();
    let id = Identity { info, fingerprint: fingerprint[..16].to_string() };
    identity_cache().lock().unwrap().insert(enc.to_string(), id.clone());
    Some(id)
}

pub fn display_name(identity: Option<&Identity>, fallback: &str) -> String {
    let Some(id) = identity else { return fallback.to_string() };
    let i = &id.info;
    let pick = |k: &str| i.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    pick("email")
        .or_else(|| pick("nickname"))
        .or_else(|| pick("name"))
        .or_else(|| pick("username"))
        .map(|s| s.to_string())
        .or_else(|| i.get("id").map(|v| value_to_string(v)))
        .unwrap_or_else(|| fallback.to_string())
}

// String(id) versi JS untuk nilai sederhana
pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::from("null"),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

// Session login tersimpan berlaku 1 bulan sejak akun ditambahkan (capturedAt).
pub const SESSION_MAX_DAYS: i64 = 30;

pub fn session_days_left(meta: &Value) -> Option<i64> {
    let t = meta.get("capturedAt").and_then(|v| v.as_str()).and_then(parse_iso_ms)?;
    let left = (t + SESSION_MAX_DAYS * 86_400_000 - logging::now_ms()) as f64 / 86_400_000.0;
    Some(left.ceil() as i64)
}

// Date.parse() untuk ISO-8601; kembalikan milidetik epoch
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

/// Migrasi snapshot lama (sekali-jalan): oauth:zai:access_token dahulu diisi
/// token OAuth chat.z.ai (JWT ber-exp ±1 jam, iss user-service) sehingga
/// aplikasi menolaknya dan menampilkan Connect. Token yang benar adalah hasil
/// penukaran api.z.ai (HS512 tanpa exp) yang saat itu tersimpan di
/// oauth:zai:business_token. Tukar keduanya persis seperti bentuk file buatan
/// aplikasi. Return true bila ada perubahan.
pub fn normalize_legacy_tokens(cred: &mut Map<String, Value>) -> bool {
    if !cred.contains_key("oauth:zai:business_token") {
        return false;
    }
    fn has_exp(v: &Value) -> bool {
        let Value::String(s) = v else { return false };
        let Ok(plain) = crypt::decrypt_value(s) else { return false };
        crypt::jwt_payload(&plain)
            .and_then(|p| p.get("exp").and_then(|e| e.as_f64()))
            .is_some()
    }
    let Some(at) = cred.get("oauth:zai:access_token").cloned() else { return false };
    if !has_exp(&at) {
        return false; // sudah benar (tanpa exp) — jangan sentuh
    }
    let Some(bt) = cred.remove("oauth:zai:business_token") else { return false };
    if has_exp(&bt) {
        // dua-duanya berbatas waktu — tidak ada yang bisa diselamatkan
        cred.insert(String::from("oauth:zai:business_token"), bt);
        return false;
    }
    cred.insert(String::from("oauth:zai:access_token"), bt);
    true
}

/// Apakah access_token di file credentials mentah ini JWT ber-exp (token OAuth
/// chat.z.ai yang akan ditolak aplikasi)? Dipakai untuk mencegah snapshot
/// disegarkan dari live file yang sedang ditolak aplikasi.
pub fn credentials_access_has_exp(raw: &str) -> bool {
    let Ok(obj) = parse_credentials(raw) else { return false };
    let Some(Value::String(s)) = obj.get("oauth:zai:access_token") else { return false };
    let Ok(plain) = crypt::decrypt_value(s) else { return false };
    crypt::jwt_payload(&plain)
        .and_then(|p| p.get("exp").and_then(|e| e.as_f64()))
        .is_some()
}

/// Perbaiki nama kunci active_provider yang salah tulis oleh flow login lama:
/// "oauth:zai:active_provider" (dan varian oauth:<provider>:active_provider)
/// -> "oauth:active_provider" yang dibaca aplikasi. Nilai tidak diubah — hanya
/// nama kuncinya. Return true bila ada perubahan.
pub fn normalize_active_provider_key(cred: &mut Map<String, Value>) -> bool {
    let wrong: Vec<String> = cred
        .keys()
        .filter(|k| k.ends_with(":active_provider") && k.as_str() != "oauth:active_provider")
        .cloned()
        .collect();
    if wrong.is_empty() {
        return false;
    }
    for k in wrong {
        let v = cred.remove(&k);
        if !cred.contains_key("oauth:active_provider") {
            if let Some(v) = v {
                cred.insert(String::from("oauth:active_provider"), v);
            }
        }
    }
    true
}

pub fn load_account_meta_only(name: &str) -> Value {
    if let Some(m) = meta_only_cache().lock().unwrap().get(name).cloned() {
        return m;
    }
    let meta_file = account_dir(name).join("meta.json");
    let loaded = std::fs::read_to_string(&meta_file)
        .ok()
        .and_then(|m| serde_json::from_str::<Value>(&m).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    meta_only_cache().lock().unwrap().insert(name.to_string(), loaded.clone());
    loaded
}

pub fn load_account(name: &str) -> AResult<Account> {
    let dir = account_dir(name);
    let cred_file = dir.join("credentials.json");
    let meta_file = dir.join("meta.json");
    {
        let mut cache = account_cache().lock().unwrap();
        if let Some(c) = cache.get_mut(name) {
            if c.verified_at.elapsed().as_millis() < 60_000 {
                return Ok(c.acc.clone());
            }
            let cm = file_mtime(&cred_file);
            let mm = file_mtime(&meta_file);
            if cm.is_some() && cm == c.cred_mtime && mm == c.meta_mtime {
                c.verified_at = Instant::now();
                return Ok(c.acc.clone());
            }
        }
    }
    if !cred_file.exists() {
        invalidate_account_cache(name);
        return Err(AppError::new(format!("Akun \"{}\" tidak ditemukan. Gunakan: zr list", name)));
    }
    let mut raw = std::fs::read_to_string(&cred_file).map_err(AppError::from)?;
    let meta = meta_only_cache()
        .lock()
        .unwrap()
        .get(name)
        .cloned()
        .or_else(|| {
            std::fs::read_to_string(&meta_file)
                .ok()
                .and_then(|m| serde_json::from_str::<Value>(&m).ok())
        })
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut cred_obj = parse_credentials(&raw)?;
    let (v1_obj, v2_converted) = reencrypt_v2_to_v1_obj(&cred_obj);
    if v2_converted {
        cred_obj = v1_obj;
    }
    let legacy = normalize_legacy_tokens(&mut cred_obj);
    let ap_fixed = normalize_active_provider_key(&mut cred_obj);
    if v2_converted || legacy || ap_fixed {
        raw = serde_json::to_string_pretty(&Value::Object(cred_obj.clone()))?;
        let _ = atomic_write(&cred_file, &raw);
        if legacy {
            logging::log_info_quiet(&format!(
                "Snapshot \"{}\" dimigrasi ke format token aplikasi (HS512 tanpa exp).",
                name
            ));
        }
        if ap_fixed {
            logging::log_info_quiet(&format!(
                "Snapshot \"{}\" diperbaiki: nama kunci active_provider diluruskan (oauth:zai:active_provider -> oauth:active_provider).",
                name
            ));
        }
    }
    let acc = Account { name: name.to_string(), raw, cred_obj, meta: meta.clone() };
    let cred_mtime = file_mtime(&cred_file);
    let meta_mtime = file_mtime(&meta_file);
    meta_only_cache().lock().unwrap().insert(name.to_string(), meta);
    account_cache().lock().unwrap().insert(
        name.to_string(),
        CachedAccountEntry {
            cred_mtime,
            meta_mtime,
            verified_at: Instant::now(),
            acc: acc.clone(),
        },
    );
    Ok(acc)
}

/// Konversi nilai terenkripsi enc:v2:... ke enc:v1:... sebelum disimpan ke
/// snapshot akun agar format snapshot tetap seragam & portabel dengan kunci PC.
pub fn reencrypt_v2_to_v1_obj(cred_obj: &Map<String, Value>) -> (Map<String, Value>, bool) {
    let mut out = Map::new();
    let mut changed = false;
    for (k, v) in cred_obj {
        if let Value::String(s) = v {
            if s.starts_with(crypt::CRED_V2_PREFIX) {
                if let Ok(plain) = crypt::decrypt_value(s) {
                    out.insert(k.clone(), Value::String(crypt::encrypt_value(&plain)));
                    changed = true;
                    continue;
                }
            }
        }
        out.insert(k.clone(), v.clone());
    }
    (out, changed)
}

/// Timpa credentials.json akun dengan versi baru (hasil pemulihan sesi) TANPA
/// menghapus meta lainnya (deviceProfile, tmailMailbox, chatSessionToken, ...).
/// capturedAt diperbarui (siklus heuristik 30 hari ikut segar), fingerprint &
/// displayName disegarkan bila identitas terbaca. Return meta terbaru.
pub fn update_account_credentials(name: &str, raw_cred: &str) -> AResult<Value> {
    let dir = account_dir(name);
    let cred_file = dir.join("credentials.json");
    let meta_file = dir.join("meta.json");
    if !cred_file.exists() {
        return Err(AppError::new(format!("Akun \"{}\" tidak ditemukan.", name)));
    }
    let parsed_obj = parse_credentials(raw_cred)?;
    let (cred_obj, changed) = reencrypt_v2_to_v1_obj(&parsed_obj);
    let raw_to_save = if changed {
        serde_json::to_string_pretty(&Value::Object(cred_obj.clone()))?
    } else {
        raw_cred.to_string()
    };
    let identity = account_identity(&cred_obj);
    let mut meta = load_account(name)
        .map(|a| a.meta.as_object().cloned().unwrap_or_default())
        .unwrap_or_default();
    meta.insert(String::from("capturedAt"), Value::String(logging::ts()));
    if let Some(id) = &identity {
        meta.insert(String::from("displayName"), Value::String(display_name(Some(id), name)));
        meta.insert(String::from("fingerprint"), Value::String(id.fingerprint.clone()));
    }
    let meta_val = Value::Object(meta);
    atomic_write(&cred_file, &raw_to_save)?;
    atomic_write(&meta_file, &serde_json::to_string_pretty(&meta_val)?)?;
    meta_only_cache().lock().unwrap().insert(name.to_string(), meta_val.clone());
    account_cache().lock().unwrap().insert(
        name.to_string(),
        CachedAccountEntry {
            cred_mtime: file_mtime(&cred_file),
            meta_mtime: file_mtime(&meta_file),
            verified_at: Instant::now(),
            acc: Account {
                name: name.to_string(),
                raw: raw_to_save,
                cred_obj,
                meta: meta_val.clone(),
            },
        },
    );
    invalidate_list_names_cache();
    Ok(meta_val)
}

// ---------- token & cookie sesi chat.z.ai di meta (bahan pemulihan tanpa browser) ----------

pub const CHAT_TOKEN_META_KEY: &str = "chatSessionToken";
pub const CHAT_COOKIE_META_KEY: &str = "chatSessionCookie";

/// Enkripsi token sesi chat.z.ai untuk disisipkan langsung ke patch meta.json
/// tanpa menulis file meta.json dua kali.
pub fn encrypt_chat_session_token(jwt: &str) -> Option<Value> {
    if jwt.is_empty() || !looks_like_session_jwt(jwt) {
        return None;
    }
    Some(Value::String(crypt::encrypt_value(jwt)))
}

/// Enkripsi cookie sesi/refresh chat.z.ai (`session_mode=token_v2`, masa aktif
/// 30 hari untuk `POST /api/v1/auths/refresh`) untuk disimpan ke meta.json.
pub fn encrypt_chat_session_cookie(cookie: &str) -> Option<Value> {
    let c = cookie.trim();
    if c.is_empty() || !c.contains('=') {
        return None;
    }
    Some(Value::String(crypt::encrypt_value(c)))
}

/// Gabungkan pasangan cookie `name=value` lama dengan header `Set-Cookie` baru
/// (mengganti nilai cookie dengan nama sama, mempertahankan cookie lain).
pub fn merge_cookie_headers(existing: Option<&str>, incoming: &str) -> String {
    let mut ordered: Vec<(String, String)> = Vec::new();
    let mut push_list = |raw: &str| {
        for part in raw.split(';') {
            let p = part.trim();
            let Some((k, v)) = p.split_once('=') else { continue };
            let k = k.trim();
            let v = v.trim();
            if k.is_empty() {
                continue;
            }
            if let Some(slot) = ordered.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = v.to_string();
            } else {
                ordered.push((k.to_string(), v.to_string()));
            }
        }
    };
    if let Some(old) = existing {
        push_list(old);
    }
    push_list(incoming);
    ordered
        .into_iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Simpan token sesi chat.z.ai (JWT ES256 `token_v2` maupun legacy hasil
/// signin/finish_signup) di meta akun — TERENKRIPSI kunci PC (enc:v1:) setara
/// proteksi credentials.json. Token (+ cookie refresh) inilah yang membuat flow
/// OAuth CLI bisa diselesaikan ulang lewat API tanpa browser.
pub fn save_chat_session_token(name: &str, jwt: &str) {
    let Some(enc) = encrypt_chat_session_token(jwt) else {
        return;
    };
    let mut patch = Map::new();
    patch.insert(String::from(CHAT_TOKEN_META_KEY), enc);
    save_account_meta(name, &patch);
}

/// Simpan cookie sesi/refresh chat.z.ai terenkripsi (`enc:v1:`) di meta akun.
pub fn save_chat_session_cookie(name: &str, cookie: &str) {
    let Some(enc) = encrypt_chat_session_cookie(cookie) else {
        return;
    };
    let mut patch = Map::new();
    patch.insert(String::from(CHAT_COOKIE_META_KEY), enc);
    save_account_meta(name, &patch);
}

/// Baca token sesi chat tersimpan; None bila tidak ada / rusak / bukan JWT.
pub fn load_chat_session_token(meta: &Value) -> Option<String> {
    let enc = meta.get(CHAT_TOKEN_META_KEY)?.as_str()?;
    let plain = crypt::decrypt_value(enc).ok()?;
    if !looks_like_session_jwt(&plain) {
        return None;
    }
    Some(plain)
}

/// Baca cookie sesi/refresh chat tersimpan; None bila tidak ada / rusak.
pub fn load_chat_session_cookie(meta: &Value) -> Option<String> {
    let enc = meta.get(CHAT_COOKIE_META_KEY)?.as_str()?;
    let plain = crypt::decrypt_value(enc).ok()?;
    let trimmed = plain.trim();
    if trimmed.is_empty() || !trimmed.contains('=') {
        return None;
    }
    Some(trimmed.to_string())
}

fn looks_like_session_jwt(s: &str) -> bool {
    // JWT tiga segmen berawalan eyJ (header JSON base64url) — bentuk token
    // sesi chat.z.ai (ES256) sekaligus menyaring nilai acak/palsu.
    let mut parts = s.split('.');
    let h = parts.next().unwrap_or("");
    let p = parts.next().unwrap_or("");
    let sig = parts.next().unwrap_or("");
    parts.next().is_none() && h.len() > 8 && !p.is_empty() && !sig.is_empty() && h.starts_with("eyJ")
}

/// Tulis sebagian field meta akun tanpa mengganggu field lain.
pub fn save_account_meta(name: &str, patch: &Map<String, Value>) {
    let _ = (|| -> AResult<()> {
        let m = load_account(name).map(|a| a.meta).unwrap_or_else(|_| Value::Object(Map::new()));
        let mut merged = m.as_object().cloned().unwrap_or_default();
        let mut meaningful_change = false;
        let mut order_change = false;
        for (k, v) in patch {
            if merged.get(k) != Some(v) {
                if k != "lastBalanceAt" {
                    meaningful_change = true;
                }
                if matches!(k.as_str(), "lastBuckets" | "lastModels" | "lastPercent" | "capturedAt") {
                    order_change = true;
                }
            }
        }
        if !meaningful_change {
            let old_ts = merged
                .get("lastBalanceAt")
                .and_then(|v| v.as_str())
                .and_then(parse_iso_ms)
                .unwrap_or(0);
            if old_ts == 0 || logging::now_ms() - old_ts > 1_800_000 {
                meaningful_change = true;
            }
        }
        for (k, v) in patch {
            merged.insert(k.clone(), v.clone());
        }
        let meta_val = Value::Object(merged);
        meta_only_cache().lock().unwrap().insert(name.to_string(), meta_val.clone());
        if meaningful_change {
            let meta_file = account_dir(name).join("meta.json");
            atomic_write(&meta_file, &serde_json::to_string_pretty(&meta_val)?)?;
            let mm = file_mtime(&meta_file);
            if let Some(c) = account_cache().lock().unwrap().get_mut(name) {
                c.acc.meta = meta_val;
                c.meta_mtime = mm;
                c.verified_at = Instant::now();
            }
        } else if let Some(c) = account_cache().lock().unwrap().get_mut(name) {
            c.acc.meta = meta_val;
            c.verified_at = Instant::now();
        }
        if order_change {
            invalidate_list_names_cache();
        }
        Ok(())
    })();
}

pub fn save_account(name: &str, raw_cred: &str, extra_meta: Option<Map<String, Value>>) -> AResult<Value> {
    logging::ensure_dirs();
    let dir = account_dir(name);
    std::fs::create_dir_all(&dir).map_err(AppError::from)?;
    let parsed_obj = parse_credentials(raw_cred)?;
    let (cred_obj, changed) = reencrypt_v2_to_v1_obj(&parsed_obj);
    let raw_to_save = if changed {
        serde_json::to_string_pretty(&Value::Object(cred_obj.clone()))?
    } else {
        raw_cred.to_string()
    };
    let identity = account_identity(&cred_obj);
    let mut meta = Map::new();
    meta.insert(String::from("name"), Value::String(name.to_string()));
    meta.insert(String::from("displayName"), Value::String(display_name(identity.as_ref(), name)));
    meta.insert(String::from("capturedAt"), Value::String(logging::ts()));
    meta.insert(
        String::from("fingerprint"),
        identity.as_ref().map(|i| Value::String(i.fingerprint.clone())).unwrap_or(Value::Null),
    );
    if let Some(extra) = extra_meta {
        for (k, v) in extra {
            meta.insert(k, v);
        }
    }
    let meta_v = Value::Object(meta.clone());
    let cred_file = dir.join("credentials.json");
    let meta_file = dir.join("meta.json");
    atomic_write(&cred_file, &raw_to_save)?;
    atomic_write(&meta_file, &serde_json::to_string_pretty(&meta_v)?)?;
    meta_only_cache().lock().unwrap().insert(name.to_string(), meta_v.clone());
    account_cache().lock().unwrap().insert(
        name.to_string(),
        CachedAccountEntry {
            cred_mtime: file_mtime(&cred_file),
            meta_mtime: file_mtime(&meta_file),
            verified_at: Instant::now(),
            acc: Account {
                name: name.to_string(),
                raw: raw_to_save,
                cred_obj,
                meta: meta_v.clone(),
            },
        },
    );
    invalidate_list_names_cache();
    Ok(meta_v)
}

fn state_cache() -> &'static Mutex<Option<(Instant, Option<SystemTime>, Value)>> {
    static S: OnceLock<Mutex<Option<(Instant, Option<SystemTime>, Value)>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

pub fn load_state() -> Value {
    let sp = cfg::state_path();
    {
        let mut cache = state_cache().lock().unwrap();
        if let Some((ref mut at, mtime, ref val)) = *cache {
            if at.elapsed().as_millis() < 2000 {
                return val.clone();
            }
            let cur_m = file_mtime(&sp);
            if cur_m.is_some() && cur_m == mtime {
                *at = Instant::now();
                return val.clone();
            }
        }
    }
    let val = std::fs::read_to_string(&sp)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let cur_m = file_mtime(&sp);
    *state_cache().lock().unwrap() = Some((Instant::now(), cur_m, val.clone()));
    val
}

pub fn save_state(st: &Value) {
    let _ = (|| -> AResult<()> {
        logging::ensure_dirs();
        let sp = cfg::state_path();
        atomic_write(&sp, &serde_json::to_string_pretty(st)?)?;
        let cur_m = file_mtime(&sp);
        *state_cache().lock().unwrap() = Some((Instant::now(), cur_m, st.clone()));
        *active_account_cache().lock().unwrap() = None;
        Ok(())
    })();
}

pub fn state_obj_mut(st: &mut Value) -> &mut Map<String, Value> {
    if !st.is_object() {
        *st = Value::Object(Map::new());
    }
    st.as_object_mut().unwrap()
}

/// Kapan pergantian akun terakhir terjadi (epoch ms)? Dipakai penapis data
/// kuota dari log aplikasi: baris "billing/balance" lebih tua dari momen ini
/// pasti dihasilkan akun SEBELUMNYA — log aplikasi tidak membawa identitas
/// akun, jadi momen switch adalah satu-satunya pemisah antara milik akun lama
/// dan baru. None = belum pernah switch; tanpa penapis (perilaku lama).
pub fn last_switch_ms() -> Option<i64> {
    let st = load_state();
    let s = st.get("lastSwitchAt").and_then(|v| v.as_str())?;
    parse_iso_ms(s)
}

/// Cari akun berdasarkan NOMOR DAFTAR (sama dengan urutan daftar bernomor),
/// nama snapshot, ATAU email/nama tampilan (tidak peka huruf besar-kecil).
pub fn resolve_account_name(input: &str, names: &[String]) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    // pilihan bernomor: [1..=len] sesuai daftar bernomor (`zr list`, switch, hapus)
    if input.chars().all(|c| c.is_ascii_digit()) {
        return match input.parse::<usize>() {
            Ok(num) if num >= 1 && num <= names.len() => Some(names[num - 1].clone()),
            _ => None,
        };
    }
    let q = input.to_lowercase();
    if names.iter().any(|n| n == input) {
        return Some(input.to_string()); // nama persis (case-sensitive)
    }
    if let Some(by_name) = names.iter().find(|n| n.to_lowercase() == q) {
        return Some(by_name.clone());
    }
    for n in names {
        let hit = (|| -> Option<bool> {
            let acc = load_account(n).ok()?;
            let id = account_identity(&acc.cred_obj)?;
            let dn = display_name(Some(&id), "").to_lowercase();
            let local = if dn.contains('@') { dn.split('@').next().unwrap_or("").to_string() } else { String::new() };
            Some(dn == q || local == q)
        })();
        if hit == Some(true) {
            return Some(n.clone());
        }
    }
    None
}

/// Cari akun tersimpan berdasarkan alamat email (tidak peka huruf besar-kecil).
/// Jalur cepat: cek kecocokan local-part nama akun & displayName di meta.json
/// (tanpa membaca/mendekripsi credentials.json untuk 200+ akun).
pub fn find_saved_by_email(email: &str) -> Option<String> {
    let q = email.trim().to_lowercase();
    if q.is_empty() || !q.contains('@') {
        return None;
    }
    let local = q.split('@').next().unwrap_or("");
    let names = list_account_names();
    if !local.is_empty() {
        if let Some(n) = names.iter().find(|n| n.eq_ignore_ascii_case(local)) {
            let m = load_account_meta_only(n);
            if let Some(dn) = m.get("displayName").and_then(|v| v.as_str()) {
                if dn.eq_ignore_ascii_case(&q) {
                    return Some(n.clone());
                }
            }
        }
    }
    for n in &names {
        let m = load_account_meta_only(n);
        if let Some(dn) = m.get("displayName").and_then(|v| v.as_str()) {
            if !dn.is_empty() {
                if dn.eq_ignore_ascii_case(&q) {
                    return Some(n.clone());
                }
                continue;
            }
        }
        let hit = (|| -> Option<bool> {
            let acc = load_account(n).ok()?;
            let id = account_identity(&acc.cred_obj)?;
            let dn = display_name(Some(&id), "").to_lowercase();
            Some(!dn.is_empty() && dn == q)
        })();
        if hit == Some(true) {
            return Some(n.clone());
        }
    }
    None
}

/// Pesan tolak untuk akun yang sudah pernah disimpan.
pub fn dup_account_error(email: &str, saved_name: &str) -> AppError {
    let e = if email.is_empty() { "akun ini" } else { email };
    AppError::dup(format!(
        "Akun ini sudah tersedia, gunakan akun lain (\"{}\" sudah tersimpan sebagai \"{}\").",
        e, saved_name
    ))
}

/// Segarkan snapshot akun dengan credentials.json live (token hasil rotasi
/// aplikasi), MEMPERTAHANKAN meta kuota/lainnya. Dipanggil saat switch keluar.
pub fn sync_snapshot_with_live(name: &str, live_raw: &str) -> AResult<()> {
    let parsed_obj = parse_credentials(live_raw)?;
    let (cred_obj, changed) = reencrypt_v2_to_v1_obj(&parsed_obj);
    let raw_to_save = if changed {
        serde_json::to_string_pretty(&Value::Object(cred_obj.clone()))?
    } else {
        live_raw.to_string()
    };
    let identity = account_identity(&cred_obj);
    let dir = account_dir(name);
    std::fs::create_dir_all(&dir).map_err(AppError::from)?;
    let mut meta = load_account(name)
        .map(|a| a.meta.as_object().cloned().unwrap_or_default())
        .unwrap_or_default();
    meta.insert(String::from("capturedAt"), Value::String(logging::ts()));
    meta.insert(
        String::from("displayName"),
        Value::String(display_name(identity.as_ref(), name)),
    );
    meta.insert(
        String::from("fingerprint"),
        identity
            .as_ref()
            .map(|i| Value::String(i.fingerprint.clone()))
            .unwrap_or(Value::Null),
    );
    let meta_val = Value::Object(meta);
    let cred_file = dir.join("credentials.json");
    let meta_file = dir.join("meta.json");
    atomic_write(&cred_file, &raw_to_save)?;
    atomic_write(&meta_file, &serde_json::to_string_pretty(&meta_val)?)?;
    meta_only_cache().lock().unwrap().insert(name.to_string(), meta_val.clone());
    account_cache().lock().unwrap().insert(
        name.to_string(),
        CachedAccountEntry {
            cred_mtime: file_mtime(&cred_file),
            meta_mtime: file_mtime(&meta_file),
            verified_at: Instant::now(),
            acc: Account {
                name: name.to_string(),
                raw: raw_to_save,
                cred_obj,
                meta: meta_val,
            },
        },
    );
    invalidate_list_names_cache();
    Ok(())
}

/// Tampilkan daftar akun bernomor (urutannya sama dengan "zr switch <nomor>").
/// Format bucket sama dengan `zr list`, datanya dari cache meta (tanpa API).
pub fn print_account_list(names: &[String]) {
    let mut rows: Vec<(usize, String, Option<Vec<crate::taillog::BucketPct>>)> = Vec::new();
    for (i, n) in names.iter().enumerate() {
        let mut email = String::from("-");
        let mut buckets: Option<Vec<crate::taillog::BucketPct>> = None;
        let _ = (|| -> Option<()> {
            let acc = load_account(n).ok()?;
            email = display_name(account_identity(&acc.cred_obj).as_ref(), "-");
            buckets = crate::taillog::meta_buckets_from(&acc.meta);
            Some(())
        })();
        rows.push((i + 1, email, buckets));
    }
    let rows_buckets: Vec<Option<Vec<crate::taillog::BucketPct>>> =
        rows.iter().map(|(_, _, b)| b.clone()).collect();
    let (row_brackets, col_w) = crate::taillog::layout_bucket_brackets(&rows_buckets);
    let w = rows.iter().map(|(_, e, _)| e.chars().count()).max().unwrap_or(10).max(10) + 2;
    let iw = rows.len().to_string().len();
    // seluruh baris daftar dirakit dulu lalu dicetak SEKALI (satu tulisan
    // atomik ke console) — mengecilkan jendela artefak rendering conhost
    let mut keluaran = String::new();
    for ((idx, email, _), rb) in rows.iter().zip(&row_brackets) {
        let extra = match rb {
            Some(v) => {
                let parts: Vec<String> = v
                    .iter()
                    .enumerate()
                    .map(|(i, b)| format!("{:<w$}", b, w = col_w[i]))
                    .collect();
                format!("  {}", parts.join(" "))
            }
            None => String::new(),
        };
        keluaran.push_str(&format!(
            "    [{}]{} {}{}\n",
            idx,
            " ".repeat(iw - idx.to_string().len()),
            pad_end(email, w),
            extra
        ));
    }
    crate::logging::out_raw(&keluaran);
}

pub fn pad_end(s: &str, w: usize) -> String {
    let len = s.chars().count();
    if len >= w {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(w - len))
    }
}

/// Hasil membaca akun aktif dari credentials.json live. `Dikenal` membawa nama
/// snapshot dan cara cocoknya ("exact" | "fingerprint").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeteksiAktif {
    Dikenal(String, &'static str),
    /// File terbaca dan identitas akunnya terdekrip, tetapi tak satu pun
    /// snapshot cocok: ZCode login dengan akun yang tidak tersimpan di sini.
    TakTersimpan,
    /// File live tak bisa dipakai (hilang, rusak, tanpa data akun, atau tak
    /// terdekrip). Membawa penyebab untuk pesan status.
    TakTerbaca(String),
}

fn active_account_cache() -> &'static Mutex<Option<(Instant, Option<SystemTime>, DeteksiAktif)>> {
    static A: OnceLock<Mutex<Option<(Instant, Option<SystemTime>, DeteksiAktif)>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(None))
}

pub fn detect_active_account() -> Option<(String, &'static str)> {
    match deteksi_aktif() {
        DeteksiAktif::Dikenal(nama, cara) => Some((nama, cara)),
        _ => None,
    }
}

/// `detect_active_account` yang menjelaskan kenapa akun aktif tidak diketahui:
/// `TakTersimpan` masih boleh ditinggalkan, `TakTerbaca` tidak.
pub fn deteksi_aktif() -> DeteksiAktif {
    let cred_path_str = cfg::credentials_path();
    let cred_path = Path::new(&cred_path_str);
    let cur_m = file_mtime(cred_path);
    {
        let mut cache = active_account_cache().lock().unwrap();
        if let Some((ref mut at, mtime, ref res)) = *cache {
            if at.elapsed().as_millis() < 1000 && cur_m.is_some() && cur_m == mtime {
                return res.clone();
            }
        }
    }
    let res = (|| -> DeteksiAktif {
        let live_raw = match std::fs::read_to_string(cred_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return DeteksiAktif::TakTerbaca(String::from("filenya tidak ada"));
            }
            Err(e) => return DeteksiAktif::TakTerbaca(format!("filenya tidak terbaca: {}", e)),
        };
        let live_obj = match parse_credentials(&live_raw) {
            Ok(o) => o,
            Err(e) => return DeteksiAktif::TakTerbaca(format!("isinya bukan JSON yang valid ({})", e)),
        };
        // Jalur cepat O(1): cek akun terakhir yang tercatat di state.json lebih dulu
        if let Some(cur) = load_state().get("currentAccount").and_then(|v| v.as_str()) {
            if let Ok(acc) = load_account(cur) {
                if acc.raw == live_raw {
                    return DeteksiAktif::Dikenal(cur.to_string(), "exact");
                }
                if let Some(live_id) = account_identity(&live_obj) {
                    let cur_fp = acc
                        .meta
                        .get("fingerprint")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .or_else(|| account_identity(&acc.cred_obj).map(|id| id.fingerprint));
                    if cur_fp.as_deref() == Some(live_id.fingerprint.as_str()) {
                        return DeteksiAktif::Dikenal(cur.to_string(), "fingerprint");
                    }
                }
            }
        }
        let names = list_account_names();
        for n in &names {
            if let Ok(acc) = load_account(n) {
                if acc.raw == live_raw {
                    return DeteksiAktif::Dikenal(n.clone(), "exact");
                }
            }
        }
        let live_identity = match account_identity(&live_obj) {
            Some(id) => id,
            None => return DeteksiAktif::TakTerbaca(alasan_tanpa_identitas(&live_obj)),
        };
        for n in &names {
            let fp = (|| -> Option<String> {
                let acc = load_account(n).ok()?;
                if let Some(s) = acc.meta.get("fingerprint").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    return Some(s.to_string());
                }
                let id = account_identity(&acc.cred_obj)?;
                Some(id.fingerprint)
            })();
            if fp.as_deref() == Some(live_identity.fingerprint.as_str()) {
                return DeteksiAktif::Dikenal(n.clone(), "fingerprint");
            }
        }
        DeteksiAktif::TakTersimpan
    })();
    *active_account_cache().lock().unwrap() = Some((Instant::now(), cur_m, res.clone()));
    res
}

/// Penyebab untuk pesan status: file tanpa data akun dibedakan dari data yang
/// tak terdekrip di PC ini.
fn alasan_tanpa_identitas(cred: &Map<String, Value>) -> String {
    let ada_user_info = cred.keys().any(|k| k.starts_with("oauth:") && k.ends_with(":user_info"));
    if ada_user_info {
        String::from("data akun di dalamnya tidak terbaca dengan kunci PC ini")
    } else {
        String::from("isinya belum memuat data akun z.ai (biasanya karena ZCode belum login)")
    }
}

// ---------- login lock ----------

fn read_login_lock() -> Vec<Value> {
    std::fs::read_to_string(cfg::login_lock_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

pub fn acquire_login_lock() {
    let _ = (|| -> AResult<()> {
        logging::ensure_dirs();
        let mut arr: Vec<Value> = read_login_lock()
            .into_iter()
            .filter(|e| {
                e.get("pid").and_then(|p| p.as_u64()).map_or(false, |pid| pid as u32 != std::process::id())
                    && crate::zproc::pid_alive(e.get("pid").and_then(|p| p.as_u64()).unwrap_or(0) as u32)
            })
            .collect();
        let mut me = Map::new();
        me.insert(String::from("pid"), Value::from(std::process::id()));
        me.insert(String::from("at"), Value::String(logging::ts()));
        arr.push(Value::Object(me));
        atomic_write(&cfg::login_lock_path(), &serde_json::to_string(&Value::Array(arr))?)?;
        logging::log_step("login-lock-acquired", &format!("pid={}", std::process::id()));
        Ok(())
    })();
}

pub fn release_login_lock() {
    let _ = (|| -> AResult<()> {
        let arr: Vec<Value> = read_login_lock()
            .into_iter()
            .filter(|e| e.get("pid").and_then(|p| p.as_u64()).map_or(true, |pid| pid as u32 != std::process::id()))
            .collect();
        atomic_write(&cfg::login_lock_path(), &serde_json::to_string(&Value::Array(arr))?)?;
        Ok(())
    })();
}

pub fn locked_login_pids() -> Vec<u32> {
    read_login_lock()
        .into_iter()
        .filter_map(|e| {
            let pid = e.get("pid").and_then(|p| p.as_u64())? as u32;
            if pid == std::process::id() || !crate::zproc::pid_alive(pid) {
                None
            } else {
                Some(pid)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // JWT contoh tiga segmen (header.payload.signature) — bentuk apa pun yang
    // lolos pengecekan bentuk; isinya tidak pernah dipakai di test ini.
    const SAMPLE_JWT: &str = "eyJhbGciOiJFUzI1NiIsInR5cCI6IkpXVCJ9.eyJpZCI6InRlc3QifQ.c2ln";

    #[test]
    fn chat_token_bulat_dan_tahan_rusak() {
        let enc = crypt::encrypt_value(SAMPLE_JWT);
        let meta = serde_json::json!({ CHAT_TOKEN_META_KEY: enc });
        assert_eq!(load_chat_session_token(&meta).as_deref(), Some(SAMPLE_JWT));
        // nilai yang bukan JWT ditolak
        let meta_bad = serde_json::json!({ CHAT_TOKEN_META_KEY: crypt::encrypt_value("bukan-jwt") });
        assert!(load_chat_session_token(&meta_bad).is_none());
        // rusak / kosong -> None tanpa panic
        assert!(load_chat_session_token(&serde_json::json!({})).is_none());
        assert!(load_chat_session_token(&serde_json::json!({ CHAT_TOKEN_META_KEY: "enc:v1:rusak" })).is_none());
    }

    #[test]
    fn bentuk_jwt_sesi_dikenali() {
        assert!(looks_like_session_jwt(SAMPLE_JWT));
        assert!(!looks_like_session_jwt(""));
        assert!(!looks_like_session_jwt("abc"));
        assert!(!looks_like_session_jwt("eyJh.eyJi")); // dua segmen
        assert!(!looks_like_session_jwt("a.b.c")); // tanpa header eyJ
    }

    #[test]
    fn urutan_penuh_abjad_berkurang_kuota_tanpa_plan_paling_bawah() {
        // (nama, waktu dibuat, skor, penuh)
        let mut e = vec![
            (String::from("kosong"), 3i64, None, false),
            (String::from("setengah"), 1i64, Some(75.0), false),  // berkurang
            (String::from("penuh2"), 5i64, Some(200.0), true),    // penuh (2 bucket)
            (String::from("habis"), 2i64, Some(0.0), false),      // berkurang (0%)
            (String::from("penuh1"), 4i64, Some(100.0), true),    // penuh (1 bucket)
            (String::from("mayoritas"), 6i64, Some(128.0), false),// berkurang (100+28)
        ];
        e.sort_by(sort_entries_by_quota);
        let names: Vec<&str> = e.iter().map(|x| x.0.as_str()).collect();
        // penuh dulu ABJAD (penuh1 < penuh2), lalu berkurang urut sisa kuota
        // terbanyak (mayoritas 128 > setengah 75 > habis 0), tanpa plan bawah
        assert_eq!(
            names,
            vec!["penuh1", "penuh2", "mayoritas", "setengah", "habis", "kosong"]
        );
        // abjad penuh case-insensitive
        let mut e2 = vec![
            (String::from("Bella"), 1i64, Some(100.0), true),
            (String::from("amara"), 2i64, Some(100.0), true),
        ];
        e2.sort_by(sort_entries_by_quota);
        let names2: Vec<&str> = e2.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names2, vec!["amara", "Bella"]);
    }

    #[test]
    fn skor_kuota_dari_meta() {
        // bucket per-model: total jumlah persen
        let penuh = serde_json::json!({ "lastBuckets": [
            { "name": "GLM-5.4", "percent": 100.0 },
            { "name": "GLM-5.3-Flash", "percent": 100.0 }
        ]});
        assert_eq!(meta_quota_score(&Some(penuh)), Some(200.0));
        // sebagian terpakai
        let sisa = serde_json::json!({ "lastBuckets": [
            { "name": "GLM-5.4", "percent": 75.0 },
            { "name": "GLM-5.3-Flash", "percent": 0.0 }
        ]});
        assert_eq!(meta_quota_score(&Some(sisa)), Some(75.0));
        // fallback lastPercent versi lama
        assert_eq!(meta_quota_score(&Some(serde_json::json!({ "lastPercent": 42.0 }))), Some(42.0));
        // belum ada plan (null/kosong) -> None -> paling bawah
        assert_eq!(meta_quota_score(&Some(serde_json::json!({ "lastPercent": null, "lastModels": [] }))), None);
        assert_eq!(meta_quota_score(&None), None);
        // lastPercent null = server bilang tidak ada plan: lastBuckets basi
        // dari plan lama TIDAK boleh menaikkan akun ke tengah daftar
        let basi = serde_json::json!({
            "lastPercent": null,
            "lastModels": [],
            "lastBuckets": [ { "name": "GLM-5.4", "percent": 100.0 } ]
        });
        assert_eq!(meta_quota_score(&Some(basi)), None);
    }

    #[test]
    fn alasan_tanpa_identitas_membedakan_tanpa_data_dan_tak_terdekrip() {
        let kosong = serde_json::json!({ "zcodejwttoken": "enc:v1:x" });
        assert!(alasan_tanpa_identitas(kosong.as_object().unwrap()).contains("belum login"));
        let ada = serde_json::json!({ "oauth:zai:user_info": "enc:v1:x" });
        assert!(alasan_tanpa_identitas(ada.as_object().unwrap()).contains("kunci PC"));
    }
}
