//! Konektor lapis TCP (+ tunnel proxy HTTP/CONNECT) + penyusunan TLS.
//!
//! `TcpConnector` mengimplementasikan `tower::Service<Uri>` (bentuk yang
//! diminta hyper-util 0.1 untuk trait `Connect`-nya): resolve DNS via cache,
//! connect dengan timeout, lalu `TCP_NODELAY` + keepalive. Untuk skema `https`,
//! hyper-rustls membungkus konektor ini dan menegosiasikan ALPN
//! (`h2` / `http/1.1`) — flag `Connected::http2()` diatur oleh hyper-rustls.
//!
//! Bila proxy dikonfigurasi: koneksi TCP dibuka ke PROXY, handshake
//! `CONNECT host:port` dikirim (dengan `Proxy-Authorization` bila ada), dan
//! stream tunnel dipakai sebagai transport — TLS ujung-ke-ujung berjalan di
//! dalam tunnel, dan nama host tujuan diselesaikan oleh proxy.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine as _;
use hyper::Uri;
use hyper_util::rt::TokioIo;
use rustls::RootCertStore;
use tower_service::Service;

use crate::dns::DnsCache;

/// Target proxy hasil parsing konfigurasi.
#[derive(Clone, Debug)]
pub(crate) struct ProxyTarget {
    pub host: String,
    pub port: u16,
    /// Nilai header `Proxy-Authorization` (mis. `Basic base64`), bila ada.
    pub auth_header: Option<String>,
}

/// Parse konfigurasi proxy: `http://host:port` atau `http://user:pass@host:port`
/// (juga menerima bentuk `host:port` tanpa skema). Proxy `https://` (TLS ke
/// proxy) tidak didukung — kembalikan error yang jelas.
pub(crate) fn parse_proxy_url(raw: &str) -> Result<ProxyTarget, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(String::from("proxy kosong"));
    }
    let lower_prefix = |p: &str| s.len() >= p.len() && s[..p.len()].eq_ignore_ascii_case(p);
    let rest = if lower_prefix("http://") {
        &s["http://".len()..]
    } else if lower_prefix("https://") {
        return Err(format!(
            "proxy https:// (TLS ke proxy) tidak didukung: {s}"
        ));
    } else {
        s
    };
    let (auth_header, hostport) = match rest.rsplit_once('@') {
        Some((userinfo, hp)) => {
            if userinfo.is_empty() {
                (None, hp)
            } else {
                let b64 = base64::engine::general_purpose::STANDARD.encode(userinfo.as_bytes());
                (Some(format!("Basic {b64}")), hp)
            }
        }
        None => (None, rest),
    };
    // Pisahkan path/query bila user menyertakan (http://h:p/ -> h:p).
    let hostport = hostport.split(['/', '?']).next().unwrap_or(hostport);
    if hostport.is_empty() {
        return Err(format!("host proxy kosong: {s}"));
    }
    // IPv6 literal [::1]:8080 aman untuk rsplit_once(':') karena port di
    // belakang ':' terakhir; bracket diteruskan apa adanya ke ToSocketAddrs.
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h.trim_matches(['[', ']']).to_string(),
            p.parse::<u16>()
                .map_err(|_| format!("port proxy tidak valid: {s}"))?,
        ),
        None => (hostport.to_string(), 80),
    };
    if host.is_empty() {
        return Err(format!("host proxy kosong: {s}"));
    }
    Ok(ProxyTarget {
        host,
        port,
        auth_header,
    })
}

/// Konektor TCP dengan cache DNS (+ tunnel proxy). Clone murah (hanya Arc).
///
/// Respons berupa `TokioIo<TcpStream>` karena hyper 1 memakai trait IO-nya
/// sendiri; hyper-util menyediakan `Connection` impl untuk `TokioIo<T>`
/// sehingga konektor kustom tinggal membungkus tokio stream.
#[derive(Clone)]
pub struct TcpConnector {
    dns: Arc<DnsCache>,
    connect_timeout: Duration,
    tcp_keepalive: Option<Duration>,
    nodelay: bool,
    proxy: Option<Result<ProxyTarget, String>>,
}

