//! Server demo lokal untuk biner `zr-net-demo`. Tujuannya agar contoh 100.000
//! request tidak pernah diarahkan ke server pihak ketiga secara default.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

pub struct DemoServer {
    pub addr: SocketAddr,
}

impl DemoServer {
    pub async fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind demo server");
        let addr = listener.local_addr().expect("addr demo server");
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                // NODELAY juga di sisi server — tanpa ini, respons kecil localhost
                // terkena gabungan Nagle + delayed-ACK Windows (ratusan ms/relay).
                let _ = stream.set_nodelay(true);
                tokio::spawn(async move {
                    let svc = service_fn(handle);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
        Self { addr }
    }
}

type DemoBody = BoxBody<Bytes, Infallible>;

static HIT: AtomicU64 = AtomicU64::new(0);

async fn handle(req: Request<Incoming>) -> Result<Response<DemoBody>, Infallible> {
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let resp = match path.as_str() {
        "/" => {
            let n = HIT.fetch_add(1, Ordering::Relaxed);
            json_resp(&serde_json::json!({"ok": true, "i": n}))
        }
        "/echo" => {
            let method = req.method().as_str().to_string();
            let ct = req
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = read_body(req).await;
            let text = String::from_utf8_lossy(&body).to_string();
            json_resp(&serde_json::json!({
                "method": method,
                "content_type": ct,
                "body_len": body.len(),
                "body_text": text,
            }))
        }
        "/etag" => {
            let matches = req
                .headers()
                .get("if-none-match")
                .map(|v| v.as_bytes() == b"\"demo-v1\"")
                .unwrap_or(false);
            if matches {
                Response::builder().status(304).body(empty()).unwrap()
            } else {
                resp_with(
                    &[("etag", "\"demo-v1\""), ("cache-control", "max-age=0")],
                    "demo-cache-payload",
                )
            }
        }
        "/flaky" => {
            static FLAKY: AtomicU64 = AtomicU64::new(0);
            let n = FLAKY.fetch_add(1, Ordering::Relaxed);
            if n < 2 {
                Response::builder().status(503).body(empty()).unwrap()
            } else {
                plain("ok-setelah-retry")
            }
        }
        "/ndjson" => {
            let n: usize = query_param(&query, "n")
                .and_then(|v| v.parse().ok())
                .unwrap_or(100);
            let chunks: Vec<Vec<u8>> = (0..n)
                .map(|i| format!("{{\"i\":{i},\"v\":{}}}\n", i * 7).into_bytes())
                .collect();
            let mut builder = Response::builder().status(200);
            builder = builder.header("content-type", "application/x-ndjson");
            builder
                .body(TimedChunks::new(chunks, Duration::from_millis(2)).boxed())
                .unwrap()
        }
        "/slow" => {
            let ms: u64 = query_param(&query, "ms")
                .and_then(|v| v.parse().ok())
                .unwrap_or(100);
            tokio::time::sleep(Duration::from_millis(ms)).await;
            plain("bangun")
        }
        "/big" => {
            let mb: u64 = query_param(&query, "mb")
                .and_then(|v| v.parse().ok())
                .unwrap_or(32);
            let len = mb * 1024 * 1024;
            let range = req
                .headers()
                .get("range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.split_once('-'));
            match range {
                Some((a, b)) => {
                    let start: u64 = a.parse().unwrap_or(0);
                    let end: u64 = b.parse().unwrap_or(0).min(len - 1);
                    let slice = gen_bytes(start, end + 1 - start);
                    let mut builder = Response::builder().status(206);
                    builder = builder.header(
                        "content-range",
                        format!("bytes {start}-{end}/{len}"),
                    );
                    builder.body(Full::new(Bytes::from(slice)).boxed()).unwrap()
                }
                None => {
                    let mut builder = Response::builder().status(200);
                    builder = builder.header("accept-ranges", "bytes");
                    builder
                        .body(Full::new(Bytes::from(gen_bytes(0, len))).boxed())
                        .unwrap()
                }
            }
        }
        _ => Response::builder().status(404).body(empty()).unwrap(),
    };
    Ok(resp)
}

/// Isi deterministik: byte[i] = (offset % 251) — dipakai untuk memverifikasi
/// hasil unduhan Range paralel.
fn gen_bytes(offset: u64, count: u64) -> Vec<u8> {
    (0..count)
        .map(|i| ((offset + i) % 251) as u8)
        .collect()
}

async fn read_body(req: Request<Incoming>) -> Bytes {
    BodyExt::collect(req.into_body())
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default()
}

fn json_resp(v: &serde_json::Value) -> Response<DemoBody> {
    resp_with(
        &[("content-type", "application/json")],
        serde_json::to_string(v).unwrap_or_default(),
    )
}

fn resp_with(headers: &[(&str, &str)], body: impl Into<Bytes>) -> Response<DemoBody> {
    let mut builder = Response::builder().status(200);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    builder.body(Full::new(body.into()).boxed()).unwrap()
}

fn plain(body: &'static str) -> Response<DemoBody> {
    Response::builder()
        .status(200)
        .body(Full::new(Bytes::from_static(body.as_bytes())).boxed())
        .unwrap()
}

fn empty() -> DemoBody {
    Full::new(Bytes::new()).boxed()
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then_some(v)
    })
}

/// Body streaming dengan jeda antar chunk.
struct TimedChunks {
    chunks: Vec<Vec<u8>>,
    idx: usize,
    delay: Duration,
    wait: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl TimedChunks {
    fn new(chunks: Vec<Vec<u8>>, delay: Duration) -> Self {
        Self {
            chunks,
            idx: 0,
            delay,
            wait: None,
        }
    }
}

impl http_body::Body for TimedChunks {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        if this.idx >= this.chunks.len() {
            return Poll::Ready(None);
        }
        if let Some(wait) = this.wait.as_mut() {
            if wait.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
        }
        this.wait = None;
        let chunk = std::mem::take(&mut this.chunks[this.idx]);
        this.idx += 1;
        if this.idx < this.chunks.len() {
            this.wait = Some(Box::pin(tokio::time::sleep(this.delay)));
        }
        Poll::Ready(Some(Ok(Frame::data(Bytes::from(chunk)))))
    }

    fn is_end_stream(&self) -> bool {
        self.idx >= self.chunks.len()
    }
}

/// Untuk kegunaan `Future` bound pada handler.
#[allow(dead_code)]
fn _assert_send<T: Future + Send>(_: T) {}
