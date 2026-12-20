// taillog.rs — mesin pemantau log ZCode (data kuota + deteksi kegagalan)
// port dari bagian "Mesin pemantau log ZCode" di zcode-rotator.js
use crate::cfg;
use crate::logging;
use chrono::TimeZone;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug)]
pub struct ModelPct {
    pub name: String,
    pub percent: Option<f64>,
}

/// Satu bucket kuota (persis tampilan aplikasi resmi: "GLM-5.3-Flash 59% · 08:00")
#[derive(Clone, Debug)]
pub struct BucketPct {
    pub name: String,
    pub percent: Option<f64>,
    pub reset_at: Option<i64>, // unix detik (period_end)
}

#[derive(Clone, Debug)]
pub struct Balance {
    pub percent: Option<f64>,
    pub models: Vec<ModelPct>,  // agregat per model (untuk ambang daemon)
    pub buckets: Vec<BucketPct>, // semua bucket terpisah (untuk tampilan)
    pub at: i64,
}

pub struct BalanceSummary {
    pub balance: Balance,
    pub age_min: i64,
}

fn tail_state() -> &'static Mutex<HashMap<String, u64>> {
    static T: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_balance_cell() -> &'static Mutex<Option<Balance>> {
    static L: OnceLock<Mutex<Option<Balance>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(None))
}

pub fn set_last_balance(b: Option<Balance>) {
    *last_balance_cell().lock().unwrap() = b;
}

pub fn last_balance() -> Option<Balance> {
    last_balance_cell().lock().unwrap().clone()
}

pub fn list_log_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in &cfg::cfg().zcode_log_dirs {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if name.ends_with(".log") || name.ends_with(".jsonl") {
                    out.push(e.path());
                }
            }
        }
    }
    // urutkan berdasar nama (nama ber-tanggal): file lama diproses dulu, hari
    // ini terakhir — data terbaru selalu yang menang saat seed
    out.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
    out
}

/// Baca tambahan baris log sejak kunjungan terakhir.
pub fn read_log_appends() -> Vec<String> {
    let mut lines = Vec::new();
    let mut state = tail_state().lock().unwrap();
    for f in list_log_files() {
        let Ok(st) = std::fs::metadata(&f) else { continue };
        let size = st.len();
        let key = f.to_string_lossy().to_string();
        let prev = *state.get(&key).unwrap_or(&size);
        let mut start = prev;
        if size < prev {
            start = 0; // file dirotasi
        }
        if size == start {
            state.insert(key.clone(), size);
            continue;
        }
        let Ok(mut fh) = std::fs::File::open(&f) else { continue };
        use std::io::{Read, Seek, SeekFrom};
        if fh.seek(SeekFrom::Start(start)).is_err() {
            continue;
        }
        let len = (size - start) as usize;
        let cap = len.min(8 * 1024 * 1024);
        let mut buf = vec![0u8; cap];
        if fh.read(&mut buf).is_err() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        for line in split_lines(&text) {
            if !line.trim().is_empty() {
                lines.push(line.to_string());
            }
        }
        state.insert(key.clone(), size);
    }
    lines
}

/// Agregasi respons balance (dari log maupun API) -> Option<Balance>.
/// Menghasilkan bucket terpisah (persis tampilan aplikasi) + agregat per model
/// untuk logika ambang daemon.
pub fn balance_from_object(obj: &Value) -> Option<Balance> {
    let balances = obj
        .get("balances")
        .and_then(|v| v.as_array())
        .or_else(|| obj.get("data").and_then(|d| d.get("balances")).and_then(|v| v.as_array()))?;
    struct Bucket {
        name: String,
        total: f64,
        remaining: f64,
        reset: Option<i64>,
    }
    let mut buckets: Vec<Bucket> = Vec::new();
    for b in balances {
        let pick = |k: &str| b.get(k).and_then(|v| v.as_str()).map(|s| s.to_string());
        let total = b.get("total_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if total <= 0.0 {
            continue;
        }
        buckets.push(Bucket {
            name: pick("show_name")
                .or_else(|| pick("entitlement_id"))
                .or_else(|| pick("plan_id"))
                .unwrap_or_else(|| String::from("plan")),
            total,
            remaining: b.get("remaining_units").and_then(|v| v.as_f64()).unwrap_or(0.0),
            reset: b
                .get("period_end")
                .and_then(|v| v.as_f64())
                .map(|f| f as i64)
                .filter(|t| *t > 0),
        });
    }
    if buckets.is_empty() {
        return None;
    }
    // tampilan: satu entri per bucket (urutan API dipertahankan)
    let bucket_pcts = buckets
        .iter()
        .map(|b| BucketPct {
            name: b.name.clone(),
            percent: Some(b.remaining / b.total * 100.0),
            reset_at: b.reset,
        })
        .collect();
    // agregasi per model (bucket dengan show_name sama dijumlahkan) — urutan
    // penyisipan dipertahankan seperti Map versi JS
    let mut by_model: Vec<(String, (f64, f64))> = Vec::new();
    for b in &buckets {
        if let Some(e) = by_model.iter_mut().find(|(n, _)| *n == b.name) {
            e.1.0 += b.total;
            e.1.1 += b.remaining;
        } else {
            by_model.push((b.name.clone(), (b.total, b.remaining)));
        }
    }
    let models = by_model
        .iter()
        .map(|(name, (total, remaining))| ModelPct {
            name: name.clone(),
            percent: if *total > 0.0 { Some(remaining / total * 100.0) } else { None },
        })
        .collect();
    let total: f64 = buckets.iter().map(|b| b.total).sum();
    let remaining: f64 = buckets.iter().map(|b| b.remaining).sum();
    Some(Balance {
        percent: if total > 0.0 { Some(remaining / total * 100.0) } else { None },
        models,
        buckets: bucket_pcts,
        at: logging::now_ms(),
    })
}

