//! Demo `zr-net`: GET, POST JSON, streaming NDJSON, unduhan besar paralel,
//! cache/retry/hedging, dan 100.000 request paralel dengan metrik real-time.
//!
//! Secara default demo menjalankan server lokal (127.0.0.1) supaya beban uji
//! tidak menghujat server pihak ketiga. Untuk mencoba ke server sungguhan:
//! `zr-net-demo --url https://api.example.com` (dan gunakan `--quick`).

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

mod demo;

use std::time::{Duration, Instant};

use mimalloc::MiMalloc;
use tokio::sync::mpsc;

use zr_net::bulk::BulkResult;
use zr_net::config::{ClientConfig, HostConfig};
use zr_net::download::DownloadOptions;
use zr_net::metrics::MetricsSnapshot;
use zr_net::{HttpClient, RequestSpec};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {    let args: Vec<String> = std::env::args().skip(1).collect();
    let quick = args.iter().any(|a| a == "--quick");
    let base_url = match args
        .iter()
        .position(|a| a == "--url")
        .and_then(|i| args.get(i + 1))
    {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => {
            let srv = demo::DemoServer::spawn().await;
            format!("http://{}", srv.addr)
        }
    };
    let bulk_n: usize = if quick { 10_000 } else { 100_000 };

    // --probe: diagnosis throughput (tangga konkurensi zr-net vs raw hyper-util).
    if args.iter().any(|a| a == "--probe") {
        return probe(&base_url).await;
    }

    let mut cfg = ClientConfig {
        max_concurrency: 512,
        shards: 8,
        ..ClientConfig::default()
    };
    // Hedging sengaja dimatikan untuk demo: pada beban saturasi (server lokal
    // kewalahan) setiap GET melewati jeda hedge → duplikat + pembatalan koneksi
    // massal. Hedging adalah alat tail-latency, bukan throughput.
    cfg.set_host(
        "localhost",
        HostConfig {
            hedge_enabled: Some(false),
            ..HostConfig::default()
        },
    );
    cfg.set_host(
        "127.0.0.1",
        HostConfig {
            hedge_enabled: Some(false),
            ..HostConfig::default()
        },
    );
    let client = HttpClient::new(cfg);

    println!("== zr-net demo | target: {base_url} | bulk: {bulk_n} request ==");
    println!();

    // [1] Warmup: pre-resolve DNS + satu koneksi hang per shard. Untuk https,
    // koneksi ke-2..N otomatis memakai TLS session resumption (session cache
    // rustls dibagi oleh semua shard).
    let w = client.warmup(base_url.as_str()).await?;
    println!(
        "[1] warmup           : {} entri DNS, {} koneksi hang",
        w.dns_entries, w.connections
    );

    // [2] GET sederhana.
    let resp = client
        .send(RequestSpec::get(base_url.as_str()))
        .await?;
    let status = resp.status;
    let latency = resp.latency;
    let attempts = resp.attempts;
    let body = resp.bytes().await?;
    println!(
        "[2] GET /            : {} ({} byte, {:?}, attempts={})",
        status,
        body.len(),
        latency,
        attempts
    );

    // [3] POST JSON + parse simd-json.
    let payload = serde_json::json!({ "user": "zr", "action": "login", "n": 42 });
    let resp = client
        .send(
            RequestSpec::post(format!("{base_url}/echo"))
                .json_body(&payload)?,
        )
        .await?;
    let status = resp.status;
    let echoed: serde_json::Value = resp.json().await?;
    println!(
        "[3] POST /echo       : {} | method={} body_len={} (simd-json)",
        status, echoed["method"], echoed["body_len"]
    );

    // [4] Streaming NDJSON: item pertama terbaca jauh sebelum body selesai.
    let resp = client
        .send(RequestSpec::get(format!("{base_url}/ndjson?n=400")))
        .await?;
    let mut nd = resp.ndjson();
    let t0 = Instant::now();
    let mut first_at = None;
    let mut count = 0u64;
    while let Some(v) = nd.next_json().await? {
        if first_at.is_none() {
            first_at = Some(t0.elapsed());
        }
        let _ = v["i"].as_i64();
        count += 1;
    }
    println!(
        "[4] NDJSON streaming : {count} item | item pertama setelah {:?} | total {:?}",
        first_at.unwrap_or_default(),
        t0.elapsed()
    );

    // [5] Cache ETag: request kedua disajikan dari cache (revalidasi 304).
    client
        .send(RequestSpec::get(format!("{base_url}/etag")).cache(true))
        .await?
        .bytes()
        .await?;
    let cached = client
        .send(RequestSpec::get(format!("{base_url}/etag")).cache(true))
        .await?;
    println!(
        "[5] Cache ETag       : from_cache={} x-cache={}",
        cached.from_cache,
        cached
            .headers
            .get("x-cache")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
    );

    // [6] Retry: dua 503 pertama ditoleransi dengan backoff+jitter.
    // MEMAKAI CLIENT TERPISAH: 503 membentuk limiter adaptif untuk host ini
    // (mekanisme anti rate-limit bekerja!), yang akan membatasi demo 100k
    // request di bawah jika memakai client utama.
    let retry_client = HttpClient::new(ClientConfig::default());
    let resp = retry_client
        .send(RequestSpec::get(format!("{base_url}/flaky")))
        .await?;
    println!(
        "[6] Retry (2x 503)   : {} setelah {} attempt",
        resp.status, resp.attempts
    );

    // [7] Unduhan besar 32 MB — Range paralel (8 part, tetap melewati limiter).
    let dest = std::env::temp_dir().join("zr-net-demo-big.bin");
    let rep = client
        .download_to(
            &format!("{base_url}/big?mb=32"),
            &dest,
            DownloadOptions::default(),
        )
        .await?;
    println!(
        "[7] Download 32 MB   : {} byte | parts={} paralel={} | {:.0} MB/s | {:?}",
        rep.bytes, rep.parts, rep.parallel, rep.mbps, rep.elapsed
    );
    let _ = std::fs::remove_file(&dest);

    // [8] 100.000 request paralel. Metrik dikirim ter-batching (di sini 250 ms;
    // API mendukung 16-50 ms untuk UI) dan hasil lewat mpsc bounded.
    let (mtx, mut mrx) = mpsc::channel::<MetricsSnapshot>(4);
    let reporter = client.spawn_metrics_reporter(Duration::from_millis(250), mtx);
    let ui = tokio::spawn(async move {
        while let Some(s) = mrx.recv().await {
            println!(
                "      [metrik] rps={:>8.0}  p50={:>5}us  p95={:>6}us  p99={:>6}us  in_flight={}  err={}",
                s.rps, s.p50_us, s.p95_us, s.p99_us, s.in_flight, s.errors
            );
        }
    });

    let (tx, mut rx) = mpsc::channel::<BulkResult>(2048);
    let consumer = tokio::spawn(async move {
        let mut ok = 0u64;
        let mut failed = 0u64;
        while let Some(r) = rx.recv().await {
            if r.ok {
                ok += 1;
            } else {
                failed += 1;
            }
        }
        (ok, failed)
    });

    let base = base_url.clone();
    let specs = (0..bulk_n).map(move |_| RequestSpec::get(base.as_str()));
    let summary = client.send_many(specs, tx).await?;
    let (ok, failed) = consumer.await?;
    println!(
        "[8] Bulk {bulk_n} request : submitted={} ok={ok} gagal={failed} | rps {:.0} | durasi {:?}",
        summary.submitted, summary.rps, summary.elapsed
    );

    reporter.abort();
    ui.abort();
    let snap = client.metrics().snapshot();
    println!();
    println!("== ringkasan metrik ==");
    println!(
        "   total={} rps={:.0} p50={}us p95={}us p99={}us avg={:.0}us err={} retry={} hedged={} cache_hit={}",
        snap.requests_total,
        snap.rps,
        snap.p50_us,
        snap.p95_us,
        snap.p99_us,
        snap.avg_us,
        snap.errors,
        snap.retries,
        snap.hedged,
        snap.cache_hits
    );
    Ok(())
}

