//! Eksekusi massal: 100 ribu+ request paralel dengan batas konkurensi,
//! backpressure penuh via channel bounded, dan hasil dikirim ke consumer
//! tanpa menumpuk memori.
//!
//! Pola: producer (iterator spec) → channel spec bounded → N worker
//! (N = `max_concurrency`) → channel hasil bounded → consumer.
//! Penuhnya channel hasil otomatis memperlambat worker (backpressure).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::mpsc;

use crate::client::HttpClient;
use crate::error::Result;
use crate::spec::RequestSpec;

/// Satu hasil request massal.
#[derive(Debug, Clone)]
pub struct BulkResult {
    /// ID korelasi = urutan spec yang diberikan ke `send_many`.
    pub id: u64,
    /// Sukses = status 2xx (cache-hit dikembalikan sebagai 200 aslinya).
    pub ok: bool,
    pub status: Option<u16>,
    pub latency: Duration,
    pub attempts: u32,
    pub hedged: bool,
    pub body_len: u64,
    /// Hanya terisi bila spec `include_body(true)`.
    pub body: Option<Bytes>,
    pub error: Option<String>,
}

/// Ringkasan akhir batch.
#[derive(Debug, Clone)]
pub struct BulkSummary {
    pub submitted: u64,
    pub completed: u64,
    pub ok: u64,
    pub failed: u64,
    pub elapsed: Duration,
    pub rps: f64,
    /// true bila consumer berhenti lebih awal sehingga sebagian spec tidak diproses.
    pub cancelled: bool,
}

#[derive(Default)]
struct Counters {
    completed: AtomicU64,
    ok: AtomicU64,
    failed: AtomicU64,
}

/// Kapasitas antrean spec antar worker.
const SPEC_QUEUE: usize = 1024;

impl HttpClient {
    /// 11+20) Kirim banyak request paralel dengan batas konkurensi
    /// `ClientConfig::max_concurrency`; hasil mengalir lewat `results`
    /// (mpsc bounded — consumer yang menentukan laju).
    pub async fn send_many<I>(
        &self,
        specs: I,
        results: mpsc::Sender<BulkResult>,
    ) -> Result<BulkSummary>
    where
        I: IntoIterator<Item = RequestSpec> + Send + 'static,
        I::IntoIter: Send,
    {
        let started = Instant::now();
        let counters = Arc::new(Counters::default());
        let workers = self.max_concurrency().max(1);

        let (spec_tx, spec_rx) = mpsc::channel::<RequestSpec>(SPEC_QUEUE);
        let spec_rx = Arc::new(tokio::sync::Mutex::new(spec_rx));

        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let weak = self.weak();
            let rx = spec_rx.clone();
            let tx = results.clone();
            let cnt = counters.clone();
            handles.push(tokio::spawn(worker_loop(weak, rx, tx, cnt)));
        }

        // Producer: beri ID berurutan, dorong ke antrean (bounded → backpressure).
        let (producer_tx, producer_rx) = tokio::sync::oneshot::channel::<u64>();
        tokio::spawn(async move {
            let mut produced = 0u64;
            for mut spec in specs {
                spec.id = produced;
                produced += 1;
                if spec_tx.send(spec).await.is_err() {
                    break; // worker semua sudah berhenti
                }
            }
            drop(spec_tx);
            let _ = producer_tx.send(produced);
        });
        let submitted = producer_rx.await.unwrap_or(0);

        for handle in handles {
            let _ = handle.await;
        }

        let completed = counters.completed.load(Ordering::Relaxed);
        let ok = counters.ok.load(Ordering::Relaxed);
        let failed = counters.failed.load(Ordering::Relaxed);
        let elapsed = started.elapsed();
        Ok(BulkSummary {
            submitted,
            completed,
            ok,
            failed,
            rps: if elapsed.as_secs_f64() > 0.0 {
                completed as f64 / elapsed.as_secs_f64()
            } else {
                0.0
            },
            elapsed,
            cancelled: completed < submitted,
        })
    }
}

async fn worker_loop(
    weak: Weak<HttpClient>,
    rx: Arc<tokio::sync::Mutex<mpsc::Receiver<RequestSpec>>>,
    tx: mpsc::Sender<BulkResult>,
    counters: Arc<Counters>,
) {
    let Some(client) = weak.upgrade() else {
        return; // client sudah di-drop
    };
    loop {
        let spec = {
            let mut guard = rx.lock().await;
            guard.recv().await
        };
        let Some(spec) = spec else { break };
        let result = process_one(&client, spec).await;
        counters.completed.fetch_add(1, Ordering::Relaxed);
        if result.ok {
            counters.ok.fetch_add(1, Ordering::Relaxed);
        } else {
            counters.failed.fetch_add(1, Ordering::Relaxed);
        }
        // Channel bounded: penuh = consumer kalah cepat → worker tertahan.
        if tx.send(result).await.is_err() {
            break; // consumer ditutup
        }
    }
}

async fn process_one(client: &HttpClient, spec: RequestSpec) -> BulkResult {
    let id = spec.id;
    let include_body = spec.include_body;
    match client.send(spec).await {
        Ok(resp) => {
            let status = resp.status.as_u16();
            let latency = resp.latency;
            let attempts = resp.attempts;
            let hedged = resp.hedged;
            let ok = resp.is_success();
            let mut result = if include_body {
                match resp.bytes().await {
                    Ok(bytes) => BulkResult {
                        body_len: bytes.len() as u64,
                        body: Some(Bytes::from(bytes)),
                        ..blank(id, ok, status, latency, attempts, hedged)
                    },
                    Err(e) => BulkResult {
                        error: Some(e.to_string()),
                        ..blank(id, false, status, latency, attempts, hedged)
                    },
                }
            } else {
                // Drain agar koneksi kembali ke pool tanpa menyimpan body.
                let body_len = resp.drain().await.unwrap_or(0);
                BulkResult {
                    body_len,
                    error: if ok { None } else { Some(format!("status {status}")) },
                    ..blank(id, ok, status, latency, attempts, hedged)
                }
            };
            result.id = id;
            result
        }
        Err(e) => BulkResult {
            error: Some(e.to_string()),
            ..blank(id, false, 0, Duration::ZERO, 0, false)
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn blank(
    id: u64,
    ok: bool,
    status: u16,
    latency: Duration,
    attempts: u32,
    hedged: bool,
) -> BulkResult {
    BulkResult {
        id,
        ok,
        status: Some(status),
        latency,
        attempts,
        hedged,
        body_len: 0,
        body: None,
        error: None,
    }
}
