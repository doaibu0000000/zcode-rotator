//! Metrik real-time: total request, rps (jendela 1 detik), latensi p50/p95/p99
//! (ring buffer atomik, tanpa lock di hot path), error, retry, hedging, cache hit.
//!
//! Hot path hanya `fetch_add`/`store` Relaxed — aman dipanggil dari ratusan ribu
//! request per detik. Snapshot dibangun saat dibaca (oleh reporter UI yang
//! berjalan tiap 16–50 ms, lihat `HttpClient::spawn_metrics_reporter`).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http::StatusCode;
use tokio::sync::mpsc;

/// Ukuran ring latensi — harus pangkat dua.
const LAT_RING: usize = 16_384;
/// 10 bucket x 100 ms = jendela rps 1 detik.
const RPS_BUCKETS: usize = 10;

#[derive(Debug, Clone, Default)]
pub struct MetricsSnapshot {
    pub requests_total: u64,
    pub rps: f64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub avg_us: f64,
    pub ok_2xx: u64,
    pub ok_3xx: u64,
    pub err_4xx: u64,
    pub err_5xx: u64,
    pub errors: u64,
    pub retries: u64,
    pub hedged: u64,
    pub cache_hits: u64,
    pub in_flight: u64,
    pub elapsed: Duration,
}

pub struct Metrics {
    started: Instant,
    requests: AtomicU64,
    ok_2xx: AtomicU64,
    ok_3xx: AtomicU64,
    err_4xx: AtomicU64,
    err_5xx: AtomicU64,
    errors: AtomicU64,
    retries: AtomicU64,
    hedged: AtomicU64,
    cache_hits: AtomicU64,
    in_flight: AtomicU64,
    /// Latensi dalam nanosecond; 0 = slot kosong.
    lat_ns: Box<[AtomicU64]>,
    lat_cursor: AtomicUsize,
    rps_counts: [AtomicU64; RPS_BUCKETS],
    rps_gens: [AtomicU64; RPS_BUCKETS],
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

/// Guard gauge `in_flight`: turun otomatis saat drop (semua jalur return, termasuk `?`).
pub struct InFlightGuard {
    metrics: Arc<Metrics>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            requests: AtomicU64::new(0),
            ok_2xx: AtomicU64::new(0),
            ok_3xx: AtomicU64::new(0),
            err_4xx: AtomicU64::new(0),
            err_5xx: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            retries: AtomicU64::new(0),
            hedged: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
            in_flight: AtomicU64::new(0),
            lat_ns: (0..LAT_RING).map(|_| AtomicU64::new(0)).collect(),
            lat_cursor: AtomicUsize::new(0),
            rps_counts: std::array::from_fn(|_| AtomicU64::new(0)),
            rps_gens: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    pub fn in_flight_guard(self: &Arc<Self>) -> InFlightGuard {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard {
            metrics: self.clone(),
        }
    }

    pub fn record_request(&self) {
        self.requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_response(&self, status: StatusCode, latency: Duration, hedged: bool) {
        match status.as_u16() {
            200..=299 => self.ok_2xx.fetch_add(1, Ordering::Relaxed),
            300..=399 => self.ok_3xx.fetch_add(1, Ordering::Relaxed),
            400..=499 => self.err_4xx.fetch_add(1, Ordering::Relaxed),
            _ => self.err_5xx.fetch_add(1, Ordering::Relaxed),
        };
        if hedged {
            self.hedged.fetch_add(1, Ordering::Relaxed);
        }
        let ns = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
        let idx = self.lat_cursor.fetch_add(1, Ordering::Relaxed) & (LAT_RING - 1);
        self.lat_ns[idx].store(ns, Ordering::Relaxed);
        self.push_rps();
    }

    pub fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        self.push_rps();
    }

