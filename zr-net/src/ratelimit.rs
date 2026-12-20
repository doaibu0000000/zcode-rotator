//! Token bucket per host + penyesuaian adaptif pada 429/503.
//!
//! - `acquire()` menunggu token (backpressure laju kirim).
//! - `penalize()` dipanggil saat 429/503: laju dipotong dua, kirim diblokir
//!   selama `Retry-After` (dibatasi 60 detik).
//! - `reward()` dipanggil pada respons sukses: setelah rentetan sukses, laju
//!   naik perlahan menuju batas yang dikonfigurasi.
//!
//! Registry membuat limiter adaptif otomatis untuk host yang menerima 429/503
//! meski tidak dikonfigurasi eksplisit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Bucket token satu host.
pub struct HostLimiter {
    inner: Mutex<LimiterState>,
    base_rps: f64,
    burst: f64,
    floor_rps: f64,
}

struct LimiterState {
    tokens: f64,
    last_refill: Instant,
    rate: f64,
    blocked_until: Option<Instant>,
    successes: u32,
}

/// Jumlah sukses beruntun sebelum laju naik lagi.
const RECOVERY_SUCCESS_STREAK: u32 = 64;
/// Batas blokir dari Retry-After agar satu host lambat tidak membekukan seluruh worker.
const MAX_BLOCK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub struct LimiterSnapshot {
    pub rate_rps: f64,
    pub blocked_ms: u64,
}

impl HostLimiter {
    pub fn new(base_rps: f64, burst: u32) -> Self {
        let base = if base_rps.is_finite() && base_rps > 0.0 {
            base_rps
        } else {
            1.0
        };
        Self {
            inner: Mutex::new(LimiterState {
                tokens: burst.max(1) as f64,
                last_refill: Instant::now(),
                rate: base,
                blocked_until: None,
                successes: 0,
            }),
            base_rps: base,
            burst: burst.max(1) as f64,
            // Lantai adaptif: jangan pernah lebih lambat dari 2% konfigurasi (min 0.2 rps).
            floor_rps: (base * 0.02).max(0.2),
        }
    }

    fn refill(&self, st: &mut LimiterState) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(st.last_refill);
        if dt > Duration::ZERO {
            // Isi ulang hingga batas burst bucket.
            st.tokens = (st.tokens + st.rate * dt.as_secs_f64()).min(self.burst);
            st.last_refill = now;
        }
    }

    /// Tunggu hingga satu token tersedia. Tidak pernah gagal.
    pub async fn acquire(&self) {
        loop {
            // Tahap 1: blokir eksplisit dari Retry-After.
            let block = {
                let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                self.refill(&mut st);
                match st.blocked_until {
                    Some(until) if until > Instant::now() => Some(until - Instant::now()),
                    _ => {
                        st.blocked_until = None;
                        None
                    }
                }
            };
            if let Some(d) = block {
                tokio::time::sleep(d).await;
                continue;
            }
            // Tahap 2: tunggu token terisi. Lock dilepas sebelum sleep.
            let wait = {
                let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if st.tokens >= 1.0 {
                    st.tokens -= 1.0;
                    None
                } else {
                    let rate = st.rate.max(0.01);
                    Some(Duration::from_secs_f64(
                        ((1.0 - st.tokens) / rate).min(1.0),
                    ))
                }
            };
            match wait {
                None => return,
                Some(d) => tokio::time::sleep(d).await,
            }
        }
    }

    /// Host menerima 429/503: potong laju + blokir sesuai Retry-After.
    pub(crate) fn penalize(&self, retry_after: Option<Duration>) {
        let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.refill(&mut st);
        st.rate = (st.rate * 0.5).max(self.floor_rps);
        st.tokens = 0.0;
        st.successes = 0;
        let block = retry_after.unwrap_or(Duration::from_secs(1)).min(MAX_BLOCK);
        st.blocked_until = Some(Instant::now() + block);
    }

    /// Respons sukses: setelah rentetan sukses, laju naik menuju batas dasar.
    pub(crate) fn reward(&self) {
        let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.successes += 1;
        if st.successes >= RECOVERY_SUCCESS_STREAK && st.rate < self.base_rps {
            st.rate = (st.rate * 1.5).min(self.base_rps);
            st.successes = 0;
        }
    }

    pub fn snapshot(&self) -> LimiterSnapshot {
        let st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        LimiterSnapshot {
            rate_rps: st.rate,
            blocked_ms: st
                .blocked_until
                .map(|u| u.saturating_duration_since(Instant::now()).as_millis() as u64)
                .unwrap_or(0),
        }
    }
}