/// Tanda waktu baris log dari prefiksnya "[YYYY-MM-DD HH:MM:SS.mmm]" (waktu
/// LOKAL, format electron-log) -> epoch ms. Baris balance di log TIDAK memuat
/// identitas akun: satu file berisi baris akun lama dan baru berdampingan di
/// sekitar pergantian, sehingga tanda waktu baris adalah satu-satunya cara
/// membedakan milik siapa datanya. Tanpa prefiks yang dikenal -> None
/// (pemanggil memakai now_ms seperti dulu).
fn line_ts_ms(line: &str) -> Option<i64> {
    let rest = line.trim_start().strip_prefix('[')?;
    let end = rest.find(']')?;
    let naive = chrono::NaiveDateTime::parse_from_str(&rest[..end], "%Y-%m-%d %H:%M:%S%.f").ok()?;
    let dt = chrono::Local
        .from_local_datetime(&naive)
        .single()?;
    Some(dt.timestamp_millis())
}

/// Apakah data balance berasal dari SEBELUM pergantian akun terakhir?
/// Baris log yang lebih tua dari lastSwitchAt pasti milik akun sebelumnya —
/// menempelkannya ke akun aktif baru membuat kuotanya "berubah sendiri".
fn pre_switch(at_ms: i64, cutoff: Option<i64>) -> bool {
    match cutoff {
        Some(sw) => at_ms <= sw,
        None => false,
    }
}

