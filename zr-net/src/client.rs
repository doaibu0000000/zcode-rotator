//! Klien inti: SATU [`HttpClient`] global dengan pooling besar dan keep-alive.
//!
//! Arsitektur pool: klien di-shard menjadi `config.shards` instance hyper-util
//! legacy di bawah satu facade. Setiap shard memelihara koneksi idle-nya sendiri
//! (termasuk satu koneksi HTTP/2 multiplexed per host), sehingga untuk satu host
//! ada `shards` koneksi HTTP/2 yang dilayani round-robin — jumlah koneksi per
//! host dikendalikan lewat `ClientConfig::shards`.
//!
//! Semua request (tunggal, massal, unduhan, warmup) melewati jalur yang sama:
//! limiter laju → semaphore → cache → retry/hedging → redirect → finalisasi.

use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, COOKIE, ETAG,
    IF_NONE_MATCH, LOCATION, PROXY_AUTHORIZATION, RETRY_AFTER,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper_util::client::legacy::Client as LegacyClient;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, Semaphore};

use crate::body::{self, DecodedBody};
use crate::cache::{policy_from_headers, CachedResponse, ResponseCache};
use crate::config::{ClientConfig, HostConfig};
use crate::connector::{build_tls_config, TcpConnector};
use crate::dns::DnsCache;
use crate::error::{Error, Result};
use crate::json::NdjsonStream;
use crate::metrics::{Metrics, MetricsSnapshot};
use crate::ratelimit::LimiterRegistry;
use crate::redirect::{self, RedirectKind};
use crate::retry;
use crate::spec::{Body, RequestSpec};

type SendBody = Full<Bytes>;
type Legacy = LegacyClient<hyper_rustls::HttpsConnector<TcpConnector>, SendBody>;

static GLOBAL: OnceLock<Arc<HttpClient>> = OnceLock::new();

/// Inisialisasi client global (satu instance untuk seluruh aplikasi).
/// Panggil sekali saat startup; akses berikutnya lewat [`global`].
pub fn init_global(cfg: ClientConfig) -> &'static Arc<HttpClient> {
    GLOBAL.get_or_init(|| HttpClient::new(cfg))
}

/// Ambil client global yang sudah diinisialisasi.
pub fn global() -> Option<&'static Arc<HttpClient>> {
    GLOBAL.get()
}

/// Request final siap kirim; dibangun ulang per attempt dari data owned agar
/// body bisa dikloning murah (Bytes = refcount) untuk retry/hedging.
struct Prepared {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    attempt_timeout: Duration,
    hedge_on: bool,
    hedge_delay: Duration,
}

impl Prepared {
    fn to_hyper(&self) -> Result<hyper::Request<SendBody>> {
        // Builder http 1.5 memakai gaya by-value; error header baru muncul
        // di body(). Nama/nilai sudah tervalidasi saat prepare.
        let mut builder = hyper::Request::builder()
            .method(self.method.clone())
            .uri(self.uri.clone());
        for (name, value) in &self.headers {
            builder = builder.header(name.clone(), value.clone());
        }
        builder
            .body(SendBody::new(self.body.clone()))
            .map_err(|e| Error::Protocol(e.to_string()))
    }
}

struct PreparedParts {
    headers: HeaderMap,
    body: Bytes,
}

/// Metadata eksekusi yang dibawa ke finalisasi respons.
struct ExecMeta {
    started: Instant,
    attempts: u32,
    hedged: bool,
}

pub struct HttpClient {
    cfg: Arc<ClientConfig>,
    shards: Vec<Legacy>,
    next_shard: AtomicUsize,
    dns: Arc<DnsCache>,
    sem: Arc<Semaphore>,
    limiters: LimiterRegistry,
    cache: ResponseCache,
    metrics: Arc<Metrics>,
    /// Weak self untuk tugas latar (bulk/download) tanpa siklus Arc.
    self_weak: Weak<HttpClient>,
}

impl HttpClient {
    /// Bangun client. Murah: tidak ada koneksi yang dibuat sampai request pertama.
    pub fn new(cfg: ClientConfig) -> Arc<Self> {
        let dns = Arc::new(DnsCache::new(cfg.dns_ttl));
        let tls = Arc::new(build_tls_config());
        let shard_count = cfg.shards.max(1);
        let mut shards = Vec::with_capacity(shard_count);
        for _ in 0..shard_count {
            let tcp = TcpConnector::new(
                dns.clone(),
                cfg.connect_timeout,
                cfg.tcp_keepalive,
                true, // TCP_NODELAY
                cfg.proxy.as_deref(),
            );
            let https = hyper_rustls::HttpsConnector::from((tcp, tls.clone()));
            let mut builder = LegacyClient::builder(TokioExecutor::new());
            builder
                .timer(TokioTimer::new())
                .pool_idle_timeout(cfg.pool_idle_timeout)
                .pool_max_idle_per_host(cfg.pool_max_idle_per_host)
                .http2_adaptive_window(cfg.h2_adaptive_window)
                .http2_initial_stream_window_size(cfg.h2_stream_window)
                .http2_initial_connection_window_size(cfg.h2_conn_window);
            if let Some(interval) = cfg.h2_keepalive_interval {
                builder
                    .http2_keep_alive_interval(interval)
                    .http2_keep_alive_timeout(cfg.h2_keepalive_timeout)
                    .http2_keep_alive_while_idle(true);
            }
            let client: Legacy = builder.build(https);
            shards.push(client);
        }
        let sem = Arc::new(Semaphore::new(cfg.max_concurrency.max(1)));
        let cache = ResponseCache::new(cfg.cache_max_entries, cfg.cache_body_max_bytes);
        let limiters = LimiterRegistry::new(cfg.adaptive_default_rps, cfg.adaptive_burst);
        let metrics = Arc::new(Metrics::new());
        Arc::new_cyclic(|weak| Self {
            cfg: Arc::new(cfg),
            shards,
            next_shard: AtomicUsize::new(0),
            dns,
            sem,
            limiters,
            cache,
            metrics,
            self_weak: weak.clone(),
        })
    }

