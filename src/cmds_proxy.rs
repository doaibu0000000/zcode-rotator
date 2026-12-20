// cmds_proxy.rs — POOL PROXY WEBSHARE (zr proxy list / cek / tambah)
//
// Kebijakan atas permintaan pemilik tool:
//  - SATU-SATUNYA sumber proxy = Webshare (dashboard.webshare.io), kurasi
//    sendiri oleh user — boleh ber-auth user:pass. Panen proxy gratis dari
//    daftar publik DIHAPUS TOTAL: tool ini tidak pernah lagi menarik proxy
//    dari website/daftar mana pun selain yang user tempelkan sendiri.
//  - Pool ini dipakai KHUSUS menu [4] "Buat akun baru" (rotasi IP per akun),
//    BUKAN secara global: fitur "proxy sistem" (satu IP untuk seluruh
//    Windows) sudah dihapus; klaim/referral/login selalu koneksi langsung.
//  - ROTASI IP: proxy yang UNTUNG membuat satu akun istirahat 24 jam penuh;
//    akun berikutnya otomatis menerima IP lain (jejak: proxy-usage.json).
//
// `zr proxy cek` menguji hidup/mati seluruh entri (CONNECT https +
// generate_204); yang mati dipangkas HANYA bila masih ada yang hidup. Semua
// trafik tool adalah HTTPS dengan validasi sertifikat, jadi isi lalu lintas
// tetap terenkripsi ujung-ke-ujung lewat proxy; yang terlihat operator proxy
// hanya tujuan (SNI) dan IP Anda saat itu.
use crate::cfg;
use crate::logging::{self, outln};
use crate::net;
use crate::store::{self, AResult};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

// Header format TEKS LAMA — dipertahankan persis agar header file proxy.txt
// lawas tetap dikenali (dan dibuang) saat migrasi/parsing fallback.
const FILE_HEADER: &str = "# proxy.txt — satu proxy per baris (host:port atau http://host:port)\n# Baris # = komentar. Bagian di antara penanda panen dikelola otomatis oleh:\n#   zr proxy cari  (panen + uji)   |   zr proxy cek  (pangkas yang mati)\n";
const MARK_BEGIN: &str = "# --- hasil panen zr proxy (otomatis) ---";
const MARK_END: &str = "# --- akhir hasil panen ---";

/// Grade kualitas latensi (ms) — label ringkas untuk `zr proxy cek`.
fn grade_of(lat: u64) -> &'static str {
    if lat < 1000 {
        "SUPER"
    } else if lat < 2000 {
        "CEPAT"
    } else if lat < 3500 {
        "OK"
    } else {
        "LAMBAT"
    }
}

/// Klien zr-net untuk satu proxy — konfigurasi uji: CONNECT saja, tanpa
/// retry/hedge (hasil mentah: hidup atau mati), timeout total ketat.
fn proxied_client(candidate: &str, attempt_secs: u64) -> Option<Arc<zr_net::HttpClient>> {
    let mut cfg = zr_net::config::ClientConfig {
        shards: 1,
        max_concurrency: 4,
        connect_timeout: Duration::from_secs(3),
        attempt_timeout: Duration::from_secs(attempt_secs),
        max_retries: 0,
        hedge: zr_net::config::HedgeConfig {
            enabled: false,
            ..zr_net::config::HedgeConfig::default()
        },
        ..zr_net::config::ClientConfig::default()
    };
    cfg.proxy = Some(format!("http://{}", candidate));
    Some(zr_net::HttpClient::new(cfg))
}

/// Uji satu proxy: CONNECT https + generate_204 — return latensi (ms).
async fn test_proxy(candidate: &str, sem: Arc<Semaphore>) -> Option<u64> {
    let _permit = sem.acquire().await.ok()?;
    let client = proxied_client(candidate, 5)?;
    let t0 = Instant::now();
    let resp = client
        .send(
            zr_net::RequestSpec::get("https://www.google.com/generate_204")
                .total_timeout(Duration::from_secs(5))
                .redirects(false),
        )
        .await
        .ok()?;
    if resp.status.as_u16() != 204 {
        return None;
    }
    let _ = resp.drain().await;
    Some(t0.elapsed().as_millis() as u64)
}