/// Ambil satu objek JSON seimbang yang dimulai di posisi `start` (karakter '{').
/// Berhenti di '}' penutup yang cocok — tahan konten apa pun SETELAH JSON selesai
/// (format log baru menambahkan "logid" dsb. setelah objek, yang membuat
/// parse-sampai-akhir-baris versi lama selalu gagal di baris terbaru).
fn balanced_json_object(line: &str, start: usize) -> Option<&str> {
    let b = line.as_bytes();
    if b.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, &c) in b.iter().enumerate().skip(start) {
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&line[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Ambil data kuota terbaru dari log "billing/balance". Return None bila tidak ada.
///
/// JSON balance bisa berada di level atas (`{"balances":[...]}`) maupun terbungkus
/// (`{"data":{"balances":[...]},...,"code":0}`) dengan konten tambahan sesudahnya —
/// karena itu kandidat awal objek dicoba satu per satu dari kanan ke kiri dan
/// diekstrak berdasarkan keseimbangan kurung kurawal, bukan sampai akhir baris.
pub fn parse_balance_from_line(line: &str) -> Option<Balance> {
    let idx = line.find("\"balances\"")?;
    let bytes = line.as_bytes();
    let mut j = idx;
    loop {
        // cari '{"' pada posisi j-1..j (kandidat awal objek), mundur ke kiri
        while j > 0 && !(bytes[j] == b'"' && bytes[j - 1] == b'{') {
            j -= 1;
        }
        if j == 0 {
            return None;
        }
        let start = j - 1;
        if let Some(obj) = balanced_json_object(line, start) {
            if let Ok(v) = serde_json::from_str::<Value>(obj) {
                if let Some(mut bal) = balance_from_object(&v) {
                    // at = tanda waktu BARIS (bukan waktu parse): baris lama akun
                    // sebelum pergantian tidak boleh terlihat segar
                    if let Some(ts) = line_ts_ms(line) {
                        bal.at = ts;
                    }
                    return Some(bal);
                }
            }
        }
        if start == 0 {
            return None;
        }
        j = start - 1;
    }
}

pub fn scan_for_balance(lines: &[String]) {
    let cutoff = crate::store::last_switch_ms();
    let mut lb = last_balance_cell().lock().unwrap();
    for line in lines {
        if !line.contains("billing/balance") {
            continue;
        }
        if let Some(b) = parse_balance_from_line(line) {
            // baris dari sebelum pergantian akun terakhir = milik akun lama
            if pre_switch(b.at, cutoff) {
                continue;
            }
            if lb.as_ref().map_or(true, |old| b.at >= old.at) {
                *lb = Some(b);
            }
        }
    }
}

struct FailDetector {
    model_re: regex::Regex,
    fails: Vec<(String, regex::Regex)>,
}

fn fail_detector() -> &'static FailDetector {
    static D: OnceLock<FailDetector> = OnceLock::new();
    D.get_or_init(|| {
        let c = cfg::cfg();
        let model_re = regex::Regex::new(&c.model_event_pattern).expect("modelEventPattern tidak valid");
        let fails = c
            .fail_patterns
            .iter()
            .map(|p| {
                let re = regex::RegexBuilder::new(p)
                    .case_insensitive(true)
                    .build()
                    .unwrap_or_else(|_| regex::Regex::new("$^").unwrap());
                (p.clone(), re)
            })
            .collect();
        FailDetector { model_re, fails }
    })
}

/// (None = bukan baris gagal) — kembalikan pola yang cocok.
pub fn is_fail_line(line: &str) -> Option<String> {
    let d = fail_detector();
    if !d.model_re.is_match(line) {
        return None;
    }
    for (raw, re) in &d.fails {
        if re.is_match(line) {
            return Some(raw.clone());
        }
    }
    None
}

pub fn balance_summary() -> Option<BalanceSummary> {
    let lb = last_balance_cell().lock().unwrap().clone()?;
    let age_min = ((logging::now_ms() - lb.at) / 60000) as i64;
    Some(BalanceSummary { balance: lb, age_min })
}

/// Isi lastBalance dari log yang sudah ada (baca ekor 2 file log terbaru per direktori).
pub fn seed_balance_from_logs() {
    // Nama file log aplikasi memakai tanggal LOKAL dan dirotasi tengah malam
    // lokal — memfilter dengan tanggal UTC (seperti versi lama) melewatkan file
    // hari ini pada jam 00:00-07:00 WIB. Karena itu cukup ambil 2 file terbaru
    // per direktori berdasarkan nama; baris balance ditulis rutin sehingga
    // yang terbaru selalu di ujung file.
    let files = list_log_files();
    let mut last_per_dir: std::collections::HashMap<PathBuf, Vec<PathBuf>> = std::collections::HashMap::new();
    for f in &files {
        if let Some(dir) = f.parent() {
            let v = last_per_dir.entry(dir.to_path_buf()).or_default();
            v.push(f.clone());
            if v.len() > 2 {
                v.remove(0);
            }
        }
    }
    let mut cands: Vec<PathBuf> = last_per_dir.into_values().flatten().collect();
    cands.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
    // cukup baca EKOR file (2 MB): baris "billing/balance" ditulis rutin
    const TAIL: u64 = 2 * 1024 * 1024;
    // baris balance dari SEBELUM pergantian akun terakhir milik akun lama —
    // jangan sampai ditanam sebagai kuota akun baru (gejala: persentase
    // "berubah sendiri" tepat setelah switch)
    let cutoff = crate::store::last_switch_ms();
    for f in cands {
        let _ = (|| -> Option<()> {
            let size = std::fs::metadata(&f).ok()?.len();
            let content = if size > TAIL {
                use std::io::{Read, Seek, SeekFrom};
                let mut fh = std::fs::File::open(f).ok()?;
                fh.seek(SeekFrom::Start(size - TAIL)).ok()?;
                let mut buf = vec![0u8; TAIL as usize];
                fh.read(&mut buf).ok()?;
                String::from_utf8_lossy(&buf).to_string()
            } else {
                std::fs::read_to_string(f).ok()?
            };
            for line in split_lines(&content) {
                if line.contains("billing/balance") {
                    if let Some(b) = parse_balance_from_line(line) {
                        // baris dari sebelum pergantian akun terakhir = milik akun lama
                        if pre_switch(b.at, cutoff) {
                            continue;
                        }
                        let mut lb = last_balance_cell().lock().unwrap();
                        if lb.as_ref().map_or(true, |old| b.at >= old.at) {
                            *lb = Some(b);
                        }
                    }
                }
            }
            Some(())
        })();
    }
}

pub fn fmt_percent(p: Option<f64>) -> String {
    match p {
        None => String::from("  ? "),
        Some(p) => {
            if p.is_nan() {
                return String::from("  ? ");
            }
            // (p < 10 ? ' ' : '') + p.toFixed(0) + '%'  — persis versi JS
            let s = format!("{:.0}", p);
            if p < 10.0 {
                format!(" {}%", s)
            } else {
                format!("{}%", s)
            }
        }
    }
}

/// Persen bucket gaya aplikasi resmi: dibulatkan tanpa spasi ("59%", "0%")
pub fn fmt_bucket_pct(p: Option<f64>) -> String {
    match p {
        None => String::from("?"),
        Some(p) if p.is_nan() => String::from("?"),
        Some(p) => format!("{:.0}%", p),
    }
}

/// Baca bucket tampilan dari meta akun: utamakan lastBuckets (dengan reset),
/// cadangan lastModels (agregat versi lama, tanpa reset).
pub fn meta_buckets_from(meta: &Value) -> Option<Vec<BucketPct>> {
    if let Some(arr) = meta.get("lastBuckets").and_then(|v| v.as_array()) {
        let out: Vec<BucketPct> = arr
            .iter()
            .map(|x| BucketPct {
                name: x.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                percent: x.get("percent").and_then(|v| v.as_f64()),
                reset_at: x.get("resetAt").and_then(|v| v.as_i64()),
            })
            .filter(|b| !b.name.is_empty())
            .collect();
        if !out.is_empty() {
            return Some(out);
        }
    }
    let arr = meta.get("lastModels").and_then(|v| v.as_array())?;
    let out: Vec<BucketPct> = arr
        .iter()
        .map(|x| BucketPct {
            name: x.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            percent: x.get("percent").and_then(|v| v.as_f64()),
            reset_at: None,
        })
        .filter(|b| !b.name.is_empty())
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Susun bucket tiap baris menjadi bracket-per-bucket (`[Nama  42%]`) beserta
/// lebar kolom per posisi, sehingga bracket sejajar antar baris.
/// Kembalikan (brackets_per_baris, lebar_kolom).
pub fn layout_bucket_brackets(rows_buckets: &[Option<Vec<BucketPct>>]) -> (Vec<Option<Vec<String>>>, Vec<usize>) {
    let row_brackets: Vec<Option<Vec<String>>> = rows_buckets
        .iter()
        .map(|rb| {
            rb.as_ref().filter(|b| !b.is_empty()).map(|bs| {
                bs.iter()
                    .map(|x| format!("[{} {:>4}]", x.name, fmt_bucket_pct(x.percent)))
                    .collect()
            })
        })
        .collect();
    let n_cols = row_brackets.iter().filter_map(|v| v.as_ref()).map(|v| v.len()).max().unwrap_or(0);
    let mut col_w = vec![0usize; n_cols];
    for v in row_brackets.iter().flatten() {
        for (i, b) in v.iter().enumerate() {
            col_w[i] = col_w[i].max(b.chars().count());
        }
    }
    (row_brackets, col_w)
}

/// split(/\r?\n/) versi JS
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut end = i;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            out.push(&text[start..end]);
            start = i + 1;
        }
        i += 1;
    }
    let mut end = bytes.len();
    if end > start && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    out.push(&text[start..end]);
    out
}