    fn next_shard_idx(&self) -> usize {
        self.next_shard.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn max_concurrency(&self) -> usize {
        self.cfg.max_concurrency
    }

    /// Konfigurasi efektif untuk host dari sebuah URL (dipakai `download`).
    pub(crate) fn host_config_for(&self, url: &str) -> HostConfig {
        let host = url
            .parse::<Uri>()
            .ok()
            .and_then(|u| u.host().map(|h| h.to_ascii_lowercase()));
        match host {
            Some(h) => self.cfg.host_for(&h).cloned().unwrap_or_default(),
            None => HostConfig::default(),
        }
    }

    /// 15) Satu pintu masuk untuk SEMUA request.
    pub async fn send(&self, spec: RequestSpec) -> Result<ApiResponse> {
        // Timeout total untuk seluruh siklus; Duration::ZERO = nonaktif.
        let total = match spec.total_timeout {
            Some(d) if d.is_zero() => return self.dispatch(spec, None).await,
            Some(d) => d,
            None => self.cfg.total_timeout,
        };
        let _guard = self.metrics.in_flight_guard();
        match tokio::time::timeout(total, self.dispatch(spec, None)).await {
            Ok(result) => result,
            Err(_) => {
                self.metrics.record_error();
                Err(Error::Timeout(total))
            }
        }
    }

    /// Inti eksekusi: limiter → permit → loop redirect { cache → loop retry { hedged attempt } }.
    async fn dispatch(&self, spec: RequestSpec, shard_hint: Option<usize>) -> Result<ApiResponse> {
        let started = Instant::now();
        self.metrics.record_request();

        let base_uri: Uri = spec
            .url
            .parse()
            .map_err(|_| Error::InvalidUrl(spec.url.clone()))?;
        let scheme = base_uri.scheme_str().unwrap_or_default();
        if scheme != "http" && scheme != "https" {
            return Err(Error::InvalidUrl(format!(
                "skema '{scheme}' tidak didukung (butuh http/https): {}",
                spec.url
            )));
        }
        let host = base_uri
            .host()
            .map(|h| h.to_ascii_lowercase())
            .ok_or_else(|| Error::InvalidUrl(spec.url.clone()))?;

        let host_cfg = self.cfg.host_for(&host).cloned().unwrap_or_default();

        // 21) Batas laju per host. Menunggu di sini (sebelum permit) agar host
        // yang sedang di-penalty tidak menghabiskan slot semaphore.
        if let Some(limiter) = self
            .limiters
            .acquire_handle(&host, host_cfg.max_rps, host_cfg.burst)
        {
            limiter.acquire().await;
        }
        // 19) Semaphore global = backpressure; request menunggu, memori tidak meledak.
        let _permit = self
            .sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Cancelled)?;

        let mut uri = base_uri;
        let mut cur_method = spec.method.clone();
        let mut cur_body = spec.body.clone();

        let use_cache = spec.use_cache && host_cfg.cache_enabled.unwrap_or(true);
        let mut conditional: Option<String> = None;
        let mut conditional_cleared = false;
        let mut redirects = 0usize;

        'redirect: loop {
            // 10) Cache: segar → langsung; kedaluwarsa + ETag → revalidasi bersyarat.
            if use_cache && cur_method == Method::GET {
                let key = uri.to_string();
                if let Some(hit) = self.cache.lookup_fresh(&key) {
                    self.metrics.record_cache_hit();
                    return Ok(ApiResponse::from_cache(hit, uri, started));
                }
                if conditional.is_none() {
                    if let Some(entry) = self.cache.lookup_revalidatable(&key) {
                        conditional = entry.etag.clone();
                    }
                }
            }

            let parts = self
                .prepare(
                    &spec,
                    &uri,
                    &cur_body,
                    conditional.as_deref(),
                    &host_cfg,
                    &host,
                )
                .await?;
            let max_retries = spec
                .max_retries
                .or(host_cfg.max_retries)
                .unwrap_or(self.cfg.max_retries);
            let attempt_timeout = spec
                .attempt_timeout
                .or(host_cfg.attempt_timeout_ms.map(Duration::from_millis))
                .unwrap_or(self.cfg.attempt_timeout);
            // 12) Hedging: hanya GET, hanya attempt pertama, bisa dimatikan per host.
            // PERHATIAN: menggandakan beban server — matikan untuk host yang ketat.
            let hedge_on = self.cfg.hedge.enabled
                && self.cfg.hedge.max_duplicates > 0
                && host_cfg.hedge_enabled.unwrap_or(true)
                && cur_method == Method::GET;
            let hedge_delay = host_cfg
                .hedge_delay_ms
                .map(Duration::from_millis)
                .unwrap_or(self.cfg.hedge.delay);

            let mut attempts: u32 = 1;
            let (resp, hedged_flag) = loop {
                let prepared = Prepared {
                    method: cur_method.clone(),
                    uri: uri.clone(),
                    headers: parts.headers.clone(),
                    body: parts.body.clone(),
                    attempt_timeout,
                    hedge_on: hedge_on && attempts == 1,
                    hedge_delay,
                };
                match self.execute_once(&prepared, shard_hint).await {
                    Ok((resp, hedged)) => {
                        let status = resp.status();
                        if retry::is_retryable_status(status) {
                            let retry_after =
                                retry::parse_retry_after(resp.headers().get(RETRY_AFTER));
                            if (status == StatusCode::TOO_MANY_REQUESTS
                                || status == StatusCode::SERVICE_UNAVAILABLE)
                                && max_retries > 0
                            {
                                // 21) 429/503 → penalti adaptif (Retry-After dihormati).
                                self.limiters.penalize(&host, retry_after);
                            }
                            if attempts < max_retries + 1 {
                                drop(resp); // buang body; pool yang mengurus koneksi
                                attempts += 1;
                                self.metrics.record_retry();
                                let delay = retry_after.unwrap_or_else(|| {
                                    retry::backoff(
                                        attempts,
                                        self.cfg.retry_base,
                                        self.cfg.retry_max,
                                    )
                                });
                                tokio::time::sleep(delay).await;
                                continue;
                            }
                            // Kuota retry habis — kembalikan respons terakhir apa adanya.
                            self.metrics
                                .record_response(status, started.elapsed(), hedged);
                            break (resp, hedged);
                        }
                        self.limiters.reward(&host);
                        self.metrics.record_response(status, started.elapsed(), hedged);
                        break (resp, hedged);
                    }
                    Err(err) => {
                        if err.is_retryable() && attempts < max_retries + 1 {
                            attempts += 1;
                            self.metrics.record_retry();
                            let delay = retry::backoff(
                                attempts,
                                self.cfg.retry_base,
                                self.cfg.retry_max,
                            );
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        self.metrics.record_error();
                        return Err(err);
                    }
                }
            };

            // 14) Redirect manual, maksimal max_redirects.
            if spec
                .follow_redirects
                .unwrap_or(host_cfg.follow_redirects.unwrap_or(true))
            {
                if let Some(kind) = redirect::classify(resp.status()) {
                    if redirects >= self.cfg.max_redirects {
                        return Err(Error::TooManyRedirects {
                            max: self.cfg.max_redirects,
                        });
                    }
                    let location = resp
                        .headers()
                        .get(LOCATION)
                        .ok_or(Error::MissingHeader("location"))?
                        .to_str()
                        .map_err(|_| Error::InvalidUrl(String::from("location bukan teks valid")))?
                        .to_string();
                    drop(resp);
                    let next = redirect::resolve_location(&uri, &location)
                        .ok_or(Error::InvalidUrl(location))?;
                    match kind {
                        RedirectKind::SwitchToGet => {
                            cur_method = Method::GET;
                            cur_body = Body::Empty;
                        }
                        RedirectKind::PreserveMethod => {}
                    }
                    uri = next;
                    redirects += 1;
                    conditional = None; // ETag berlaku per-URI
                    continue 'redirect;
                }
            }

            // 304 → segarkan dan pakai entri cache.
            if resp.status() == StatusCode::NOT_MODIFIED {
                let key = uri.to_string();
                if use_cache && self.cache.mark_revalidated(&key) {
                    if let Some(hit) = self.cache.lookup_revalidatable(&key) {
                        self.metrics.record_cache_hit();
                        return Ok(ApiResponse::from_cache(hit, uri, started));
                    }
                }
                if !conditional_cleared {
                    // Entri cache hilang — ulang sekali tanpa If-None-Match.
                    conditional_cleared = true;
                    conditional = None;
                    continue 'redirect;
                }
                return Err(Error::Protocol(
                    "server 304 tetapi entri cache tidak tersedia".to_string(),
                ));
            }

            // Finalisasi respons sukses.
            let meta = ExecMeta {
                started,
                attempts,
                hedged: hedged_flag,
            };
            return self.finalize(&spec, resp, uri, meta, use_cache).await;
        }
    }