/// Registry limiter per host. Aman dipakai lintas task (Arc di dalam).
pub struct LimiterRegistry {
    map: Mutex<HashMap<String, Arc<HostLimiter>>>,
    adaptive_default_rps: f64,
    adaptive_burst: u32,
}

impl LimiterRegistry {
    pub(crate) fn new(adaptive_default_rps: f64, adaptive_burst: u32) -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            adaptive_default_rps,
            adaptive_burst,
        }
    }

    /// Handle limiter untuk host: limiter eksplisit bila dikonfigurasi,
    /// atau limiter adaptif yang sudah ada (dibuat oleh `penalize`).
    pub(crate) fn acquire_handle(
        &self,
        host: &str,
        max_rps: Option<f64>,
        burst: Option<u32>,
    ) -> Option<Arc<HostLimiter>> {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(rps) = max_rps {
            return Some(
                map.entry(host.to_string())
                    .or_insert_with(|| Arc::new(HostLimiter::new(rps, burst.unwrap_or(16))))
                    .clone(),
            );
        }
        map.get(host).cloned()
    }

    /// Dipanggil saat 429/503 — membuat limiter adaptif bila belum ada.
    pub(crate) fn penalize(&self, host: &str, retry_after: Option<Duration>) {
        let limiter = {
            let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
            map.entry(host.to_string())
                .or_insert_with(|| {
                    Arc::new(HostLimiter::new(
                        self.adaptive_default_rps,
                        self.adaptive_burst,
                    ))
                })
                .clone()
        };
        limiter.penalize(retry_after);
    }

    pub(crate) fn reward(&self, host: &str) {
        if let Some(l) = self
            .map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(host)
            .cloned()
        {
            l.reward();
        }
    }

    /// Snapshot laju adaptif host (untuk metrik/diagnostik).
    pub fn snapshot(&self, host: &str) -> Option<LimiterSnapshot> {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(host)
            .map(|l| l.snapshot())
    }

    /// Hapus semua limiter (dipakai ulang otomatis sesuai konfigurasi).
    pub fn clear(&self) {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn burst_then_refill_then_block() {
        // 10 rps, burst 5 → 5 permit instan, ke-6 menunggu ~100 ms.
        let lim = HostLimiter::new(10.0, 5);
        for _ in 0..5 {
            lim.acquire().await;
        }
        let t0 = Instant::now();
        lim.acquire().await;
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(60) && elapsed <= Duration::from_millis(400),
            "permit ke-6 seharusnya menunggu refill, dapat {elapsed:?}"
        );

        // Penalize: rate 10 → 5 rps, diblokir 1 detik (tanpa Retry-After).
        lim.penalize(None);
        let t1 = Instant::now();
        lim.acquire().await;
        assert!(t1.elapsed() >= Duration::from_millis(900));
        let snap = lim.snapshot();
        assert!((snap.rate_rps - 5.0).abs() < 0.01);
    }

    #[tokio::test]
    async fn adaptive_floor_and_recovery() {
        let lim = HostLimiter::new(100.0, 100);
        // Penalize berulang tidak boleh turun di bawah lantai.
        for _ in 0..20 {
            lim.penalize(None);
        }
        let snap = lim.snapshot();
        assert!(snap.rate_rps >= 2.0, "laju di bawah lantai: {}", snap.rate_rps);

        // Recovery setelah rentetan sukses.
        for _ in 0..RECOVERY_SUCCESS_STREAK {
            lim.reward();
        }
        let snap = lim.snapshot();
        assert!(snap.rate_rps > 2.0, "laju tidak naik: {}", snap.rate_rps);
    }

    #[test]
    fn registry_creates_adaptive_limiter() {
        let reg = LimiterRegistry::new(50.0, 10);
        assert!(reg.snapshot("a.example").is_none());
        reg.penalize("a.example", Some(Duration::from_secs(1)));
        let snap = reg.snapshot("a.example").unwrap();
        // Limiter adaptif dibuat dengan default 50 rps, lalu penalti pertama
        // memotongnya menjadi setengah.
        assert!((snap.rate_rps - 25.0).abs() < 0.01);
        assert!(snap.blocked_ms > 0);
    }
}