// helper dipakai daemon: tulis sebagian meta akun aktif
pub fn meta_patch_balance(m: &Map<String, Value>, b: &Balance) -> Map<String, Value> {
    let mut patch = m.clone();
    patch.insert(String::from("lastPercent"), b.percent.map(|p| serde_json::json!(p)).unwrap_or(Value::Null));
    patch.insert(
        String::from("lastBalanceAt"),
        Value::String(chrono::DateTime::from_timestamp_millis(b.at).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).unwrap_or_default()),
    );
    patch.insert(
        String::from("lastModels"),
        Value::Array(
            b.models
                .iter()
                .map(|mo| {
                    let mut o = Map::new();
                    o.insert(String::from("name"), Value::String(mo.name.clone()));
                    o.insert(String::from("percent"), mo.percent.map(|p| serde_json::json!(p)).unwrap_or(Value::Null));
                    Value::Object(o)
                })
                .collect(),
        ),
    );
    // bucket terpisah untuk tampilan ala aplikasi resmi ("59% · 08:00")
    patch.insert(
        String::from("lastBuckets"),
        Value::Array(
            b.buckets
                .iter()
                .map(|bu| {
                    let mut o = Map::new();
                    o.insert(String::from("name"), Value::String(bu.name.clone()));
                    o.insert(String::from("percent"), bu.percent.map(|p| serde_json::json!(p)).unwrap_or(Value::Null));
                    o.insert(
                        String::from("resetAt"),
                        bu.reset_at.map(|t| serde_json::json!(t)).unwrap_or(Value::Null),
                    );
                    Value::Object(o)
                })
                .collect(),
        ),
    );
    patch
}
