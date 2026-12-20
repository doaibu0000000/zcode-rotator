// hotsw/mod.rs — Kanal CDP hot-switch ZCode: penemuan port, WS transport & submodul
mod composer;
mod host_failover;
mod ui_patch;

pub use composer::*;
pub use host_failover::*;
pub use ui_patch::*;
#[cfg(test)]
use composer::js_find_model_item;

use crate::cfg;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use zr_net::config::ClientConfig;
use zr_net::HttpClient;

static LAST_DEBUG_PORT: AtomicU16 = AtomicU16::new(0);

fn last_ui_ws() -> &'static Mutex<Option<(u16, String)>> {
    static W: OnceLock<Mutex<Option<(u16, String)>>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(None))
}

pub fn clear_cached_debug_port() {
    LAST_DEBUG_PORT.store(0, Ordering::Relaxed);
    *last_ui_ws().lock().unwrap() = None;
}

/// Klien HTTP untuk endpoint CDP lokal (127.0.0.1) — tanpa proxy.
fn http_client() -> Arc<HttpClient> {
    static C: OnceLock<Arc<HttpClient>> = OnceLock::new();
    C.get_or_init(|| {
        let cfg = ClientConfig {
            shards: 1,
            max_retries: 0,
            ..ClientConfig::default()
        };
        HttpClient::new(cfg)
    })
    .clone()
}

/// Folder user-data aplikasi (di sanalah Chromium menulis DevToolsActivePort).
/// Rantainya sama dengan main process:
///   ZCODE_DESKTOP_USER_DATA_DIR -> appData/ZCode
///   (Windows: %APPDATA%\ZCode, Linux: ${XDG_CONFIG_HOME:-$HOME/.config}/ZCode,
///    macOS: ~/Library/Application Support/ZCode).
pub fn user_data_dir() -> std::path::PathBuf {
    if let Ok(v) = std::env::var("ZCODE_DESKTOP_USER_DATA_DIR") {
        if !v.trim().is_empty() {
            return std::path::PathBuf::from(v);
        }
    }
    #[cfg(windows)]
    {
        let ad = std::env::var("APPDATA").unwrap_or_default();
        if ad.is_empty() {
            return std::path::PathBuf::from(".");
        }
        std::path::Path::new(&ad).join("ZCode")
    }
    #[cfg(target_os = "macos")]
    {
        std::path::Path::new(&cfg::home())
            .join("Library")
            .join("Application Support")
            .join("ZCode")
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let base = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(&cfg::home()).join(".config"));
        base.join("ZCode")
    }
}

async fn debug_port_alive(port: u16) -> bool {
    let url = format!("http://127.0.0.1:{}/json/version", port);
    matches!(
        tokio::time::timeout(Duration::from_millis(550), async {
            let spec = zr_net::RequestSpec::get(url)
                .total_timeout(Duration::from_millis(500))
                .redirects(false);
            let body = http_client()
                .send(spec)
                .await
                .ok()?
                .text()
                .await
                .ok()?;
            Some(body.contains("webSocketDebuggerUrl"))
        })
        .await,
        Ok(Some(true))
    )
}