/// Gerbang cepat untuk buat: proxy ini bisa menjangkau tmail.pk? (sumber
/// email pendaftaran — proxy yang tidak menjangkaunya percuma untuk signup).
async fn tmail_ok_via(candidate: &str, sem: Arc<Semaphore>) -> bool {
    let _permit = match sem.acquire().await {
        Ok(p) => p,
        Err(_) => return false,
    };
    let Some(client) = proxied_client(candidate, 6) else {
        return false;
    };
    client
        .send(
            zr_net::RequestSpec::get("https://tmailgo.com/api/domains/list")
                .total_timeout(Duration::from_secs(6))
                .redirects(false),
        )
        .await
        .map(|r| r.status.as_u16() == 200)
        .unwrap_or(false)
}

pub async fn tmail_reachable_via(proxy: &str) -> bool {
    tmail_ok_via(proxy.trim_start_matches("http://"), Arc::new(Semaphore::new(1))).await
}

// ---------- gerbang cepat dengan cache (anti jeda antar-akun) ----------

/// Hasil gerbang tmail per proxy disimpan singkat (90 dtk): begitu satu akun
/// selesai signup-nya, gerbang untuk proxy "berikutnya" dipanaskan di latar
/// SELAGI finalisasi akun itu berjalan — jadi jendela akun berikutnya terbuka
/// seketika setelah akun tersimpan, tanpa menunggu pemeriksaan ulang.
fn gate_cache() -> &'static std::sync::Mutex<HashMap<String, (bool, i64)>> {
    static C: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (bool, i64)>>> =
        std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

const GATE_TTL_MS: i64 = 90_000;

/// Gerbang tmail.pk dengan cache 90 detik.
pub async fn tmail_gate_cached(proxy: &str) -> bool {
    let key = proxy.trim_start_matches("http://").to_string();
    if let Some((ok, at)) = gate_cache().lock().unwrap().get(&key).copied() {
        if logging::now_ms() - at < GATE_TTL_MS {
            return ok;
        }
    }
    let ok = tmail_ok_via(&key, Arc::new(Semaphore::new(1))).await;
    gate_cache().lock().unwrap().insert(key, (ok, logging::now_ms()));
    ok
}

/// Panaskan gerbang proxy "berikutnya" di latar — dipanggil begitu signup
/// satu akun sukses (browser akun itu baru saja tertutup dan finalisasi
/// mulai berjalan), supaya akun berikutnya langsung membuka jendelanya.
pub fn prewarm_next_gate() {
    let pool = manual_entries_any();
    let Some(next) = pick_ready_from(&pool, &[]) else { return };
    tokio::spawn(async move {
        tmail_gate_cached(&next).await;
    });
}

// ---------- penyimpanan pool ----------

