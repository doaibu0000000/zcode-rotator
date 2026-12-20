//! # zr-net — modul HTTP client throughput tinggi (hyper 1.x)
//!
//! Dirancang untuk latency dan throughput maksimal pada Windows 11, untuk
//! ratusan ribu request/respons secara real-time, baik mengirim maupun menerima.
//!
//! Peta modul:
//! - [`config`]  — konfigurasi global + override per host (rate limit, hedging, dsb).
//! - [`dns`]     — cache DNS ter-shard dengan TTL.
//! - [`connector`] — konektor TCP (TCP_NODELAY, keepalive, cache DNS) + TLS rustls.
//! - [`client`]  — inti: satu [`HttpClient`] global, pooling besar, `send()` tunggal,
//!   retry, hedging, redirect manual, warmup.
//! - [`body`]    — dekompresi streaming (br/zstd/gzip) + pembaca body tanpa buffer penuh.
//! - [`json`]    — parsing simd-json + NDJSON streaming.
//! - [`cache`]   — cache respons ETag/If-None-Match + Cache-Control.
//! - [`retry`]   — backoff eksponensial + jitter, parsing Retry-After.
//! - [`ratelimit`] — token bucket per host + adaptif pada 429/503.
//! - [`metrics`] — metrik real-time (rps, p50/p95/p99, error) + reporter ter-batching.
//! - [`bulk`]    — eksekusi massal via mpsc bounded (backpressure, tanpa menumpuk memori).
//! - [`download`] — unduhan besar dengan Range paralel.
//! - [`spec`]    — `RequestSpec`, builder request yang ringan.
//!
//! Contoh cepat:
//! ```no_run
//! use zr_net::{HttpClient, RequestSpec};
//!
//! # async fn demo() -> zr_net::Result<()> {
//! let client = HttpClient::new(Default::default());
//! let resp = client.send(RequestSpec::get("https://api.example.com/v1/ping")).await?;
//! let body = resp.bytes().await?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

pub mod body;
pub mod bulk;
pub mod cache;
pub mod config;
pub mod connector;
pub mod dns;
pub mod download;
pub mod error;
pub mod json;
pub mod metrics;
pub mod ratelimit;
pub mod spec;

mod client;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod redirect;
pub(crate) mod retry;

pub use client::{global, init_global, ApiResponse, HttpClient, WarmupReport};
pub use error::{Error, Result};
pub use spec::{Body, RequestSpec};

/// Re-export crate `http` (tipe Method/HeaderMap/Uri) agar pemakai modul
/// tidak perlu menambahkan dependensi `http` tersendiri dengan versi berbeda.
pub use http;