    /// Bangun header + body final untuk satu iterasi redirect.
    async fn prepare(
        &self,
        spec: &RequestSpec,
        uri: &Uri,
        body: &Body,
        conditional: Option<&str>,
        host_cfg: &HostConfig,
        origin_host: &str,
    ) -> Result<PreparedParts> {
        let mut headers = HeaderMap::new();
        for (name, value) in &spec.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| Error::InvalidHeader(name.clone()))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| Error::InvalidHeader(name.to_string()))?;
            // append (bukan insert): header duplikat (mis. beberapa Cookie)
            // dikirim semua, persis semantik reqwest/hyper.
            headers.append(name, value);
        }

        // 4) Header seminimal mungkin: hanya Accept-Encoding yang disisipkan
        // otomatis (dibutuhkan untuk dekompresi). Tidak ada User-Agent/Accept,
        // dan hyper tidak pernah mengirim Expect: 100-continue otomatis.
        if !headers.contains_key(ACCEPT_ENCODING) {
            headers.insert(
                ACCEPT_ENCODING,
                HeaderValue::from_str(&self.cfg.accept_encoding)
                    .map_err(|_| Error::Other(String::from("accept_encoding tidak valid")))?,
            );
        }
        if let Some(etag) = conditional {
            headers.insert(
                IF_NONE_MATCH,
                HeaderValue::from_str(etag)
                    .map_err(|_| Error::Other(String::from("etag tidak valid")))?,
            );
        }

        // Keamanan redirect lintas host: buang kredensial.
        if uri.host().map(|h| h.to_ascii_lowercase()).as_deref() != Some(origin_host) {
            headers.remove(AUTHORIZATION);
            headers.remove(COOKIE);
            headers.remove(PROXY_AUTHORIZATION);
        }

        // 5) Kompresi body request brotli — opsional per host, default mati.
        let mut body_bytes = body.as_bytes();
        let want_brotli = spec
            .brotli_request
            .or(host_cfg.brotli_request)
            .unwrap_or(false);
        if want_brotli && !body_bytes.is_empty() {
            body_bytes = body::compress_brotli(&body_bytes).await?;
            headers.insert(CONTENT_ENCODING, HeaderValue::from_static("br"));
        }

        Ok(PreparedParts {
            headers,
            body: body_bytes,
        })
    }

    /// Satu percobaan jaringan: dengan per-attempt timeout dan (opsional) hedging.
    /// Mengembalikan (respons, apakah duplikat hedge sempat diluncurkan).
    async fn execute_once(
        &self,
        p: &Prepared,
        shard_hint: Option<usize>,
    ) -> Result<(hyper::Response<Incoming>, bool)> {
        let fut = async {
            let first = shard_hint.unwrap_or_else(|| self.next_shard_idx());
            if p.hedge_on {
                let mut a = Box::pin(self.dispatch_raw(first, p));
                let mut duplicated = false;
                // 12) Kirim duplikat setelah N ms; ambil yang lebih dulu selesai;
                // yang lain dibatalkan otomatis saat future-nya di-drop.
                let result = tokio::select! {
                    r = &mut a => r,
                    _ = tokio::time::sleep(p.hedge_delay) => {
                        duplicated = true;
                        self.metrics.record_hedged();
                        let mut b = Box::pin(self.dispatch_raw(self.next_shard_idx(), p));
                        tokio::select! {
                            r = &mut a => r,
                            r = &mut b => r,
                        }
                    }
                };
                result.map(|resp| (resp, duplicated))
            } else {
                self.dispatch_raw(first, p)
                    .await
                    .map(|resp| (resp, false))
            }
        };
        // 13) Timeout per percobaan pendek.
        tokio::time::timeout(p.attempt_timeout, fut)
            .await
            .map_err(|_| Error::Timeout(p.attempt_timeout))?
    }

    async fn dispatch_raw(&self, shard: usize, p: &Prepared) -> Result<hyper::Response<Incoming>> {
        let req = p.to_hyper()?;
        let client = &self.shards[shard % self.shards.len()];
        client.request(req).await.map_err(|e| {
            let retryable = retry::legacy_is_retryable(&e);
            // Rangkai penyebab terdalam ke pesan: "client error (Connect)" saja
            // tidak berguna untuk pengguna — penyebab nyata ada di source().
            let mut msg = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                msg.push_str(&format!(": {s}"));
                src = s.source();
            }
            Error::Transport { msg, retryable }
        })
    }

    /// Finalisasi respons sukses: dekompresi streaming, atau buffer + insert cache.
    async fn finalize(
        &self,
        spec: &RequestSpec,
        resp: hyper::Response<Incoming>,
        uri: Uri,
        meta: ExecMeta,
        use_cache: bool,
    ) -> Result<ApiResponse> {
        let ExecMeta {
            started,
            attempts,
            hedged,
        } = meta;
        let status = resp.status();
        let headers = resp.headers().clone();
        let latency = started.elapsed();

        // 10) GET 200 yang cacheable di-buffer (bounded) lalu disimpan ter-dekompresi.
        if use_cache && spec.method == Method::GET && status == StatusCode::OK {
            let policy = policy_from_headers(&headers);
            if policy.cacheable {
                let etag = headers
                    .get(ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let encoding = headers.get(CONTENT_ENCODING).cloned();
                let mut reader = body::decode(encoding.as_ref(), resp.into_body())?;
                let cap_hint = headers
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let data = body::read_all(&mut reader, cap_hint).await?;
                let bytes = Bytes::from(data);
                if bytes.len() as u64 <= self.cfg.cache_body_max_bytes as u64 {
                    self.cache.insert(
                        &uri.to_string(),
                        status,
                        &headers,
                        bytes.clone(),
                        etag,
                        policy.max_age,
                    );
                }
                return Ok(ApiResponse {
                    status,
                    headers,
                    url: uri,
                    from_cache: false,
                    latency,
                    attempts,
                    hedged,
                    body: BodyKind::Bytes(bytes),
                });
            }
        }

        let encoding = if spec.method == Method::HEAD {
            None
        } else {
            headers.get(CONTENT_ENCODING).cloned()
        };
        let reader = body::decode(encoding.as_ref(), resp.into_body())?;
        Ok(ApiResponse {
            status,
            headers,
            url: uri,
            from_cache: false,
            latency,
            attempts,
            hedged,
            body: BodyKind::Stream(reader),
        })
    }

    /// Warmup: pre-resolve DNS + buka satu koneksi hangat per shard.
    /// Koneksi ke-2 dst. otomatis memakai TLS session resumption karena semua
    /// shard berbagi satu rustls ClientConfig (session cache in-memory bersama).
    pub async fn warmup(&self, url: &str) -> Result<WarmupReport> {
        let full = if url.contains("://") {
            url.to_string()
        } else {
            format!("https://{url}")
        };
        let uri: Uri = full.parse().map_err(|_| Error::InvalidUrl(full.clone()))?;
        let host = uri
            .host()
            .ok_or_else(|| Error::InvalidUrl(full.clone()))?
            .to_string();
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 });

        let dns_entries = self.dns.warm(&host, port).await?;

        // Satu HEAD per shard DITEMBAK PARALEL: di proses baru tiap HEAD
        // membayar DNS+TCP+TLS sendiri — berurutan mereka menumpuk jadi
        // detik-detik awal yang terbuang sebelum burst sesungguhnya mulai.
        let mut warm_futs = Vec::with_capacity(self.shards.len());
        for shard in 0..self.shards.len() {
            let spec = RequestSpec::head(&full);
            warm_futs.push(self.dispatch(spec, Some(shard)));
        }
        let results = futures_util::future::join_all(warm_futs).await;
        let mut connections = 0usize;
        for r in results.into_iter().flatten() {
            let _ = r.drain().await;
            connections += 1;
        }
        Ok(WarmupReport {
            dns_entries,
            connections,
        })
    }

    /// Reporter metrik ter-batching: snapshot dikirim tiap `interval`
    /// (16–50 ms untuk UI) — bukan per request.
    pub fn spawn_metrics_reporter(
        &self,
        interval: Duration,
        tx: mpsc::Sender<MetricsSnapshot>,
    ) -> tokio::task::JoinHandle<()> {
        self.metrics.spawn_reporter(interval, tx)
    }

    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    /// Kosongkan cache DNS (mis. setelah perubahan jaringan).
    pub fn purge_dns(&self) {
        self.dns.purge();
    }

    /// Pin host:port ke alamat tertentu pada cache DNS milik client ini
    /// (DoH fallback / resolve manual). SNI + Host tetap memakai nama host;
    /// hanya penerjemahan nama yang digantikan.
    pub fn pin_dns(&self, host: &str, port: u16, addr: std::net::SocketAddr) {
        self.dns.set_override(host, port, addr);
    }

    /// Hapus seluruh limiter laju (eksplisit maupun adaptif). Limit host akan
    /// terbentuk ulang sesuai konfigurasi pada request berikutnya. Berguna
    /// setelah cooldown panjang atau perubahan konfigurasi.
    pub fn clear_limiters(&self) {
        self.limiters.clear();
    }

    pub(crate) fn weak(&self) -> Weak<HttpClient> {
        self.self_weak.clone()
    }
}

