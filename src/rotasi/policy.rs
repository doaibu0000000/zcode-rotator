// rotasi/policy.rs — Pemilihan kandidat, ranking kuota, hysteresis & klasifikasi log
use super::*;

// ---------- pemilihan akun (fungsi murni - diuji unit) ----------

pub struct Kandidat {
    pub nama: String,
    pub persen: Option<f64>, // persen kuota MODEL TERKUNCI dari cache meta
}

pub(super) fn norm_model(s: &str) -> String {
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
pub(super) fn persen_model_dari_balance(b: &taillog::Balance, model: &str) -> Option<f64> {
    let t = norm_model(model);
    b.models.iter().find(|m| norm_model(&m.name) == t).and_then(|m| m.percent)
}

/// Peringkat kandidat: 0 penuh, 1 di atas ambang, 2 masih >0 (di bawah
/// ambang), 3 tanpa data, 4 kosong.
pub(super) fn rank(p: Option<f64>, ambang: f64) -> u8 {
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
pub(super) fn baru_ditinggal(nama: &str, left: &[(String, i64, String)], now: i64, ambang: f64, persen: Option<f64>) -> bool {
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


pub(super) fn hash_line(line: &str) -> u64 {
    let mut h = DefaultHasher::new();
    line.trim().hash(&mut h);
    h.finish()
}

/// Baris log = EVENT MODEL (mulai ATAU selesai request - kuota hanya bisa
/// berubah pada momen ini): event CLI log `"event":"model.*"` (termasuk
/// `model.sdk.stream.completed` / `model.response.diagnostics` yang menyala
/// persis saat stream selesai), `"ttft.model.*"`, dan marker renderer `"model-request"`.
pub(super) fn line_aktivitas_model(line: &str) -> bool {
    line.contains("\"event\":\"model.")
        || line.contains("ttft.model.")
        || line.contains("model-request")
        || line.contains("model.request")
}

/// Baris log = REQUEST BARU BARU SAJA DIMULAI:
/// baik dari hook header renderer (`request.received` + `model-request`)
/// maupun dari log transport CLI (`ttft.model.fetch_started` / `model.request.started`).
pub(super) fn line_mulai_request(line: &str) -> bool {
    (line.contains("captcha-diagnostics") && line.contains("request.received") && line.contains("model-request"))
        || line.contains("ttft.model.fetch_started")
        || line.contains("\"event\":\"model.request.started\"")
}

/// Baris log = SATU STREAM MODEL SELESAI (dipakai untuk estimasi pemakaian
/// kuota saat sinyal lambat sehingga poll API timeout).
pub(super) fn line_selesai_stream(line: &str) -> bool {
    line.contains("model.sdk.stream.completed") || line.contains("model.response.diagnostics")
}

/// Estimasi pengurangan kuota realtime per baris log (mengatasi API
/// `/api/zcode/billing/balance` ZCode yang sering telat update 10-25 detik
/// saat sesi percakapan panjang).
pub(super) fn estimasi_burn_baris(line: &str) -> f64 {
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
pub(super) fn gagal_karena_kuota(line: &str) -> bool {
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
pub(super) fn gagal_auth(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("auth_failed") || l.contains("\"statuscode\":401")
}

const RESUME_401_JEDA_MS: i64 = 30 * 1000; // jeda minimal antar auto-continue turn 401

/// Klaim jatah auto-continue turn yang mati karena 401 sesaat: cukup sekali
/// per jendela jeda agar 401 beruntun tidak memicu klik "Lanjutkan" berulang.
pub(super) fn klaim_jatah_resume(now: i64) -> bool {
    static TERAKHIR: Mutex<i64> = Mutex::new(0);
    let mut t = TERAKHIR.lock().unwrap();
    if now - *t >= RESUME_401_JEDA_MS {
        *t = now;
        true
    } else {
        false
    }
}

pub(super) struct CobaOpsi {
    pub(super) alasan: String,
    pub(super) reaktif: bool,    // dipicu kegagalan kuota terkonfirmasi/token mati - lewati ambang & jaga manual
    pub(super) paksa: bool,      // verifikasi: lewati semua gate kecuali antrean rotasi
    pub(super) kering: bool,     // dry-run: hitung keputusan saja, tanpa mengubah apa pun
    pub(super) mid_stream: bool, // dipicu request BARU saat sisa <= 2%: gate = max(ambang, MID_STREAM_PCT)
}

pub(super) struct RingkasRotasi {
    pub(super) from: String,
    pub(super) to: String,
    pub(super) persen: Option<f64>,
    pub(super) di_bawah_ambang: bool,
}

/// Akun asal pergantian. Ok("") = akun yang login tidak tersimpan (boleh
/// ditinggal); Err = file live tak terbaca, pergantian ditahan.
pub(super) fn asal_rotasi(d: &store::DeteksiAktif) -> Result<String, String> {
    match d {
        store::DeteksiAktif::Dikenal(nama, _) => Ok(nama.clone()),
        store::DeteksiAktif::TakTersimpan => Ok(String::new()),
        store::DeteksiAktif::TakTerbaca(alasan) => Err(alasan.clone()),
    }
}

/// Nama akun asal untuk log dan riwayat: "?" bila akun lamanya tidak tersimpan.
pub(super) fn asal_tampil(aktif: &str) -> &str {
    if aktif.is_empty() {
        "?"
    } else {
        aktif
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