/// Diagnosis throughput: tangga konkurensi via zr-net + pembanding raw hyper-util.
async fn probe(base_url: &str) -> Result<(), Box<dyn std::error::Error>> {
    println!("== probe throughput: {base_url} ==");
    for conc in [1usize, 8, 32, 128, 512] {
        let mut cfg = ClientConfig {
            max_concurrency: conc.max(1),
            shards: 4,
            total_timeout: Duration::from_secs(120),
            ..ClientConfig::default()
        };
        cfg.hedge.enabled = false;
        let c = HttpClient::new(cfg);
        let (tx, mut rx) = mpsc::channel::<BulkResult>(256);
        let consumer = tokio::spawn(async move {
            let mut ok = 0u64;
            while let Some(r) = rx.recv().await {
                if r.ok {
                    ok += 1;
                }
            }
            ok
        });
        let base = base_url.to_string();
        let specs = (0..2000).map(move |_| RequestSpec::get(base.as_str()));
        let summary = c.send_many(specs, tx).await?;
        let ok = consumer.await?;
        let snap = c.metrics().snapshot();
        println!(
            "zr-net   conc={:>3}: rps={:>7.0}  ok={}  p50={:>7}us  p95={:>8}us  p99={:>9}us",
            conc, summary.rps, ok, snap.p50_us, snap.p95_us, snap.p99_us
        );
    }

    // Pembanding: raw hyper-util legacy (tanpa wrapper zr-net), semua request
    // diluncurkan sekaligus.
    use hyper_util::client::legacy::connect::HttpConnector;
    use hyper_util::client::legacy::Client as RawClient;
    use hyper_util::rt::TokioTimer;

    let raw: RawClient<HttpConnector, http_body_util::Full<bytes::Bytes>> =
        RawClient::builder(hyper_util::rt::TokioExecutor::new())
            .timer(TokioTimer::new())
            .build_http();
    let url: hyper::Uri = format!("{base_url}/").parse()?;
    let t0 = Instant::now();
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..2000usize {
        let url = url.clone();
        let raw = raw.clone();
        set.spawn(async move {
            raw.get(url)
                .await
                .map(|r| r.status())
                .unwrap_or(hyper::StatusCode::SERVICE_UNAVAILABLE)
        });
    }
    let mut ok = 0u64;
    while let Some(res) = set.join_next().await {
        if matches!(res, Ok(hyper::StatusCode::OK)) {
            ok += 1;
        }
    }
    let dt = t0.elapsed();
    println!(
        "raw-hyper conc=2000: rps={:>7.0}  ok={}",
        2000.0 / dt.as_secs_f64(),
        ok
    );
    Ok(())
}
