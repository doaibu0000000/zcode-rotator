//! Server uji HTTP/1.1 lokal (hanya aktif saat `cargo test`).
//! Endpoint dibangun per-test lewat closure `Handler` sehingga perilaku
//! server (retry, ETag, Range, hedging, dsb.) bisa dikendalikan penuh.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper::{Request as HttpRequest, Response as HttpResponse};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

pub type SrvBody = BoxBody<Bytes, Infallible>;
pub type Handler = Arc<
    dyn Fn(HttpRequest<Incoming>) -> Pin<Box<dyn Future<Output = HttpResponse<SrvBody>> + Send>>
        + Send
        + Sync,
>;

pub struct TestServer {
    pub addr: SocketAddr,
}

impl TestServer {
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

/// Jalankan server uji di 127.0.0.1:0 (port acak).
pub async fn spawn(handler: Handler) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind server uji");
    let addr = listener.local_addr().expect("addr server uji");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req: HttpRequest<Incoming>| {
                    let handler = handler.clone();
                    async move { Ok::<_, Infallible>(handler(req).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    TestServer { addr }
}

/// Respons 200 dengan header tambahan.
pub fn ok(headers: &[(&str, &str)], body: impl Into<Bytes>) -> HttpResponse<SrvBody> {
    respond(200, headers, body)
}

/// Respons dengan status arbitrer.
pub fn respond(code: u16, headers: &[(&str, &str)], body: impl Into<Bytes>) -> HttpResponse<SrvBody> {
    let mut builder = HttpResponse::builder().status(code);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    builder
        .body(Full::new(body.into()).boxed())
        .expect("bangun respons uji")
}

/// Body streaming: setiap chunk dikirim dengan jeda — untuk menguji bahwa
/// client benar-benar memproses streaming (bukan menunggu body penuh).
pub struct TimedChunks {
    chunks: Vec<Vec<u8>>,
    idx: usize,
    delay: Duration,
    wait: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl TimedChunks {
    pub fn new(chunks: Vec<Vec<u8>>, delay: Duration) -> Self {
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

/// Baca seluruh body request (handler helper).
pub async fn read_request_body(req: HttpRequest<Incoming>) -> Bytes {
    BodyExt::collect(req.into_body())
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default()
}

/// Proxy CONNECT lokal untuk uji. `require_auth` = nilai header
/// `Proxy-Authorization` yang wajib (mis. "Basic dXNlcjpwYXNz"); permintaan
/// tanpa/salah auth dibalas 407. Target dial langsung ke host:port.
pub async fn spawn_connect_proxy(require_auth: Option<String>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy uji");
    let addr = listener.local_addr().expect("addr proxy uji");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let auth = require_auth.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut head: Vec<u8> = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    let Ok(n) = sock.read(&mut buf).await else { return };
                    if n == 0 {
                        return;
                    }
                    head.extend_from_slice(&buf[..n]);
                    if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 32 * 1024 {
                        break;
                    }
                }
                let head_str = String::from_utf8_lossy(&head);
                let req_line = head_str.lines().next().unwrap_or_default();
                let target = req_line.split_whitespace().nth(1).unwrap_or_default().to_string();
                if let Some(want) = &auth {
                    let ok = head_str.to_lowercase().contains(&format!(
                        "proxy-authorization: {}",
                        want.to_lowercase()
                    ));
                    if !ok {
                        let _ = sock
                            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                            .await;
                        return;
                    }
                }
                let Some((h, p)) = target.rsplit_once(':') else { return };
                let Ok(port) = p.parse::<u16>() else { return };
                let Ok(up) = tokio::net::TcpStream::connect((h, port)).await else {
                    let _ = sock.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                    return;
                };
                let _ = sock
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await;
                let (mut sr, mut sw) = sock.into_split();
                let (mut ur, mut uw) = up.into_split();
                let _ = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut sr, &mut uw).await;
                });
                let _ = tokio::io::copy(&mut ur, &mut sw).await;
            });
        }
    });
    addr
}