/// Hasil warmup.
#[derive(Debug, Clone, Copy)]
pub struct WarmupReport {
    pub dns_entries: usize,
    pub connections: usize,
}

enum BodyKind {
    Stream(DecodedBody),
    Bytes(Bytes),
}

/// Respons akhir dengan body ter-dekompresi — streaming atau buffer.
pub struct ApiResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub url: Uri,
    pub from_cache: bool,
    pub latency: Duration,
    /// Jumlah dispatch jaringan yang dilakukan (1 = tanpa retry).
    pub attempts: u32,
    /// Duplikat hedge sempat diluncurkan untuk request ini.
    pub hedged: bool,
    body: BodyKind,
}

impl ApiResponse {
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    pub fn content_length_hint(&self) -> Option<u64> {
        self.headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
    }

    /// Baca seluruh body ter-dekompresi ke memori.
    pub async fn bytes(self) -> Result<Vec<u8>> {
        let cap_hint = self.content_length_hint();
        match self.body {
            BodyKind::Bytes(b) => Ok(b.to_vec()),
            BodyKind::Stream(mut reader) => body::read_all(&mut reader, cap_hint).await,
        }
    }

    pub async fn text(self) -> Result<String> {
        let bytes = self.bytes().await?;
        String::from_utf8(bytes)
            .map_err(|_| Error::Protocol(String::from("body bukan UTF-8 valid")))
    }