    pub fn record_retry(&self) {
        self.retries.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_hedged(&self) {
        self.hedged.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_cache_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    fn push_rps(&self) {
        let gen = now_unix_ms() / 100;
        let idx = (gen as usize) % RPS_BUCKETS;
        if self.rps_gens[idx].load(Ordering::Relaxed) != gen {
            self.rps_counts[idx].store(1, Ordering::Relaxed);
            self.rps_gens[idx].store(gen, Ordering::Relaxed);
        } else {
            self.rps_counts[idx].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Snapshot ring: salin latensi terisi, urutkan, ambil persentil.
    pub fn snapshot(&self) -> MetricsSnapshot {
        let mut samples: Vec<u64> = Vec::with_capacity(LAT_RING);
        let mut sum: u128 = 0;
        for slot in &self.lat_ns {
            let v = slot.load(Ordering::Relaxed);
            if v != 0 {
                sum += v as u128;
                samples.push(v);
            }
        }
        samples.sort_unstable();
        let pct = |q: f64| -> u64 {
            if samples.is_empty() {
                return 0;
            }
            // Floor: p50 dari 1..=100 adalah nilai ke-50 (bukan antara).
            let idx = (((samples.len() as f64) - 1.0) * q) as usize;
            samples[idx.min(samples.len() - 1)]
        };

        let now_gen = now_unix_ms() / 100;
        let mut rps = 0u64;
        for i in 0..RPS_BUCKETS {
            let g = self.rps_gens[i].load(Ordering::Relaxed);
            if now_gen >= g && now_gen - g < RPS_BUCKETS as u64 {
                rps += self.rps_counts[i].load(Ordering::Relaxed);
            }
        }

        let n = samples.len();
        MetricsSnapshot {
            requests_total: self.requests.load(Ordering::Relaxed),
            rps: rps as f64,
            p50_us: pct(0.50) / 1_000,
            p95_us: pct(0.95) / 1_000,
            p99_us: pct(0.99) / 1_000,
            avg_us: if n == 0 {
                0.0
            } else {
                (sum as f64 / n as f64) / 1_000.0
            },
            ok_2xx: self.ok_2xx.load(Ordering::Relaxed),
            ok_3xx: self.ok_3xx.load(Ordering::Relaxed),
            err_4xx: self.err_4xx.load(Ordering::Relaxed),
            err_5xx: self.err_5xx.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            retries: self.retries.load(Ordering::Relaxed),
            hedged: self.hedged.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            elapsed: self.started.elapsed(),
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Metrics {
    /// Task latar yang mengirim snapshot ter-batching ke channel (untuk UI).
    /// Interval UI yang wajar: 16–50 ms.
    pub fn spawn_reporter(
        self: &Arc<Self>,
        interval: Duration,
        tx: mpsc::Sender<MetricsSnapshot>,
    ) -> tokio::task::JoinHandle<()> {
        let metrics = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if tx.send(metrics.snapshot()).await.is_err() {
                    break;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_ordered_and_correct() {
        let m = Metrics::new();
        // Latensi 1..=100 us — p50 harus sekitar 50, p99 sekitar 99.
        for us in 1..=100u64 {
            m.record_response(StatusCode::OK, Duration::from_micros(us), false);
        }
        let snap = m.snapshot();
        assert_eq!(snap.p50_us, 50);
        assert_eq!(snap.p95_us, 95);
        assert_eq!(snap.p99_us, 99);
        assert!(snap.avg_us > 49.0 && snap.avg_us < 51.0);
        assert_eq!(snap.ok_2xx, 100);
    }

    #[test]
    fn rps_window_counts_recent() {
        let m = Metrics::new();
        for _ in 0..5 {
            m.record_response(StatusCode::OK, Duration::from_millis(1), false);
        }
        let snap = m.snapshot();
        assert_eq!(snap.rps, 5.0);
        assert_eq!(snap.requests_total, 0); // requests_total dihitung di record_request
        m.record_request();
        assert_eq!(m.snapshot().requests_total, 1);
    }
}