impl TcpConnector {
    pub(crate) fn new(
        dns: Arc<DnsCache>,
        connect_timeout: Duration,
        tcp_keepalive: Option<Duration>,
        nodelay: bool,
        proxy: Option<&str>,
    ) -> Self {
        Self {
            dns,
            connect_timeout,
            tcp_keepalive,
            nodelay,
            proxy: proxy.map(parse_proxy_url),
        }
    }

    async fn connect(self, dst: Uri) -> io::Result<TokioIo<tokio::net::TcpStream>> {
        let scheme = dst.scheme_str().unwrap_or_default();
        if scheme != "http" && scheme != "https" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("skema '{scheme}' tidak didukung (butuh http/https)"),
            ));
        }
        let host = dst
            .host()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "host kosong"))?
            .to_string();
        let default_port = if scheme == "https" { 443 } else { 80 };
        let dst_port = dst.port_u16().unwrap_or(default_port);

        // Lewat proxy: dial proxy, nama tujuan diselesaikan oleh proxy.
        let proxy = match &self.proxy {
            None => None,
            Some(Ok(p)) => Some(p.clone()),
            Some(Err(msg)) => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, msg.clone()));
            }
        };
        let (dial_host, dial_port) = match &proxy {
            Some(p) => (p.host.clone(), p.port),
            None => (host.clone(), dst_port),
        };

        let addrs = self.dns.resolve(&dial_host, dial_port).await?;
        let connect = tokio::net::TcpStream::connect(addrs.as_slice());
        let mut tcp = tokio::time::timeout(self.connect_timeout, connect)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timeout"))??;

        // NODELAY wajib untuk latency rendah.
        tcp.set_nodelay(self.nodelay)?;
        if let Some(d) = self.tcp_keepalive {
            let sock = socket2::SockRef::from(&tcp);
            let ka = socket2::TcpKeepalive::new().with_time(d);
            // Windows sesekali menolak opsi socket; jangan gagalkan koneksi karenanya.
            let _ = sock.set_tcp_keepalive(&ka);
        }

        if let Some(p) = proxy {
            let authority = format!("{host}:{dst_port}");
            tunnel(&mut tcp, &authority, &p, self.connect_timeout).await?;
        }
        Ok(TokioIo::new(tcp))
    }
}

/// Handshake CONNECT di atas stream yang sudah tersambung ke proxy.
/// Setelah `200`, stream menjadi tunnel dua arah ke tujuan.
///
/// Catatan: byte setelah kepala respons `200` (bila proxy melanggar protokol
/// dengan mengirim data lebih awal) dibuang — pada praktiknya proxy diam
/// sampai klien bicara lebih dulu (TLS ClientHello).
async fn tunnel(
    tcp: &mut tokio::net::TcpStream,
    authority: &str,
    proxy: &ProxyTarget,
    timeout: Duration,
) -> io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut req = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some(auth) = &proxy.auth_header {
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");

    tcp.write_all(req.as_bytes()).await?;

    let mut head: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; 512];
    tokio::time::timeout(timeout, async {
        loop {
            let n = tcp.read(&mut chunk).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "proxy menutup koneksi saat handshake CONNECT",
                ));
            }
            head.extend_from_slice(&chunk[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 32 * 1024 {
                return Ok::<(), io::Error>(());
            }
        }
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timeout handshake CONNECT proxy"))??;

    let head_str = String::from_utf8_lossy(&head);
    let status_line = head_str.lines().next().unwrap_or_default();
    let ok = status_line
        .split_whitespace()
        .nth(1)
        .map(|code| code.starts_with('2'))
        .unwrap_or(false);
    if !ok {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("proxy menolak CONNECT: {status_line}"),
        ));
    }
    Ok(())
}

impl Service<Uri> for TcpConnector {
    type Response = TokioIo<tokio::net::TcpStream>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let this = self.clone();
        Box::pin(async move { this.connect(dst).await })
    }
}