    /// Parse body JSON dengan simd-json.
    pub async fn json<T: DeserializeOwned>(self) -> Result<T> {
        let bytes = self.bytes().await?;
        crate::json::parse(bytes)
    }

    /// Akses reader ter-dekompresi (streaming manual).
    pub fn into_reader(self) -> DecodedBody {
        match self.body {
            BodyKind::Bytes(b) => Box::new(Cursor::new(b)),
            BodyKind::Stream(reader) => reader,
        }
    }

    /// 7) Streaming NDJSON: nilai di-parse per baris seiring body mengalir.
    pub fn ndjson(self) -> NdjsonStream {
        NdjsonStream::new(self.into_reader())
    }

    /// Buang body sampai EOF (koneksi kembali ke pool); kembalikan jumlah byte.
    pub async fn drain(self) -> Result<u64> {
        match self.body {
            BodyKind::Bytes(b) => Ok(b.len() as u64),
            BodyKind::Stream(mut reader) => {
                let mut buf = [0u8; 16 * 1024];
                let mut total = 0u64;
                loop {
                    let n = reader.read(&mut buf).await?;
                    if n == 0 {
                        return Ok(total);
                    }
                    total += n as u64;
                }
            }
        }
    }
}

impl ApiResponse {
    fn from_cache(entry: Arc<CachedResponse>, url: Uri, started: Instant) -> Self {
        let mut headers = entry.headers.clone();
        headers.insert(
            HeaderName::from_static("x-cache"),
            HeaderValue::from_static("hit"),
        );
        Self {
            status: entry.status,
            headers,
            url,
            from_cache: true,
            latency: started.elapsed(),
            attempts: 0,
            hedged: false,
            body: BodyKind::Bytes(entry.body.clone()),
        }
    }
}

#[cfg(test)]
mod e2e {
    use super::*;
    use crate::testing::{self, TimedChunks};
    use http_body_util::BodyExt;
    use std::sync::atomic::AtomicUsize;

    fn test_client() -> Arc<HttpClient> {
        let cfg = ClientConfig {
            max_concurrency: 32,
            shards: 2,
            attempt_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(20),
            ..ClientConfig::default()
        };
        HttpClient::new(cfg)
    }

    /// `unwrap_err` tanpa menuntut Debug pada Ok-type.
    fn expect_err<T>(r: Result<T>) -> Error {
        match r {
            Ok(_) => panic!("seharusnya gagal"),
            Err(e) => e,
        }
    }

    /// Kompres payload untuk respons uji.
    async fn compress(kind: &str, raw: &[u8]) -> Vec<u8> {
        use tokio::io::AsyncWriteExt;
        let mut out = Vec::new();
        match kind {
            "gzip" => {
                let mut e = async_compression::tokio::write::GzipEncoder::new(&mut out);
                e.write_all(raw).await.unwrap();
                e.shutdown().await.unwrap();
            }
            "br" => {
                let mut e = async_compression::tokio::write::BrotliEncoder::new(&mut out);
                e.write_all(raw).await.unwrap();
                e.shutdown().await.unwrap();
            }
            "zstd" => {
                let mut e = async_compression::tokio::write::ZstdEncoder::new(&mut out);
                e.write_all(raw).await.unwrap();
                e.shutdown().await.unwrap();
            }
            other => panic!("encoding uji tidak dikenal: {other}"),
        }
        out
    }