/// Semua port TCP yang sedang LISTEN dan dimiliki proses ZCode.exe —
/// dihitung langsung dari tabel socket Windows (GetExtendedTcpTable),
/// tanpa file pendamping apa pun. Server DevTools yang dibuka flag
/// --remote-debugging-port ikut tertangkap di sini.
#[cfg(windows)]
fn zcode_listening_ports() -> Vec<u16> {
    use std::collections::HashSet;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_MODULE, TCP_TABLE_OWNER_MODULE_LISTENER,
    };
    use windows::Win32::Networking::WinSock::AF_INET;

    let owners: HashSet<u32> = crate::zproc::get_zcode_pids().into_iter().collect();
    if owners.is_empty() {
        return Vec::new();
    }
    unsafe {
        // panggilan pertama: ukuran buffer; panggilan kedua: isi tabel
        let mut size: u32 = 0;
        let af = AF_INET.0 as u32;
        let cls = TCP_TABLE_OWNER_MODULE_LISTENER;
        let _ = GetExtendedTcpTable(None, &mut size, false, af, cls, 0);
        if size == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        let rc = GetExtendedTcpTable(
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
            false,
            af,
            cls,
            0,
        );
        if rc != 0 {
            return Vec::new();
        }
        let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_MODULE);
        let n = table.dwNumEntries as usize;
        let rows = std::slice::from_raw_parts(table.table.as_ptr(), n);
        let mut out: Vec<u16> = rows
            .iter()
            .filter(|r| {
                r.dwState == 2 // MIB_TCP_STATE_LISTEN
                    && owners.contains(&r.dwOwningPid)
            })
            .map(|r| {
                // dwLocalPort disimpan network byte order pada 16 bit rendah
                let p = r.dwLocalPort as u16;
                p.swap_bytes()
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(not(windows))]
fn zcode_listening_ports() -> Vec<u16> {
    let mut ports: Vec<u16> = zcode_all_listening_ports().into_iter().map(|(_, p)| p).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Cari port debugging ZCode yang sedang berjalan. Urutannya:
/// 1) socket LISTEN milik proses ZCode.exe yang merespons /json/version
///    (server DevTools dari flag --remote-debugging-port) — cara utama,
///    tanpa bergantung file apa pun (Electron terbukti TIDAK menulis file
///    DevToolsActivePort di user-data dir);
/// 2) file DevToolsActivePort (bila versi Electron lain menulisnya);
/// 3) port tetap dari config (hotSwitchPort) bila diisi.
pub async fn discover_debug_port() -> Option<u16> {
    let cached = LAST_DEBUG_PORT.load(Ordering::Relaxed);
    if cached > 0 && debug_port_alive(cached).await {
        return Some(cached);
    }
    let ports: Vec<u16> = zcode_listening_ports()
        .into_iter()
        .filter(|p| *p > 0 && *p != cached)
        .collect();
    if !ports.is_empty() {
        let checks = ports.iter().copied().map(|p| async move {
            if debug_port_alive(p).await {
                Some(p)
            } else {
                None
            }
        });
        for found in futures_util::future::join_all(checks).await.into_iter().flatten() {
            LAST_DEBUG_PORT.store(found, Ordering::Relaxed);
            return Some(found);
        }
    }
    let f = user_data_dir().join("DevToolsActivePort");
    if let Ok(txt) = std::fs::read_to_string(&f) {
        if let Some(first) = txt.lines().next() {
            if let Ok(port) = first.trim().parse::<u16>() {
                if port > 0 && debug_port_alive(port).await {
                    LAST_DEBUG_PORT.store(port, Ordering::Relaxed);
                    return Some(port);
                }
            }
        }
    }
    let fixed = cfg::cfg().hot_switch_port;
    if fixed > 0 && debug_port_alive(fixed).await {
        LAST_DEBUG_PORT.store(fixed, Ordering::Relaxed);
        return Some(fixed);
    }
    None
}

/// Skor target CDP: halaman UI utama memuat file://...app.asar/renderer/...
/// sedangkan guest browser/webview memuat URL http(s) halaman luar.
fn ui_score(t: &Value) -> i32 {
    if t.get("type").and_then(|v| v.as_str()) != Some("page") {
        return i32::MIN;
    }
    if t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()).is_none() {
        return i32::MIN;
    }
    let url = t.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let title = t.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let mut s = 0;
    if url.contains("app.asar") {
        s += 100;
    }
    if url.starts_with("file:") {
        s += 80;
    }
    if title.contains("ZCode") {
        s += 40;
    }
    if url.starts_with("http:") || url.starts_with("https:") {
        s -= 1000;
    }
    s
}

async fn find_ui_ws_url(port: u16) -> Option<String> {
    let targets: Vec<Value> = match tokio::time::timeout(Duration::from_millis(3000), async {
        let spec = zr_net::RequestSpec::get(format!("http://127.0.0.1:{}/json/list", port))
            .total_timeout(Duration::from_millis(2500))
            .redirects(false);
        let body = http_client().send(spec).await.ok()?.text().await.ok()?;
        serde_json::from_str::<Vec<Value>>(&body).ok()
    })
    .await
    {
        Ok(Some(v)) => v,
        _ => return None,
    };
    targets
        .iter()
        .max_by_key(|t| ui_score(t))
        .filter(|t| ui_score(t) > i32::MIN)
        .and_then(|t| t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()).map(|s| s.to_string()))
}