/// Baca satu pool file: (entri manual murni, jumlah entri "panen" lama).
/// Format JSON {manual, panen}; fallback teks lama per-baris (bagian dalam
/// penanda panen = panen, di luar = manual). Entri dinormalisasi & di-dedupe.
fn read_pool_file_at(path: &std::path::Path) -> (Vec<String>, usize) {
    let manual: Vec<String>;
    let panen: usize;
    match std::fs::read_to_string(path) {
        Ok(text) => {
            if let Ok(j) = serde_json::from_str::<Value>(&text) {
                let arr = |k: &str| -> Vec<String> {
                    j.get(k)
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                manual = arr("manual");
                panen = arr("panen").len();
            } else {
                let (m, h) = parse_legacy_text(&text);
                manual = m;
                panen = h.len();
            }
        }
        Err(_) => return (Vec::new(), 0),
    }
    let mut out: Vec<String> = Vec::new();
    for l in manual {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') || t == MARK_BEGIN || t == MARK_END {
            continue;
        }
        let p = net::normalize_proxy(t);
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    (out, panen)
}

/// Parser format teks lama (satu proxy per baris + penanda panen) — dipakai
/// untuk membaca file backup lama dan saat migrasi ke JSON.
fn parse_legacy_text(text: &str) -> (Vec<String>, Vec<String>) {
    let mut manual: Vec<String> = Vec::new();
    let mut harvested: Vec<String> = Vec::new();
    let header_lines: std::collections::HashSet<&str> = FILE_HEADER.lines().map(str::trim).collect();
    let mut in_block = false;
    for line in text.lines() {
        let t = line.trim();
        if t == MARK_BEGIN {
            in_block = true;
            continue;
        }
        if t == MARK_END {
            in_block = false;
            continue;
        }
        if header_lines.contains(t) {
            continue; // header teks lama dibuang — tak diperlukan di JSON
        }
        if in_block {
            if !t.is_empty() && !t.starts_with('#') {
                harvested.push(t.to_string());
            }
        } else if !t.is_empty() {
            manual.push(line.to_string());
        }
    }
    (manual, harvested)
}

/// Tulis pool JSON: HANYA daftar manual (Webshare). Kunci "panen" tidak
/// ditulis lagi — proxy gratis sudah tidak dipakai tool ini.
fn write_manual_at(path: &std::path::Path, manual: &[String]) -> AResult<()> {
    let out = serde_json::to_string_pretty(&json!({
        "manual": manual,
    }))
    .unwrap_or_default();
    logging::ensure_dirs();
    store::atomic_write(path, &out)?;
    Ok(())
}

/// Entri kurasi Webshare user (dibaca segar dari proxy.json tiap kali
/// dipanggil). Ini SATU-SATUNYA sumber proxy tool ini.
pub fn manual_entries_any() -> Vec<String> {
    read_pool_file_at(&cfg::app_dir().join("proxy.json")).0
}

/// Pool untuk menu [4] "Buat akun baru" = daftar Webshare user, apa adanya.
pub fn load_pool() -> Vec<String> {
    manual_entries_any()
}

/// Tambah entri Webshare (host:port atau http://user:pass@host:port).
/// Duplikat dilewati. Return (ditambah, total).
pub fn add_manual_entries(new: &[String]) -> AResult<(usize, usize)> {
    let mut now = manual_entries_any();
    let mut added = 0usize;
    for raw in new {
        let t = net::normalize_proxy(raw.trim());
        if t.is_empty() {
            continue;
        }
        if !now.contains(&t) {
            now.push(t);
            added += 1;
        }
    }
    let total = now.len();
    write_manual_at(&cfg::app_dir().join("proxy.json"), &now)?;
    Ok((added, total))
}

/// Hapus entri ke-`idx` (1-based) dari daftar Webshare. Return entri yang
/// dihapus; None bila nomor tidak valid.
#[allow(dead_code)]
pub fn remove_manual_index(idx: usize) -> AResult<Option<String>> {
    let mut list = manual_entries_any();
    if idx == 0 || idx > list.len() {
        return Ok(None);
    }
    let target = list.remove(idx - 1);
    write_manual_at(&cfg::app_dir().join("proxy.json"), &list)?;
    Ok(Some(target))
}

// ---------- ROTASI IP: 1 akun sukses = 1 proxy istirahat 24 jam ----------
//
// Jejak pemakaian tiap proxy disimpan di store/proxy-usage.json:
//   used   = terakhir kali proxy ini UNTUNG membuat akun -> jeda 24 jam,
//   failed = terakhir kali proxy ini gagal dipakai  -> karantina 15 menit.
// Pemilihan otomatis ("IP berikutnya"): yang belum pernah dipakai duluan,
// lalu yang paling lama tidak dipakai; yang masih jeda/karantina dilewati.

const REST_MS: i64 = 24 * 3600 * 1000;
const QUARANTINE_MS: i64 = 15 * 60 * 1000;

#[derive(Clone, Copy, Default)]
pub struct UsageEntry {
    pub used: i64,
    pub failed: i64,
}

fn usage_path() -> std::path::PathBuf {
    cfg::store_dir().join("proxy-usage.json")
}

fn load_usage() -> HashMap<String, UsageEntry> {
    std::fs::read_to_string(usage_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|j| {
            j.as_object().map(|o| {
                o.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            UsageEntry {
                                used: v.get("used").and_then(|x| x.as_i64()).unwrap_or(0),
                                failed: v.get("failed").and_then(|x| x.as_i64()).unwrap_or(0),
                            },
                        )
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn save_usage(map: &HashMap<String, UsageEntry>) {
    // pangkas entri proxy yang sudah tidak ada di daftar, atau yang jeda
    // MAUPUN karantinanya sudah lama lewat — file tetap kecil selamanya
    let now = logging::now_ms();
    let pool: std::collections::HashSet<String> = manual_entries_any().into_iter().collect();
    let kept: serde_json::Map<String, Value> = map
        .iter()
        .filter(|(k, e)| {
            pool.contains(k.as_str())
                && (e.used > now - REST_MS || e.failed > now - QUARANTINE_MS)
        })
        .map(|(k, e)| (k.clone(), json!({ "used": e.used, "failed": e.failed })))
        .collect();
    logging::ensure_dirs();
    let out = serde_json::to_string_pretty(&Value::Object(kept)).unwrap_or_default();
    if let Err(e) = store::atomic_write(&usage_path(), &out) {
        logging::log_line("WARN", &format!("gagal menyimpan jejak pemakaian proxy: {}", e), false);
    }
}

/// Status satu proxy terhadap jeda 24 jam / karantina gagal.
#[derive(Clone, Copy, PartialEq)]
pub enum IpStatus {
    Siap,
    /// sisa jeda 24 jam (ms) setelah sukses membuat akun
    Jeda(i64),
    /// sisa karantina (ms) setelah kegagalan terakhir
    Karantina(i64),
}

fn status_at(p: &str, now: i64, usage: &HashMap<String, UsageEntry>) -> IpStatus {
    let e = usage.get(p).copied().unwrap_or_default();
    let rest = if e.used > 0 { REST_MS - (now - e.used) } else { 0 };
    let quar = if e.failed > 0 { QUARANTINE_MS - (now - e.failed) } else { 0 };
    if rest <= 0 && quar <= 0 {
        IpStatus::Siap
    } else if rest >= quar {
        IpStatus::Jeda(rest)
    } else {
        IpStatus::Karantina(quar)
    }
}

/// Inti murni pemilih "IP berikutnya" (dipakai unit test).
fn pick_ready_core(
    pool: &[String],
    skip: &[String],
    now: i64,
    usage: &HashMap<String, UsageEntry>,
) -> Option<String> {
    let mut cands: Vec<(i64, usize)> = Vec::new();
    for (i, p) in pool.iter().enumerate() {
        if skip.contains(p) {
            continue;
        }
        if status_at(p, now, usage) == IpStatus::Siap {
            // kunci urutan: used terkecil duluan (0 = belum pernah), seri -> urutan daftar
            cands.push((usage.get(p).map(|e| e.used).unwrap_or(0), i));
        }
    }
    cands
        .into_iter()
        .min_by_key(|(used, i)| (*used, *i))
        .map(|(_, i)| pool[i].clone())
}

/// Pilih "IP berikutnya" dari pool: proxy siap yang belum pernah dipakai
/// duluan, lalu yang paling lama tidak dipakai. `skip` = proxy yang sudah
/// dicoba pada putaran ini (gagal). None bila tidak ada yang siap.
pub fn pick_ready_from(pool: &[String], skip: &[String]) -> Option<String> {
    let now = logging::now_ms();
    let usage = load_usage();
    pick_ready_core(pool, skip, now, &usage)
}

/// Tandai proxy ini TELAH dipakai membuat satu akun sukses -> istirahat 24 jam.
pub fn mark_proxy_used(proxy: &str) {
    let key = net::normalize_proxy(proxy);
    if key.is_empty() {
        return;
    }
    let mut m = load_usage();
    let e = m.entry(key).or_default();
    e.used = logging::now_ms();
    e.failed = 0;
    save_usage(&m);
}

/// Tandai kegagalan terakhir -> karantina singkat supaya tidak dipilih-ulang
/// mentah di percobaan berikutnya.
pub fn mark_proxy_failed(proxy: &str) {
    let key = net::normalize_proxy(proxy);
    if key.is_empty() {
        return;
    }
    let mut m = load_usage();
    m.entry(key).or_default().failed = logging::now_ms();
    save_usage(&m);
}

/// Ringkasan pool untuk tampilan: (siap, total).
pub fn ready_snapshot() -> (usize, usize) {
    let pool = manual_entries_any();
    if pool.is_empty() {
        return (0, 0);
    }
    let now = logging::now_ms();
    let usage = load_usage();
    let siap = pool
        .iter()
        .filter(|p| status_at(p, now, &usage) == IpStatus::Siap)
        .count();
    (siap, pool.len())
}

/// Sisa waktu (ms) sampai proxy pertama tersedia kembali — None bila semua siap.
pub fn earliest_ready_in_ms() -> Option<i64> {
    let pool = manual_entries_any();
    let now = logging::now_ms();
    let usage = load_usage();
    pool.iter()
        .map(|p| status_at(p, now, &usage))
        .filter_map(|s| match s {
            IpStatus::Siap => None,
            IpStatus::Jeda(ms) | IpStatus::Karantina(ms) => Some(ms),
        })
        .min()
}

/// "13j 05m" / "42m" / "<1m" — sisa jeda/karantina untuk tampilan.
pub fn fmt_sisa(ms: i64) -> String {
    let m = ms / 60_000;
    if m >= 60 {
        format!("{}j {:02}m", m / 60, m % 60)
    } else if m >= 1 {
        format!("{}m", m)
    } else {
        String::from("<1m")
    }
}

/// Catat satu proxy Webshare gagal dipakai. Daftar ini milik user (berbayar)
/// — TIDAK PERNAH diubah/dibuang otomatis; kegagalan hanya dicatat (karantina
/// 15 menit) dan dilaporkan, pemanggil mencoba proxy berikutnya.
pub async fn note_proxy_failure(addr: &str) {
    mark_proxy_failed(addr);
    outln(&format!(
        "  [PROXY] {} gagal — dikarantina 15 menit; sisa {} proxy Webshare di daftar (kelola via menu [6]).",
        net::mask_proxy(addr),
        manual_entries_any().len()
    ));
}

/// Migrasi sekali saat start.
/// [1] proxy.txt/proxy.off.txt lama -> proxy.json (format JSON).
/// [2] era-Webshare: gabungkan entri manual proxy.json + proxy.off.json ke
///     proxy.json (sakelar on/off dihapus), BUANG semua entri "panen" gratis,
///     hapus proxy.off.json + metadata panenan lama.
pub fn migrate_legacy() {
    // [1] format teks lama -> JSON
    for (legacy, baru) in [("proxy.txt", "proxy.json"), ("proxy.off.txt", "proxy.off.json")] {
        let lpath = cfg::app_dir().join(legacy);
        let jpath = cfg::app_dir().join(baru);
        if !lpath.exists() || jpath.exists() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&lpath) else { continue };
        let (manual, harvested) = parse_legacy_text(&text);
        let mut now: Vec<String> = Vec::new();
        for m in manual {
            let p = net::normalize_proxy(m.trim());
            if !p.is_empty() && !now.contains(&p) {
                now.push(p);
            }
        }
        let _ = harvested; // proxy panenan tidak pernah dibawa ke era Webshare
        logging::ensure_dirs();
        if write_manual_at(&jpath, &now).is_ok() {
            let _ = std::fs::remove_file(&lpath);
            logging::log_line(
                "INFO",
                &format!("migrasi {} -> {} ({} entri manual)", legacy, baru, now.len()),
                false,
            );
        }
    }

    // [2] konsolidasi era-Webshare
    let on_path = cfg::app_dir().join("proxy.json");
    let off_path = cfg::app_dir().join("proxy.off.json");
    let (mut merged, panen_on) = read_pool_file_at(&on_path);
    let mut n_off = 0usize;
    if off_path.exists() {
        let (manual_off, _) = read_pool_file_at(&off_path);
        n_off = manual_off.len();
        for e in manual_off {
            if !merged.contains(&e) {
                merged.push(e);
            }
        }
        let _ = std::fs::remove_file(&off_path);
    }
    if on_path.exists() || n_off > 0 {
        let _ = write_manual_at(&on_path, &merged);
        if panen_on > 0 || n_off > 0 {
            logging::log_line(
                "INFO",
                &format!(
                    "pool proxy -> Webshare saja: {} entri ({} digabung dari proxy.off.json, {} proxy panenan gratis dibuang)",
                    merged.len(),
                    n_off,
                    panen_on
                ),
                false,
            );
        }
    }
    // metadata uji panenan lama tidak relevan lagi
    let _ = std::fs::remove_file(cfg::store_dir().join("proxy-meta.json"));
}

pub async fn cmd_proxy(args: &[String]) -> AResult<()> {
    let sub = args
        .first()
        .map(|s| s.as_str().to_lowercase())
        .unwrap_or_else(|| "list".to_string());
    match sub.as_str() {
        "list" | "daftar" => {
            let manual = manual_entries_any();
            if manual.is_empty() {
                outln("  Belum ada proxy Webshare tersimpan.");
                outln("  Tambahkan lewat menu [6], atau:");
                outln("  zr proxy tambah http://user:pass@host:port");
            } else {
                let now = logging::now_ms();
                let usage = load_usage();
                let siap = manual
                    .iter()
                    .filter(|p| status_at(p.as_str(), now, &usage) == IpStatus::Siap)
                    .count();
                outln(&format!(
                    "  Proxy Webshare tersimpan: {} ({} siap) — khusus menu [4];",
                    manual.len(),
                    siap
                ));
                outln("  1 akun sukses = 1 proxy istirahat 24 jam.");
                for (i, addr) in manual.iter().enumerate() {
                    let st = match status_at(addr, now, &usage) {
                        IpStatus::Siap => String::from("siap"),
                        IpStatus::Jeda(ms) => format!("jeda {} lagi", fmt_sisa(ms)),
                        IpStatus::Karantina(ms) => format!("karantina {} lagi", fmt_sisa(ms)),
                    };
                    outln(&format!("    [{:>3}] {}  ({})", i + 1, net::mask_proxy(addr), st));
                }
            }
            Ok(())
        }
        "tambah" | "add" => {
            let baru: Vec<String> = args
                .iter()
                .skip(1)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if baru.is_empty() {
                outln("  Pakai: zr proxy tambah <host:port | http://user:pass@host:port> ...");
                return Ok(());
            }
            match add_manual_entries(&baru) {
                Ok((added, total)) => {
                    outln(&format!("  [OK] {} proxy Webshare ditambahkan (total {}).", added, total));
                    outln("       Dipakai khusus menu [4] Buat akun baru.");
                }
                Err(e) => {
                    outln(&format!("  [x] Gagal menyimpan: {}", e));
                    logging::set_exit_code(1);
                }
            }
            Ok(())
        }
        "cek" | "check" | "uji" => proxy_cek().await,
        "cari" | "cari-proxy" | "harvest" | "off" | "mati" | "on" | "aktif" | "toggle" => {
            outln("  [i] Perintah ini sudah dihapus: sumber proxy sekarang HANYA Webshare");
            outln("      (kurasi sendiri) dan pool dipakai khusus menu [4] Buat akun baru.");
            outln("      Kelola daftarnya lewat menu [6] atau: zr proxy tambah / list / cek.");
            Ok(())
        }
        _ => {
            outln("  Pakai: zr proxy list | zr proxy cek | zr proxy tambah <proxy ...>");
            outln("  Sumber satu-satunya: Webshare (dashboard.webshare.io).");
            Ok(())
        }
    }
}

/// Uji hidup seluruh daftar Webshare; yang mati dipangkas HANYA bila masih
/// ada yang hidup (kalau semua mati, kemungkinan jaringan lokal yang sedang
/// bermasalah — daftar kurasi user tidak boleh lenyap karenanya).
async fn proxy_cek() -> AResult<()> {
    let manual = manual_entries_any();
    if manual.is_empty() {
        outln("  Belum ada proxy Webshare tersimpan — tambahkan lewat menu [6].");
        return Ok(());
    }
    let t0 = Instant::now();
    outln(&format!("  UJI {} proxy Webshare ...", manual.len()));
    let sem = Arc::new(Semaphore::new(64));
    let mut futs = Vec::new();
    for m in &manual {
        let c = m.trim_start_matches("http://").to_string();
        let s = sem.clone();
        futs.push(tokio::spawn(async move {
            let lat = test_proxy(&c, s).await;
            (c, lat)
        }));
    }
    let mut alive: HashMap<String, u64> = HashMap::new();
    for f in futs {
        if let Ok((addr, Some(lat))) = f.await {
            alive.insert(addr, lat);
        }
    }
    for m in &manual {
        let key = m.trim_start_matches("http://").to_string();
        match alive.get(&key) {
            Some(lat) => outln(&format!(
                "    [{}] {}  ({} ms)",
                grade_of(*lat),
                net::mask_proxy(m),
                lat
            )),
            None => outln(&format!("    [MATI] {}", net::mask_proxy(m))),
        }
    }
    if !alive.is_empty() && alive.len() < manual.len() {
        let kept: Vec<String> = manual
            .iter()
            .filter(|m| alive.contains_key(m.trim_start_matches("http://")))
            .cloned()
            .collect();
        let _ = write_manual_at(&cfg::app_dir().join("proxy.json"), &kept);
        outln(&format!(
            "  [OK] Hidup {} dari {} — yang mati dibuang dari daftar. ({:.1} detik)",
            alive.len(),
            manual.len(),
            t0.elapsed().as_secs_f32()
        ));
    } else {
        outln(&format!(
            "  [OK] Hidup {} dari {}. ({:.1} detik)",
            alive.len(),
            manual.len(),
            t0.elapsed().as_secs_f32()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn pool() -> Vec<String> {
        vec![
            String::from("http://a:1"),
            String::from("http://b:2"),
            String::from("http://c:3"),
        ]
    }

    #[test]
    fn yang_belum_pernah_dipakai_dipilih_duluan() {
        let mut u = HashMap::new();
        u.insert(
            String::from("http://a:1"),
            UsageEntry { used: 1000, failed: 0 },
        );
        // a baru saja untung membuat akun (jeda) -> b yang belum pernah dipakai
        assert_eq!(
            pick_ready_core(&pool(), &[], 2000, &u).as_deref(),
            Some("http://b:2")
        );
    }

    #[test]
    fn jeda_24_jam_dihormati_dan_selesai_tepat_waktu() {
        let mut u = HashMap::new();
        u.insert(
            String::from("http://b:2"),
            UsageEntry { used: 5000, failed: 0 },
        );
        let pool = vec![String::from("http://b:2")];
        // 1 ms sebelum 24 jam -> belum siap
        assert_eq!(pick_ready_core(&pool, &[], 5000 + REST_MS - 1, &u), None);
        // tepat 24 jam -> dianggap belum pernah dipakai lagi
        assert_eq!(
            pick_ready_core(&pool, &[], 5000 + REST_MS, &u).as_deref(),
            Some("http://b:2")
        );
    }

    #[test]
    fn karantina_gagal_dilewati() {
        let mut u = HashMap::new();
        u.insert(
            String::from("http://a:1"),
            UsageEntry { used: 0, failed: 1000 },
        );
        assert_eq!(
            pick_ready_core(&pool(), &[], 2000, &u).as_deref(),
            Some("http://b:2")
        );
        // setelah karantina lewat, a boleh dipilih lagi
        assert_eq!(
            pick_ready_core(&pool(), &[], 1000 + QUARANTINE_MS, &u).as_deref(),
            Some("http://a:1")
        );
    }

    #[test]
    fn yang_paling_lama_tidak_dipakai_dipilih() {
        let mut u = HashMap::new();
        u.insert(
            String::from("http://a:1"),
            UsageEntry { used: 1000, failed: 0 },
        );
        u.insert(
            String::from("http://b:2"),
            UsageEntry { used: 9000, failed: 0 },
        );
        let now = 9000 + REST_MS + 5; // jeda a dan b sudah lewat
        // c (belum pernah dipakai) dikecualikan -> antara a dan b, yang paling
        // lama tidak dipakai (a, used=1000) yang dipilih
        let skip = vec![String::from("http://c:3")];
        assert_eq!(
            pick_ready_core(&pool(), &skip, now, &u).as_deref(),
            Some("http://a:1")
        );
    }

    #[test]
    fn proxy_yang_sudah_dicoba_dilewati() {
        let u = HashMap::new();
        let skip = vec![String::from("http://a:1")];
        assert_eq!(
            pick_ready_core(&pool(), &skip, 0, &u).as_deref(),
            Some("http://b:2")
        );
    }
}
