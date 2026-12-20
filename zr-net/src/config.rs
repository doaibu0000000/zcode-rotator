//! Konfigurasi klien: nilai default global + override per host.
//!
//! Override per host dicocokkan exact-match dulu, lalu suffix terpanjang
//! (`"example.com"` cocok untuk `"api.example.com"`).

use std::collections::HashMap;
use std::time::Duration;

/// Konfigurasi hedged request (duplicate GET).
///
/// PERHATIAN: hedging menggandakan beban ke server pihak ketiga. Matikan
/// (`enabled = false` atau override `HostConfig::hedge_enabled = Some(false)`)
/// untuk host yang ketat rate limit-nya.
#[derive(Debug, Clone)]
pub struct HedgeConfig {
    pub enabled: bool,
    /// Jeda sebelum duplikat dikirim.
    pub delay: Duration,
    /// Jumlah duplikat maksimal per request (0 = hedging mati).
    pub max_duplicates: u32,
}

impl Default for HedgeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            delay: Duration::from_millis(400),
            max_duplicates: 1,
        }
    }
}

/// Override perilaku untuk satu host. Semua field opsional; `None` = ikut global.
#[derive(Debug, Clone, Default)]
pub struct HostConfig {
    /// Batas laju (token bucket) untuk host ini.
    pub max_rps: Option<f64>,
    /// Burst token bucket.
    pub burst: Option<u32>,
    pub hedge_enabled: Option<bool>,
    pub hedge_delay_ms: Option<u64>,
    /// Kompresi body request brotli — default mati, hanya aktif untuk host
    /// yang dinyatakan mendukungnya.
    pub brotli_request: Option<bool>,
    /// Izinkan cache respons untuk host ini.
    pub cache_enabled: Option<bool>,
    pub max_retries: Option<u32>,
    pub attempt_timeout_ms: Option<u64>,
    pub follow_redirects: Option<bool>,
    /// Jumlah Range request paralel untuk unduhan besar dari host ini.
    /// Jaga tetap kecil untuk server pihak ketiga (lihat catatan di `download`).
    pub download_parts: Option<usize>,
}

/// Konfigurasi global klien.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Batas waktu seluruh siklus request (termasuk retry). `total_timeout` nol
    /// akan dinonaktifkan otomatis oleh penelepon (lihat `send`).
    pub total_timeout: Duration,
    /// Timeout per percobaan (sampai header respons selesai) — dibuat pendek agar
    /// retry cepat.
    pub attempt_timeout: Duration,
    pub connect_timeout: Duration,
    pub max_retries: u32,
    pub retry_base: Duration,
    pub retry_max: Duration,
    pub max_redirects: usize,
    pub hedge: HedgeConfig,
    /// Batas request aktif global (semaphore) — sumber backpressure.
    pub max_concurrency: usize,
    /// Jumlah shard klien / koneksi HTTP/2 per host; distribusi round-robin.
    pub shards: usize,
    pub pool_idle_timeout: Duration,
    pub pool_max_idle_per_host: usize,
    /// Window HTTP/2 diperbesar (default hyper 65 KiB / 1 MiB terlalu kecil
    /// untuk throughput tinggi).
    pub h2_stream_window: u32,
    pub h2_conn_window: u32,
    pub h2_adaptive_window: bool,
    pub h2_keepalive_interval: Option<Duration>,
    pub h2_keepalive_timeout: Duration,
    pub dns_ttl: Duration,
    pub tcp_keepalive: Option<Duration>,
    /// Proxy HTTP/CONNECT untuk SEMUA request client ini
    /// (`http://host:port` atau `http://user:pass@host:port`). Tujuan
    /// https ditunnel lewat CONNECT (TLS ujung-ke-ujung di dalam tunnel);
    /// nama host tujuan diselesaikan oleh proxy. `None` = langsung.
    pub proxy: Option<String>,
    /// Nilai header Accept-Encoding yang dikirim (satu-satunya header tambahan
    /// yang kita sisipkan otomatis — header dibuat seminimal mungkin).
    pub accept_encoding: String,
    pub cache_max_entries: usize,
    pub cache_body_max_bytes: usize,
    /// Batas laju awal saat host belum dikonfigurasi tetapi menerima 429/503.
    pub adaptive_default_rps: f64,
    pub adaptive_burst: u32,
    pub download_parts: usize,
    /// Unduhan di bawah ukuran ini tidak dipecah (hemat request).
    pub download_min_parallel_bytes: u64,
    pub host_overrides: HashMap<String, HostConfig>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            total_timeout: Duration::from_secs(30),
            attempt_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(5),
            max_retries: 2,
            retry_base: Duration::from_millis(100),
            retry_max: Duration::from_secs(5),
            max_redirects: 5,
            hedge: HedgeConfig::default(),
            max_concurrency: 256,
            shards: 4,
            pool_idle_timeout: Duration::from_secs(90),
            pool_max_idle_per_host: 64,
            h2_stream_window: 2 * 1024 * 1024,
            h2_conn_window: 4 * 1024 * 1024,
            h2_adaptive_window: true,
            h2_keepalive_interval: Some(Duration::from_secs(30)),
            h2_keepalive_timeout: Duration::from_secs(10),
            dns_ttl: Duration::from_secs(300),
            tcp_keepalive: Some(Duration::from_secs(60)),
            proxy: None,
            accept_encoding: String::from("br, zstd, gzip"),
            cache_max_entries: 1024,
            cache_body_max_bytes: 1024 * 1024,
            adaptive_default_rps: 200.0,
            adaptive_burst: 50,
            download_parts: 8,
            download_min_parallel_bytes: 8 * 1024 * 1024,
            host_overrides: HashMap::new(),
        }
    }
}

impl ClientConfig {
    /// Daftarkan override untuk satu host (dicocokkan lowercase).
    pub fn set_host(&mut self, host: &str, cfg: HostConfig) {
        self.host_overrides
            .insert(host.to_ascii_lowercase(), cfg);
    }

    pub(crate) fn host_for(&self, host: &str) -> Option<&HostConfig> {
        if let Some(h) = self.host_overrides.get(host) {
            return Some(h);
        }
        // Suffix match terpanjang: api.example.com <- example.com
        let mut best: Option<&String> = None;
        for key in self.host_overrides.keys() {
            if host.len() > key.len()
                && host.ends_with(key.as_str())
                && host.as_bytes()[host.len() - key.len() - 1] == b'.'
                && best.is_none_or(|b| key.len() > b.len())
            {
                best = Some(key);
            }
        }
        best.and_then(|k| self.host_overrides.get(k))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_matching_exact_then_suffix() {
        let mut cfg = ClientConfig::default();
        cfg.set_host(
            "example.com",
            HostConfig {
                max_rps: Some(10.0),
                ..HostConfig::default()
            },
        );
        cfg.set_host(
            "api.example.com",
            HostConfig {
                max_rps: Some(99.0),
                ..HostConfig::default()
            },
        );

        assert!(cfg.host_for("api.example.com").is_some());
        assert_eq!(cfg.host_for("api.example.com").unwrap().max_rps, Some(99.0));
        assert_eq!(cfg.host_for("www.example.com").unwrap().max_rps, Some(10.0));
        assert_eq!(cfg.host_for("example.com").unwrap().max_rps, Some(10.0));
        assert!(cfg.host_for("notexample.com").is_none());
        assert!(cfg.host_for("other.org").is_none());
    }
}