/// Jalankan satu Runtime.evaluate di UI renderer dan kembalikan nilai string-nya.
pub(crate) async fn cdp_eval(port: u16, expression: &str) -> Option<String> {
    let cached_ws = {
        let g = last_ui_ws().lock().unwrap();
        g.as_ref().and_then(|(p, u)| if *p == port { Some(u.clone()) } else { None })
    };
    if let Some(ws_url) = cached_ws {
        if let Some(v) = cdp_eval_on_ws(&ws_url, expression).await {
            return Some(v);
        }
        *last_ui_ws().lock().unwrap() = None;
    }
    let ws_url = find_ui_ws_url(port).await?;
    *last_ui_ws().lock().unwrap() = Some((port, ws_url.clone()));
    let res = cdp_eval_on_ws(&ws_url, expression).await;
    if res.is_none() {
        *last_ui_ws().lock().unwrap() = None;
    }
    res
}

async fn cdp_eval_on_ws(ws_url: &str, expression: &str) -> Option<String> {
    use futures_util::{SinkExt, StreamExt};
    let req = ws_url.into_client_request().ok()?;
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_millis(4000),
        tokio_tungstenite::connect_async(req),
    )
    .await
    .ok()?
    .ok()?;
    ws.send(Message::Text(
        json!({"id": 1, "method": "Runtime.evaluate", "params": {"expression": expression, "returnByValue": true}})
            .to_string(),
    ))
    .await
    .ok()?;
    let mut value = None;
    let _ = tokio::time::timeout(Duration::from_millis(8000), async {
        while let Some(ev) = ws.next().await {
            match ev {
                Ok(Message::Text(t)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                            value = v
                                .pointer("/result/result/value")
                                .and_then(|x| x.as_str())
                                .map(|s| s.to_string());
                            break;
                        }
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    })
    .await;
    let _ = ws.close(None).await;
    value
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_of_label_strips_effort_level() {
        assert_eq!(model_of_label("GLM-5.4 Max"), "GLM-5.4");
        assert_eq!(model_of_label("glm-5.4 Max"), "glm-5.4");
        assert_eq!(model_of_label("GLM-5.3-Flash Max"), "GLM-5.3-Flash");
        assert_eq!(model_of_label("GLM-5.3-Flash High"), "GLM-5.3-Flash");
        assert_eq!(model_of_label("GLM-5.4"), "GLM-5.4");
        assert_eq!(model_of_label("Choose model"), "Choose model");
    }

    #[test]
    fn js_find_model_item_supports_popover_option_and_menuitemradio() {
        let js = js_find_model_item("GLM-5.3-Flash");
        assert!(js.contains(r#""GLM-5.3-Flash""#));
        assert!(js.contains(r#"[role="option"]"#));
        assert!(js.contains(r#"[role="menuitemradio"]"#));
        assert!(js.contains(r#"chat-model-select-item-"#));
    }

    /// Uji terhadap server CDP Chromium sungguhan: browser headless diluncurkan
    /// dengan --remote-debugging-port=0 sehingga ia menulis DevToolsActivePort
    /// ke folder user-data-nya — persis perilaku ZCode yang dinyalakan tool.
    /// Menguji: penemuan port, ping, seleksi target page, dan ack Page.reload.
    #[tokio::test]
    async fn cdp_discovery_dan_reload_di_chromium_nyata() {
        let Some(exe) = crate::browser::find_browser_exe() else { return }; // tanpa browser terpasang: lewati
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let dir = std::env::temp_dir().join(format!("zr-hotsw-test-{}-{}", std::process::id(), stamp));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cmd = std::process::Command::new(&exe);
        #[cfg(unix)]
        if unsafe { libc::geteuid() == 0 } {
            cmd.arg("--no-sandbox");
        }
        let mut child = cmd
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                &format!("--user-data-dir={}", dir.display()),
                "--no-first-run",
                "--no-default-browser-check",
                "about:blank",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Arahkan user-data ZCode ke folder browser uji lalu pulihkan env.
        let old = std::env::var("ZCODE_DESKTOP_USER_DATA_DIR").ok();
        std::env::set_var("ZCODE_DESKTOP_USER_DATA_DIR", &dir);
        let mut port = None;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Some(p) = discover_debug_port().await {
                port = Some(p);
                break;
            }
        }
        match &old {
            Some(v) => std::env::set_var("ZCODE_DESKTOP_USER_DATA_DIR", v),
            None => std::env::remove_var("ZCODE_DESKTOP_USER_DATA_DIR"),
        }
        let port = match port {
            Some(p) => p,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&dir);
                panic!("port CDP headless harus terdeteksi lewat DevToolsActivePort");
            }
        };
        // Halaman about:blank lolos seleksi (bukan http(s)) dan reload di-ack.
        let reloaded = reload_app_ui(port).await;
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(reloaded, "Page.reload harus di-ack oleh CDP Chromium");
    }
}