    #[tokio::test]
    async fn get_post_json_and_minimal_headers() {
        let srv = testing::spawn(Arc::new(|req| {
            Box::pin(async move {
                if req.uri().path() == "/" {
                    return testing::ok(
                        &[("content-type", "application/json")],
                        br#"{"ok":true}"#.as_slice(),
                    );
                }
                let method = req.method().as_str().to_string();
                let path = req.uri().path().to_string();
                let content_type = req
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let mut headers = Vec::new();
                for (k, v) in req.headers() {
                    headers.push(serde_json::json!([
                        k.as_str(),
                        String::from_utf8_lossy(v.as_bytes()).to_string()
                    ]));
                }
                let body = testing::read_request_body(req).await;
                let payload = serde_json::json!({
                    "method": method,
                    "path": path,
                    "content_type": content_type,
                    "body_len": body.len(),
                    "body_text": String::from_utf8_lossy(&body).to_string(),
                    "headers": headers,
                });
                testing::ok(
                    &[("content-type", "application/json")],
                    serde_json::to_string(&payload).unwrap(),
                )
            })
        }))
        .await;
        let client = test_client();

        // GET
        let resp = client.send(RequestSpec::get(srv.url("/"))).await.unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert!(!resp.from_cache);
        assert_eq!(resp.bytes().await.unwrap(), br#"{"ok":true}"#);

        // POST JSON + echo
        let sent = serde_json::json!({"user": "zr", "n": 7});
        let resp = client
            .send(
                RequestSpec::post(srv.url("/echo"))
                    .json_body(&sent)
                    .unwrap(),
            )
            .await
            .unwrap();
        let echoed: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(echoed["method"], "POST");
        assert_eq!(echoed["content_type"], "application/json");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(echoed["body_text"].as_str().unwrap())
                .unwrap(),
            sent
        );

        // Header minimal: hanya host + content-length + accept-encoding.
        let headers = echoed["headers"].as_array().unwrap();
        let find = |name: &str| {
            headers
                .iter()
                .find(|h| h[0].as_str().unwrap().eq_ignore_ascii_case(name))
                .map(|h| h[1].as_str().unwrap().to_string())
        };
        assert!(find("host").is_some());
        assert_eq!(find("accept-encoding").unwrap(), "br, zstd, gzip");
        assert!(find("user-agent").is_none(), "tidak boleh ada user-agent");
        assert!(find("accept").is_none(), "tidak boleh ada accept");
    }

    #[tokio::test]
    async fn response_compression_roundtrip() {
        let srv = testing::spawn(Arc::new(|req| {
            Box::pin(async move {
                let enc = req
                    .uri()
                    .query()
                    .and_then(|q| q.strip_prefix("enc="))
                    .unwrap_or("gzip")
                    .to_string();
                let raw = b"zr-net | kompresi respons streaming | ".repeat(300);
                let compressed = compress(&enc, &raw).await;
                testing::ok(&[("content-encoding", Box::leak(enc.into_boxed_str()))], compressed)
            })
        }))
        .await;
        let client = test_client();

        let raw = b"zr-net | kompresi respons streaming | ".repeat(300);
        for enc in ["gzip", "br", "zstd"] {
            let resp = client
                .send(RequestSpec::get(srv.url(&format!("/?enc={enc}"))))
                .await
                .unwrap();
            let out = resp.bytes().await.unwrap();
            assert_eq!(out, raw, "roundtrip {enc} gagal");
        }
    }