/// Susun `rustls::ClientConfig`: TLS 1.3 (fallback 1.2), ALPN h2 + http/1.1,
/// session resumption via cache in-memory yang besar. Cache sesi ini dibagi
/// oleh SEMUA koneksi yang dibuat dari Arc config yang sama, sehingga koneksi
/// ke-2 dst. saat warmup otomatis resumption (handshake jauh lebih murah).
pub(crate) fn build_tls_config() -> rustls::ClientConfig {
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in &native.certs {
        // Sertifikat yang tidak bisa diparse dilewati; sisanya tetap dipakai.
        let _ = roots.add(cert.clone());
    }
    // Root OS + root bawaan DIGABUNG selalu. Sebelumnya webpki-roots hanya
    // fallback saat store OS kosong — padahal Windows baru mengirim store root
    // MINIMAL (root lengkap diunduh Windows Update on-demand, dan pembacaan
    // store oleh tool ini tidak memicu unduhan itu). Akibatnya di PC baru
    // rantai server sah (mis. *.z.ai -> USERTrust) gagal divalidasi:
    // "invalid peer certificate: UnknownIssuer" — sementara browser lolos
    // karena membawa root store miliknya sendiri. Gabungan keduanya menutup
    // kedua dunia; sertifikat palsu tetap ditolak.
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    // Resumption eksplisit: cache 4096 sesi (TLS 1.3 ticket/PSK + TLS 1.2 session id).
    config.resumption = rustls::client::Resumption::in_memory_sessions(4096);
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proxy_bentuk_lengkap() {
        let p = parse_proxy_url("http://1.2.3.4:8080").unwrap();
        assert_eq!(p.host, "1.2.3.4");
        assert_eq!(p.port, 8080);
        assert!(p.auth_header.is_none());

        // tanpa skema
        let p = parse_proxy_url("5.6.7.8:3128").unwrap();
        assert_eq!(p.host, "5.6.7.8");
        assert_eq!(p.port, 3128);

        // dengan auth
        let p = parse_proxy_url("http://user:p%40ss@9.9.9.9:80").unwrap();
        assert_eq!(p.host, "9.9.9.9");
        let auth = p.auth_header.unwrap();
        assert!(auth.starts_with("Basic "));
        use base64::Engine as _;
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(&auth[6..]).unwrap(),
            b"user:p%40ss".to_vec()
        );

        // path ikut disertakan
        let p = parse_proxy_url("http://h.local:8888/").unwrap();
        assert_eq!(p.host, "h.local");
        assert_eq!(p.port, 8888);

        // tanpa port -> 80
        let p = parse_proxy_url("http://onlyhost").unwrap();
        assert_eq!(p.port, 80);

        // tidak valid
        assert!(parse_proxy_url("").is_err());
        assert!(parse_proxy_url("http://").is_err());
        assert!(parse_proxy_url("http://h:ABCDE").is_err());
        assert!(parse_proxy_url("https://secure.proxy:443").is_err());
    }

    #[tokio::test]
    async fn connector_tunnel_surfaces_real_io_error() {
        let target = crate::testing::spawn(Arc::new(|_req| {
            Box::pin(async move { crate::testing::ok(&[], "ok-via-tunnel") })
        }))
        .await;
        let proxy_addr = crate::testing::spawn_connect_proxy(None).await;

        let dns = Arc::new(DnsCache::new(Duration::from_secs(60)));
        let mut conn = TcpConnector::new(
            dns,
            Duration::from_secs(5),
            None,
            true,
            Some(&format!("http://127.0.0.1:{}", proxy_addr.port())),
        );
        let uri: Uri = target.url("/").parse().unwrap();
        let result = Service::call(&mut conn, uri).await;
        match result {
            Ok(_stream) => {}
            Err(e) => {
                // Sertakan rantai source agar penyebab nyata terlihat.
                let mut msg = format!("{e}");
                let mut src = std::error::Error::source(&e);
                while let Some(s) = src {
                    msg.push_str(&format!(" <- {s}"));
                    src = s.source();
                }
                panic!("tunnel gagal: {msg}");
            }
        }
    }
}
