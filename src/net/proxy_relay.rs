// net/proxy_relay.rs — Normalisasi proxy & relay HTTP CONNECT lokal untuk browser
use super::*;

pub fn normalize_proxy(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() || s.starts_with('#') {
        return String::new();
    }
    let lower = s.to_lowercase();
    let has_scheme = if let Some(idx) = lower.find("://") {
        idx > 0 && lower[..idx].chars().all(|c| c.is_ascii_alphabetic())
    } else {
        false
    };
    if has_scheme {
        s.to_string()
    } else {
        format!("http://{}", s)
    }
}

pub fn mask_proxy(p: &str) -> String {
    match url::Url::parse(p) {
        Ok(u) => {
            let auth = if !u.username().is_empty() { format!("{}:***@", u.username()) } else { String::new() };
            let port = u.port().unwrap_or(if u.scheme() == "https" { 443 } else { 80 });
            format!("{}//{}{}:{}", u.scheme(), auth, u.host_str().unwrap_or(""), port)
        }
        Err(_) => p.to_string(),
    }
}

// ---------- relay proxy lokal (jembatan proxy ber-auth utk jendela browser) ----------
//
// Chrome tidak mendukung user:pass di --proxy-server, sehingga jendela signup
// tidak pernah benar-benar lewat proxy ber-auth (IP halaman tidak ikut rotasi).
// Solusinya: buka listener HTTP-proxy di 127.0.0.1 yang meneruskan koneksi ke
// upstream dan menyuntikkan Proxy-Authorization; browser dan klien HTTP
// (zr-net) sama-sama memakai alamat relay ini (tanpa auth).

fn relays() -> &'static Mutex<HashMap<String, u16>> {
    static R: OnceLock<Mutex<HashMap<String, u16>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = (b[i + 1] as char).to_digit(16);
            let l = (b[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Proxy siap pakai: bila proxy ber-auth, buka (sekali) relay lokal tanpa-auth
/// dan return alamatnya; proxy tanpa auth atau kosong diteruskan apa adanya.
pub fn proxy_for_use(input: &str) -> String {
    let p = normalize_proxy(input);
    if p.is_empty() {
        return p;
    }
    let Ok(u) = url::Url::parse(&p) else { return p };
    if u.username().is_empty() {
        return p; // tanpa auth — dipakai langsung (browser + klien HTTP)
    }
    let user = percent_decode(u.username());
    let pass = percent_decode(u.password().unwrap_or(""));
    let Some(host) = u.host_str().map(|h| h.to_string()).filter(|h| !h.is_empty()) else { return p };
    let Some(port) = u.port_or_known_default() else { return p };

    let mut m = relays().lock().unwrap();
    if let Some(local) = m.get(&p) {
        return format!("http://127.0.0.1:{}", local);
    }
    let Ok(listener) = std::net::TcpListener::bind("127.0.0.1:0") else { return p };
    let Ok(local) = listener.local_addr().map(|a| a.port()) else { return p };
    let _ = listener.set_nonblocking(true); // syarat tokio TcpListener::from_std
    let spawned = tokio::runtime::Handle::try_current().map(|h| {
        h.spawn(relay_serve(listener, host, port, user, pass));
        ()
    });
    if spawned.is_err() {
        return p; // di luar runtime tokio — tidak bisa melayani relay
    }
    m.insert(p, local);
    format!("http://127.0.0.1:{}", local)
}

async fn relay_serve(
    listener: std::net::TcpListener,
    up_host: String,
    up_port: u16,
    user: String,
    pass: String,
) {
    use base64::Engine as _;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user, pass));
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
    loop {
        let Ok((client, _)) = listener.accept().await else { return };
        let up_host = up_host.clone();
        let auth = auth.clone();
        tokio::spawn(async move {
            let _ = relay_conn(client, up_host, up_port, auth).await;
        });
    }
}

async fn relay_conn(
    mut client: tokio::net::TcpStream,
    up_host: String,
    up_port: u16,
    auth: String,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = [0u8; 2048];
    let mut head: Vec<u8> = Vec::new();
    loop {
        let n = client.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 32 * 1024 {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head);
    let req_line = head_str.lines().next().unwrap_or("").to_string();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();

    let mut upstream = tokio::net::TcpStream::connect((up_host.as_str(), up_port)).await?;
    if method.eq_ignore_ascii_case("CONNECT") {
        // HTTPS: teruskan CONNECT + auth ke upstream, lalu pipa dua arah polos
        let req = format!(
            "CONNECT {} HTTP/1.1\r\nHost: {}\r\nProxy-Authorization: Basic {}\r\nProxy-Connection: keep-alive\r\n\r\n",
            target, target, auth
        );
        upstream.write_all(req.as_bytes()).await?;
        let mut resp: Vec<u8> = Vec::new();
        loop {
            let n = upstream.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            resp.extend_from_slice(&buf[..n]);
            if resp.windows(4).any(|w| w == b"\r\n\r\n") || resp.len() > 32 * 1024 {
                break;
            }
        }
        client.write_all(&resp).await?;
    } else {
        // HTTP polos: bangun ulang head dengan header auth disisipkan; request
        // berikutnya di koneksi yang sama dipipa apa adanya (target tool semuanya
        // HTTPS sehingga jalur CONNECT-lah yang dipakai nyata)
        let mut fwd = String::new();
        for line in head_str.split("\r\n") {
            if line.is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            if lower.starts_with("proxy-authorization:") || lower.starts_with("proxy-connection:") {
                continue;
            }
            fwd.push_str(line);
            fwd.push_str("\r\n");
        }
        fwd.push_str(&format!("Proxy-Authorization: Basic {}\r\n", auth));
        fwd.push_str("Proxy-Connection: keep-alive\r\n\r\n");
        upstream.write_all(fwd.as_bytes()).await?;
    }
    let (mut cr, mut cw) = client.into_split();
    let (mut ur, mut uw) = upstream.into_split();
    let t1 = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut cr, &mut uw).await;
        let _ = uw.shutdown().await;
    });
    let t2 = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut ur, &mut cw).await;
        let _ = cw.shutdown().await;
    });
    let _ = t1.await;
    let _ = t2.await;
    Ok(())
}