    #[tokio::test]
    async fn retry_after_503_then_success() {
        let counter = Arc::new(AtomicUsize::new(0));
        let counter2 = counter.clone();
        let srv = testing::spawn(Arc::new(move |_req| {
            let counter = counter2.clone();
            Box::pin(async move {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n < 2 {
                    testing::respond(503, &[], "coba lagi")
                } else {
                    testing::ok(&[], "sukses")
                }
            })
        }))
        .await;
        let client = test_client();

        let resp = client.send(RequestSpec::get(srv.url("/"))).await.unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.attempts, 3, "harus sukses pada percobaan ketiga");
        assert_eq!(resp.bytes().await.unwrap(), b"sukses");
        assert!(client.metrics().snapshot().retries >= 2);
    }

    #[tokio::test]
    async fn etag_revalidation_and_fresh_hit() {
        let counter = Arc::new(AtomicUsize::new(0));
        let counter2 = counter.clone();
        let counter_fresh = Arc::new(AtomicUsize::new(0));
        let counter_fresh2 = counter_fresh.clone();
        let srv = testing::spawn(Arc::new(move |req| {
            let counter = counter2.clone();
            let counter_fresh = counter_fresh2.clone();
            Box::pin(async move {
                let etag_match = req
                    .headers()
                    .get("if-none-match")
                    .map(|v| v.as_bytes() == b"\"v1\"")
                    .unwrap_or(false);
                match req.uri().path() {
                    "/etag" => {
                        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if etag_match {
                            testing::respond(304, &[("etag", "\"v1\"")], "")
                        } else {
                            testing::ok(
                                &[("etag", "\"v1\""), ("cache-control", "max-age=0")],
                                "payload-v1",
                            )
                        }
                    }
                    "/etag-fresh" => {
                        counter_fresh.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if etag_match {
                            testing::respond(304, &[("etag", "\"f1\"")], "")
                        } else {
                            testing::ok(
                                &[("etag", "\"f1\""), ("cache-control", "max-age=60")],
                                "fresh-payload",
                            )
                        }
                    }
                    _ => testing::respond(404, &[], "nf"),
                }
            })
        }))
        .await;
        let client = test_client();

        // max-age=0 → revalidasi bersyarat tiap kali.
        let r1 = client
            .send(RequestSpec::get(srv.url("/etag")).cache(true))
            .await
            .unwrap();
        assert_eq!(r1.status, StatusCode::OK);
        assert!(!r1.from_cache);

        let r2 = client
            .send(RequestSpec::get(srv.url("/etag")).cache(true))
            .await
            .unwrap();
        assert!(r2.from_cache, "respons kedua harus dari cache via 304");
        assert_eq!(r2.bytes().await.unwrap(), b"payload-v1");
        assert_eq!(
            counter.load(std::sync::atomic::Ordering::Relaxed),
            2,
            "dua request jaringan (awal + revalidasi)"
        );

        // max-age=60 → hit segar tanpa jaringan.
        client
            .send(RequestSpec::get(srv.url("/etag-fresh")).cache(true))
            .await
            .unwrap();
        let f2 = client
            .send(RequestSpec::get(srv.url("/etag-fresh")).cache(true))
            .await
            .unwrap();
        assert!(f2.from_cache);
        assert_eq!(f2.bytes().await.unwrap(), b"fresh-payload");
        assert_eq!(
            counter_fresh.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "hit kedua tidak boleh menyentuh server"
        );
    }

    #[tokio::test]
    async fn redirect_chain_and_loop_limit() {
        let srv = testing::spawn(Arc::new(|req| {
            Box::pin(async move {
                match req.uri().path() {
                    "/r/0" => testing::respond(302, &[("location", "/r/1")], ""),
                    "/r/1" => testing::respond(302, &[("location", "/r/2")], ""),
                    "/r/2" => testing::respond(302, &[("location", "/final")], ""),
                    "/final" => testing::ok(&[], "selesai"),
                    "/r/loop" => testing::respond(302, &[("location", "/r/loop")], ""),
                    _ => testing::respond(404, &[], "nf"),
                }
            })
        }))
        .await;
        let client = test_client();

        let resp = client.send(RequestSpec::get(srv.url("/r/0"))).await.unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.url.path(), "/final");
        assert_eq!(resp.bytes().await.unwrap(), b"selesai");

        let err = expect_err(client.send(RequestSpec::get(srv.url("/r/loop"))).await);
        assert!(matches!(err, Error::TooManyRedirects { max: 5 }));
    }

    #[tokio::test]
    async fn hedged_get_prefers_fast_response() {
        let counter = Arc::new(AtomicUsize::new(0));
        let counter2 = counter.clone();
        let srv = testing::spawn(Arc::new(move |_req| {
            let counter = counter2.clone();
            Box::pin(async move {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n == 0 {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    testing::ok(&[], "slow-first")
                } else {
                    testing::ok(&[], "fast")
                }
            })
        }))
        .await;

        let mut cfg = ClientConfig {
            max_concurrency: 32,
            shards: 2,
            ..ClientConfig::default()
        };
        cfg.set_host(
            "127.0.0.1",
            HostConfig {
                hedge_delay_ms: Some(100),
                ..HostConfig::default()
            },
        );
        let client = HttpClient::new(cfg);

        let t0 = Instant::now();
        let resp = client.send(RequestSpec::get(srv.url("/hedge"))).await.unwrap();
        let elapsed = t0.elapsed();
        let hedged = resp.hedged;
        assert!(elapsed < Duration::from_millis(600), "terlalu lambat: {elapsed:?}");
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.bytes().await.unwrap(), b"fast");
        assert!(hedged, "duplikat hedge harus sempat diluncurkan");
    }

    #[tokio::test]
    async fn rate_limit_429_respects_retry_after() {
        let counter = Arc::new(AtomicUsize::new(0));
        let counter2 = counter.clone();
        let srv = testing::spawn(Arc::new(move |_req| {
            let counter = counter2.clone();
            Box::pin(async move {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n == 0 {
                    testing::respond(429, &[("retry-after", "1")], "lambat")
                } else {
                    testing::ok(&[], "diberikan")
                }
            })
        }))
        .await;
        let client = test_client();

        let t0 = Instant::now();
        let resp = client.send(RequestSpec::get(srv.url("/limited"))).await.unwrap();
        let elapsed = t0.elapsed();
        assert!(elapsed >= Duration::from_millis(900), "harus menunggu Retry-After: {elapsed:?}");
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.bytes().await.unwrap(), b"diberikan");
    }

    #[tokio::test]
    async fn ndjson_streams_incrementally() {
        let srv = testing::spawn(Arc::new(|_req| {
            Box::pin(async move {
                let chunks: Vec<Vec<u8>> = (0..5).map(|i| format!("{{\"i\":{i}}}\n").into_bytes()).collect();
                let mut builder = hyper::Response::builder().status(200);
                builder = builder.header("content-type", "application/x-ndjson");
                builder
                    .body(TimedChunks::new(chunks, Duration::from_millis(150)).boxed())
                    .unwrap()
            })
        }))
        .await;
        let client = test_client();

        let t0 = Instant::now();
        let resp = client.send(RequestSpec::get(srv.url("/ndjson"))).await.unwrap();
        let mut nd = resp.ndjson();
        let first = nd.next_json().await.unwrap().unwrap();
        let first_at = t0.elapsed();
        assert!(
            first_at < Duration::from_millis(250),
            "item pertama harus datang sebelum body selesai: {first_at:?}"
        );
        assert_eq!(first["i"], 0);
        let mut count = 1u64;
        while nd.next_json().await.unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 5);
        assert!(
            t0.elapsed() >= Duration::from_millis(450),
            "total waktu membuktikan jeda antar baris dihormati"
        );
    }

    #[tokio::test]
    async fn parallel_range_download() {
        let content: Bytes = {
            let mut v = vec![0u8; 1024 * 1024];
            for (i, b) in v.iter_mut().enumerate() {
                *b = (i % 251) as u8;
            }
            Bytes::from(v)
        };
        let content2 = content.clone();
        let srv = testing::spawn(Arc::new(move |req| {
            let content = content2.clone();
            Box::pin(async move {
                let len = content.len() as u64;
                let range = req
                    .headers()
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("bytes="))
                    .and_then(|v| v.split_once('-'));
                match range {
                    Some((a, b)) => {
                        let start: u64 = a.parse().unwrap();
                        let end: u64 = b.parse().unwrap();
                        let end = end.min(len - 1);
                        let slice = content
                            .slice(start as usize..(end + 1) as usize);
                        testing::respond(
                            206,
                            &[(
                                "content-range",
                                Box::leak(format!("bytes {start}-{end}/{len}").into_boxed_str()),
                            )],
                            slice,
                        )
                    }
                    None => testing::ok(&[("accept-ranges", "bytes")], content),
                }
            })
        }))
        .await;
        let client = test_client();

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("big.bin");
        let report = client
            .download_to(
                &srv.url("/big"),
                &dest,
                crate::download::DownloadOptions {
                    parts: 4,
                    min_parallel_bytes: 1024,
                    ..crate::download::DownloadOptions::default()
                },
            )
            .await
            .unwrap();
        assert!(report.parallel, "harus memakai Range paralel");
        assert_eq!(report.parts, 4);
        assert_eq!(report.bytes, content.len() as u64);

        let written = std::fs::read(&dest).unwrap();
        assert_eq!(written.len(), content.len());
        assert_eq!(&written[..], &content[..], "isi file harus identik");
    }

    #[tokio::test]
    async fn bulk_send_many_with_backpressure() {
        let srv = testing::spawn(Arc::new(|_req| {
            Box::pin(async move { testing::ok(&[], b"{\"ok\":true}".as_slice()) })
        }))
        .await;
        let client = test_client();

        let (tx, mut rx) = mpsc::channel(16);
        let consumer = tokio::spawn(async move {
            let mut results = Vec::new();
            while let Some(r) = rx.recv().await {
                results.push(r);
            }
            results
        });

        let base = srv.url("/");
        let specs = (0..300).map(move |_| RequestSpec::get(base.clone()));
        let summary = client.send_many(specs, tx).await.unwrap();

        assert_eq!(summary.submitted, 300);
        assert_eq!(summary.completed, 300);
        assert_eq!(summary.ok, 300);
        assert_eq!(summary.failed, 0);
        assert!(!summary.cancelled);
        assert!(summary.rps > 0.0);

        let mut results = consumer.await.unwrap();
        assert_eq!(results.len(), 300);
        results.sort_by_key(|r| r.id);
        for (i, r) in results.iter().enumerate() {
            assert_eq!(r.id, i as u64, "id harus berurutan unik");
            assert!(r.ok);
        }
    }

    #[tokio::test]
    async fn attempt_timeout_returns_error() {
        let srv = testing::spawn(Arc::new(|_req| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                testing::ok(&[], "terlambat")
            })
        }))
        .await;
        let client = test_client();

        let err = expect_err(
            client
                .send(
                    RequestSpec::get(srv.url("/slow"))
                        .attempt_timeout(Duration::from_millis(300))
                        .max_retries(0),
                )
                .await,
        );
        assert!(matches!(err, Error::Timeout(_)), "dapat: {err:?}");
    }

    #[tokio::test]
    async fn unsupported_encoding_is_error() {
        let srv = testing::spawn(Arc::new(|_req| {
            Box::pin(async move { testing::ok(&[("content-encoding", "snappy")], "data") })
        }))
        .await;
        let client = test_client();

        let err = expect_err(client.send(RequestSpec::get(srv.url("/badenc"))).await);
        assert!(matches!(err, Error::UnsupportedEncoding(_)), "dapat: {err:?}");
    }

    #[tokio::test]
    async fn brotli_request_compression_per_host() {
        let srv = testing::spawn(Arc::new(|req| {
            Box::pin(async move {
                let enc = req
                    .headers()
                    .get("content-encoding")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("none")
                    .to_string();
                let _ = testing::read_request_body(req).await;
                testing::ok(&[], enc)
            })
        }))
        .await;

        // Host override: brotli aktif.
        let mut cfg = ClientConfig {
            max_concurrency: 8,
            shards: 1,
            ..ClientConfig::default()
        };
        cfg.set_host(
            "127.0.0.1",
            HostConfig {
                brotli_request: Some(true),
                ..HostConfig::default()
            },
        );
        let client_on = HttpClient::new(cfg);
        let resp = client_on
            .send(RequestSpec::post(srv.url("/echo-enc")).text_body("payload-data"))
            .await
            .unwrap();
        assert_eq!(resp.bytes().await.unwrap(), b"br");

        // Default: mati.
        let client_off = test_client();
        let resp = client_off
            .send(RequestSpec::post(srv.url("/echo-enc")).text_body("payload-data"))
            .await
            .unwrap();
        assert_eq!(resp.bytes().await.unwrap(), b"none");
    }

    #[tokio::test]
    async fn request_through_connect_proxy() {
        let target = testing::spawn(Arc::new(|_req| {
            Box::pin(async move { testing::ok(&[], "lewat-proxy") })
        }))
        .await;
        let proxy_addr = testing::spawn_connect_proxy(None).await;

        let mut cfg = ClientConfig {
            shards: 1,
            max_concurrency: 4,
            ..ClientConfig::default()
        };
        cfg.proxy = Some(format!("http://127.0.0.1:{}", proxy_addr.port()));
        cfg.hedge.enabled = false;
        let client = HttpClient::new(cfg);

        let resp = client.send(RequestSpec::get(target.url("/"))).await.unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.bytes().await.unwrap(), b"lewat-proxy");

        // Request kedua memakai ulang tunnel dari pool (tetap benar).
        let resp = client.send(RequestSpec::get(target.url("/"))).await.unwrap();
        assert_eq!(resp.bytes().await.unwrap(), b"lewat-proxy");
    }

    #[tokio::test]
    async fn proxy_auth_is_sent_and_enforced() {
        let target = testing::spawn(Arc::new(|_req| {
            Box::pin(async move { testing::ok(&[], "via-auth-proxy") })
        }))
        .await;
        // "user:pass"
        let auth = "Basic dXNlcjpwYXNz";
        let proxy_addr = testing::spawn_connect_proxy(Some(auth.to_string())).await;

        // Dengan kredensial: CONNECT diterima.
        let mut cfg = ClientConfig {
            shards: 1,
            max_concurrency: 4,
            ..ClientConfig::default()
        };
        cfg.proxy = Some(format!("http://user:pass@127.0.0.1:{}", proxy_addr.port()));
        cfg.hedge.enabled = false;
        let client = HttpClient::new(cfg);
        let resp = client.send(RequestSpec::get(target.url("/"))).await.unwrap();
        assert_eq!(resp.bytes().await.unwrap(), b"via-auth-proxy");

        // Tanpa kredensial: proxy membalas 407 → error jelas.
        let mut cfg2 = ClientConfig {
            shards: 1,
            max_concurrency: 4,
            ..ClientConfig::default()
        };
        cfg2.proxy = Some(format!("http://127.0.0.1:{}", proxy_addr.port()));
        cfg2.hedge.enabled = false;
        let client2 = HttpClient::new(cfg2);
        let err = expect_err(
            client2
                .send(RequestSpec::get(target.url("/")).max_retries(0))
                .await,
        );
        let msg = err.to_string();
        assert!(msg.contains("407"), "pesan error: {msg}");
    }
}
