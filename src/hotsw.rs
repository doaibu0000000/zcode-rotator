// hotsw.rs — kanal "ganti akun langsung" ke aplikasi ZCode yang sedang berjalan.
//
// Temuan REA atas app.asar ZCode 3.15.3:
//  - credentialService milik host membaca credentials.json dari disk pada
//    SETIAP panggilan (tidak ada cache token di memori) — begitu file
//    ditulis, semua permintaan model/billing berikutnya otomatis memakai
//    akun baru.
//  - Satu-satunya yang tetap lama adalah state UI renderer: identitas
//    pengguna hanya dibaca lewat oauthService.restoreCachedSessionState
//    saat window me-mount ulang. Karena itu ZCode yang dinyalakan oleh tool
//    dibekali flag debugging (--remote-debugging-port=0), sehingga tool
//    bisa memperbarui UI lewat CDP dengan dua cara:
//      1) SUNTIK: men-dispatch profil akun baru ke state React yang
//         menampilkan identitas — TANPA memuat ulang, percakapan tidak
//         tersentuh sama sekali;
//      2) SEGARKAN: Page.reload — aplikasi membuka kembali percakapan yang
//         terbuka secara otomatis (pane v4 dipulihkan dari layout tersimpan).
//    Suntikan dicoba lebih dulu; bila gagal, jatuh ke segarkan-layar.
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

/// Label identitas yang TAMPIL di layar: aria-label tombol chip akun
/// (button[data-testid=login-trigger]). Inilah yang dilihat pengguna — bukan
/// state React internal yang bisa saja sudah dimutasi tanpa merender ulang.
/// None = chip tidak ditemukan / label kosong.
pub async fn ui_login_trigger_label(port: u16) -> Option<String> {
    let expr = r#"(() => {
      const b = document.querySelector('[data-testid="login-trigger"]');
      if (!b) return JSON.stringify('');
      const aria = (b.getAttribute('aria-label') || '').trim();
      if (aria) return JSON.stringify(aria);
      const span = b.querySelector('span');
      return JSON.stringify(span ? (span.textContent || '').trim() : '');
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let s = parsed.as_str()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Tambal TAMPILAN bagian akun saja (chip login-trigger) tanpa memuat ulang
/// layar: ganti nama tampil, aria-label, alt avatar, dan huruf fallback.
/// Sebuah MutationObserver menjaga patch tetap terpasang bila React menulis
/// ulang teks lama, dan menambal menu akun (portal radix) saat dibuka —
/// percakapan dan bagian layar lain tidak tersentuh sama sekali.
/// `old_label` = nama yang tampak sekarang; `display` = nama baru pendek.
/// Mengembalikan jumlah node yang ditambal.
pub async fn patch_account_chip(port: u16, old_label: &str, display: &str) -> Option<u32> {
    const PATCH_JS: &str = r#"(() => {
  const OLD = __OLD__, NEW = __NEW__;
  const letter = (s) => (s.trim()[0] || '').toUpperCase();
  // penjaga mengikuti permintaan TERAKHIR: tiap panggilan memperbarui
  // window.__zrChipWant/__zrChipPrev, observer yang sama terus dipakai.
  window.__zrChipWant = NEW;
  window.__zrChipPrev = OLD;
  let n = 0;
  const patchChip = () => {
    const c = document.querySelector('[data-testid="login-trigger"]');
    if (!c) return;
    const want = window.__zrChipWant || NEW;
    if ((c.getAttribute('aria-label') || '') !== want) { c.setAttribute('aria-label', want); n++; }
    for (const el of c.querySelectorAll('*')) {
      if (el.childElementCount) continue;
      const t = (el.textContent || '').trim();
      if (!t) continue;
      // huruf fallback avatar = 1 karakter; nama = bentuk username biasa
      // (tanpa spasi/% — agar teks lain di chip seperti label kuota tak tersentuh)
      if (t.length === 1) {
        const L = letter(want);
        if (L && t !== L) { el.textContent = L; n++; }
      } else if (/^[A-Za-z0-9._-]{2,}$/.test(t) && t !== want) {
        el.textContent = want; n++;
      }
    }
    for (const img of c.querySelectorAll('img[alt]')) {
      if (img.alt !== want) { img.alt = want; n++; }
    }
  };
  const patchMenus = () => {
    const prev = window.__zrChipPrev || OLD;
    const want = window.__zrChipWant || NEW;
    for (const m of document.querySelectorAll('[role="menu"], [data-radix-popper-content-wrapper]')) {
      for (const el of m.querySelectorAll('*')) {
        if (el.childElementCount) continue;
        if ((el.textContent || '').trim() === prev) { el.textContent = want; n++; }
      }
    }
  };
  patchChip();
  patchMenus();
  if (!window.__zrChipGuard && window.__zrChipWant !== window.__zrChipPrev) {
    window.__zrChipGuard = new MutationObserver(() => { patchChip(); patchMenus(); });
    window.__zrChipGuard.observe(document.body, { childList: true, subtree: true, characterData: true });
  }
  return JSON.stringify({ n: n });
})()"#;
    let mut expr = PATCH_JS.replace("__OLD__", &serde_json::json!(old_label).to_string());
    expr = expr.replace("__NEW__", &serde_json::json!(display).to_string());
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("n").and_then(|x| x.as_u64()).map(|h| h as u32)
}

/// Daftar id sesi yang pane-nya terbuka di layar (kosong = beranda).
pub async fn ui_open_session_ids(port: u16) -> Option<Vec<String>> {
    let expr = r#"JSON.stringify([...document.querySelectorAll('[data-session-id]')].map((e) => e.getAttribute('data-session-id')))"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    Some(
        parsed
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
    )
}

/// Jelajahi pohon fiber React dari akar; kirim setiap pasangan
/// (memoizedState, adaDispatch) yang berbentuk profil akun ke `kunjugi`.
/// Bentuk profil khas: {id: string>=8, username: string, avatarUrl: http}.
#[allow(dead_code)]
fn profile_probe_js(collect: &str) -> String {
    format!(
        r#"(() => {{
  const profil = (o) => o && typeof o === 'object' && !Array.isArray(o)
    && typeof o.id === 'string' && o.id.length >= 8
    && typeof o.username === 'string'
    && typeof o.avatarUrl === 'string' && o.avatarUrl.startsWith('http');
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {{
    if (!el) continue;
    for (const k of Object.keys(el)) {{
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) {{ rootFiber = el[k]; break; }}
    }}
    if (rootFiber) break;
  }}
  if (!rootFiber) return JSON.stringify([]);
  if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
  let g = 0;
  while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
  const seen = new Set();
  const stack = [rootFiber];
  const out = [];
  let jaga = 0;
  while (stack.length && jaga < 300000) {{
    const f = stack.pop();
    if (!f || seen.has(f)) continue;
    seen.add(f); jaga++;
    let h = f.memoizedState;
    let g2 = 0;
    while (h && g2++ < 300) {{
      const s = h.memoizedState;
      if (profil(s)) {collect}
      h = h.next;
    }}
    if (f.child) stack.push(f.child);
    if (f.sibling) stack.push(f.sibling);
  }}
  return JSON.stringify(out);
}})()"#,
        collect = collect
    )
}

/// Profil akun yang terlihat di state React (objek lengkap, unik per username).
#[allow(dead_code)]
pub async fn ui_read_profiles(port: u16) -> Option<Vec<Value>> {
    let expr = profile_probe_js(
        r#"{ out.push(JSON.stringify(s)); }"#,
    );
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let mut out: Vec<Value> = Vec::new();
    for item in parsed.as_array()? {
        if let Ok(o) = serde_json::from_str::<Value>(item.as_str()?) {
            let u = o.get("username").and_then(|x| x.as_str()).unwrap_or("");
            if !u.is_empty() && !out.iter().any(|x| x.get("username").and_then(|y| y.as_str()) == Some(u)) {
                out.push(o);
            }
        }
    }
    Some(out)
}

/// Semua username profil yang terlihat di state React (untuk verifikasi).
#[allow(dead_code)]
pub async fn ui_profile_usernames(port: u16) -> Option<Vec<String>> {
    let expr = profile_probe_js(
        r#"{ out.push(s.username); }"#,
    );
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let mut out = Vec::new();
    for u in parsed.as_array()? {
        if let Some(s) = u.as_str() {
            if !s.is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        }
    }
    Some(out)
}

#[allow(dead_code)]
const MUTATE_JS: &str = r#"(() => {
  const NEW = __NEW__;
  const profil = (o) => o && typeof o === 'object' && !Array.isArray(o)
    && typeof o.id === 'string' && o.id.length >= 8
    && typeof o.username === 'string'
    && typeof o.avatarUrl === 'string' && o.avatarUrl.startsWith('http');
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {
    if (!el) continue;
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
    }
    if (rootFiber) break;
  }
  if (!rootFiber) return JSON.stringify({ hit: 0, why: 'root' });
  if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
  let g = 0;
  while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
  const seen = new Set();
  const stack = [rootFiber];
  const disentuh = new Set();
  let hit = 0;
  let jaga = 0;
  while (stack.length && jaga < 300000) {
    const f = stack.pop();
    if (!f || seen.has(f)) continue;
    seen.add(f); jaga++;
    let h = f.memoizedState;
    let g2 = 0;
    while (h && g2++ < 300) {
      const s = h.memoizedState;
      if (profil(s) && !disentuh.has(s)) {
        disentuh.add(s);
        Object.assign(s, NEW);
        hit++;
      }
      h = h.next;
    }
    if (f.child) stack.push(f.child);
    if (f.sibling) stack.push(f.sibling);
  }
  // nudge: paksa React mengevaluasi ulang (fokus + visibility) agar chip
  // merender dengan profil yang sudah dimutasi
  try {
    window.dispatchEvent(new Event('focus'));
    document.dispatchEvent(new Event('visibilitychange'));
  } catch (e) {}
  return JSON.stringify({ hit: hit });
})()"#;

/// Perbarui profil akun di state React TANPA memuat ulang: mutasi langsung
/// objek profil (semua salinan) + nudge re-render. React 19 aplikasi ini
/// tidak menyimpan dispatch pada queue, sehingga mutasi langsung adalah
/// satu-satunya jalan. `new_profile_json` = objek profil lengkap.
#[allow(dead_code)]
pub async fn inject_account_profile(port: u16, new_profile_json: &str) -> Option<u32> {
    let expr = MUTATE_JS.replace("__NEW__", new_profile_json);
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("hit").and_then(|x| x.as_u64()).map(|h| h as u32)
}

pub struct FastAccountUiResult {
    pub already_active: bool,
    pub hits: u32,
    pub patched: u32,
    pub label_lama: Option<String>,
    pub label_kini: Option<String>,
}

/// Jalur cepat ganti akun di UI dalam SATU evaluasi CDP (tanpa jeda 1500ms dan
/// tanpa berulang kali menjelajahi 300.000 node fiber):
/// 1) Baca label chip saat ini; bila sudah sama dengan `display`, langsung selesai.
/// 2) Jelajahi fiber React SEKALI untuk memutasi semua objek profil yang ada.
/// 3) Tambal langsung chip `[data-testid="login-trigger"]` + menu portal Radix
///    dan pasang MutationObserver penjaga (`window.__zrChipGuard`).
pub async fn fast_apply_account_ui(
    port: u16,
    new_info_json: &str,
    baru_username: &str,
    display: &str,
) -> Option<FastAccountUiResult> {
    const FAST_JS: &str = r#"(() => {
  const INFO = __INFO__;
  const USERNAME = __USERNAME__;
  const DISPLAY = __DISPLAY__;
  const readChipLabel = () => {
    const b = document.querySelector('[data-testid="login-trigger"]');
    if (!b) return '';
    const aria = (b.getAttribute('aria-label') || '').trim();
    if (aria) return aria;
    const span = b.querySelector('span');
    return span ? (span.textContent || '').trim() : '';
  };
  const labelLama = readChipLabel();
  if (DISPLAY && labelLama && labelLama.toLowerCase() === DISPLAY.toLowerCase()) {
    return JSON.stringify({ already: true, hits: 0, patched: 0, lama: labelLama, kini: labelLama });
  }
  const profil = (o) => o && typeof o === 'object' && !Array.isArray(o)
    && typeof o.id === 'string' && o.id.length >= 8
    && typeof o.username === 'string'
    && typeof o.avatarUrl === 'string' && o.avatarUrl.startsWith('http');
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {
    if (!el) continue;
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
    }
    if (rootFiber) break;
  }
  let hits = 0;
  if (rootFiber) {
    if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
    let g = 0;
    while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
    const seen = new Set();
    const stack = [rootFiber];
    const disentuh = new Set();
    let jaga = 0;
    while (stack.length && jaga < 300000) {
      const f = stack.pop();
      if (!f || seen.has(f)) continue;
      seen.add(f); jaga++;
      let h = f.memoizedState;
      let g2 = 0;
      while (h && g2++ < 300) {
        const s = h.memoizedState;
        if (profil(s) && !disentuh.has(s)) {
          disentuh.add(s);
          if (INFO && typeof INFO === 'object') {
            for (const k of ['id', 'user_id']) {
              if (typeof INFO[k] === 'string' && INFO[k].length >= 8) s[k] = INFO[k];
            }
            if (typeof INFO.email === 'string' && INFO.email.includes('@')) s.email = INFO.email;
          }
          if (USERNAME) {
            s.username = USERNAME;
            if ('displayName' in s) s.displayName = USERNAME;
            if ('name' in s) s.name = USERNAME;
          }
          hits++;
        }
        h = h.next;
      }
      if (f.child) stack.push(f.child);
      if (f.sibling) stack.push(f.sibling);
    }
    try {
      window.dispatchEvent(new Event('focus'));
      document.dispatchEvent(new Event('visibilitychange'));
    } catch (e) {}
  }
  let patched = 0;
  if (DISPLAY) {
    const OLD = labelLama || DISPLAY;
    const NEW = DISPLAY;
    const letter = (s) => (s.trim()[0] || '').toUpperCase();
    window.__zrChipWant = NEW;
    window.__zrChipPrev = OLD;
    const patchChip = () => {
      const c = document.querySelector('[data-testid="login-trigger"]');
      if (!c) return;
      const want = window.__zrChipWant || NEW;
      if ((c.getAttribute('aria-label') || '') !== want) { c.setAttribute('aria-label', want); patched++; }
      for (const el of c.querySelectorAll('*')) {
        if (el.childElementCount) continue;
        const t = (el.textContent || '').trim();
        if (!t) continue;
        if (t.length === 1) {
          const L = letter(want);
          if (L && t !== L) { el.textContent = L; patched++; }
        } else if (/^[A-Za-z0-9._-]{2,}$/.test(t) && t !== want) {
          el.textContent = want; patched++;
        }
      }
      for (const img of c.querySelectorAll('img[alt]')) {
        if (img.alt !== want) { img.alt = want; patched++; }
      }
    };
    const patchMenus = () => {
      const prev = window.__zrChipPrev || OLD;
      const want = window.__zrChipWant || NEW;
      for (const m of document.querySelectorAll('[role="menu"], [data-radix-popper-content-wrapper]')) {
        for (const el of m.querySelectorAll('*')) {
          if (el.childElementCount) continue;
          if ((el.textContent || '').trim() === prev) { el.textContent = want; patched++; }
        }
      }
    };
    patchChip();
    patchMenus();
    if (!window.__zrChipGuard && window.__zrChipWant !== window.__zrChipPrev) {
      window.__zrChipGuard = new MutationObserver(() => { patchChip(); patchMenus(); });
      window.__zrChipGuard.observe(document.body, { childList: true, subtree: true, characterData: true });
    }
  }
  const labelKini = readChipLabel();
  return JSON.stringify({ already: false, hits, patched, lama: labelLama, kini: labelKini });
})()"#;
    let info_val = serde_json::from_str::<Value>(new_info_json).unwrap_or(Value::Null);
    let expr = FAST_JS
        .replace("__INFO__", &info_val.to_string())
        .replace("__USERNAME__", &serde_json::json!(baru_username).to_string())
        .replace("__DISPLAY__", &serde_json::json!(display).to_string());
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    let non_empty = |k: &str| {
        parsed
            .get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    Some(FastAccountUiResult {
        already_active: parsed.get("already").and_then(|x| x.as_bool()).unwrap_or(false),
        hits: parsed.get("hits").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        patched: parsed.get("patched").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        label_lama: non_empty("lama"),
        label_kini: non_empty("kini"),
    })
}

/// Tunggu pane sesi terbuka kembali di dokumen BARU setelah reload.
/// Marker usia dokumen (performance.now kecil) menjamin ini bukan dokumen lama.
pub async fn wait_session_pane_restored(port: u16, before: &[String], timeout_ms: u64) -> bool {
    if before.is_empty() {
        return false;
    }
    let expr = r#"JSON.stringify({t: Math.round(performance.now()), ids: [...document.querySelectorAll('[data-session-id]')].map((e) => e.getAttribute('data-session-id'))})"#;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let Some(v) = cdp_eval(port, expr).await else { continue };
        let Ok(parsed) = serde_json::from_str::<Value>(&v) else { continue };
        let t = parsed.get("t").and_then(|x| x.as_f64()).unwrap_or(f64::MAX);
        if t > 5000.0 {
            continue; // masih dokumen lama
        }
        if let Some(ids) = parsed.get("ids").and_then(|x| x.as_array()) {
            let buka: Vec<&str> = ids.iter().filter_map(|x| x.as_str()).collect();
            if !buka.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Suruh renderer UI me-mount ulang (Page.reload via CDP). Host & semua proses
/// sesi tidak disentuh; setelah mount ulang, Root menjalankan
/// oauthService.restoreCachedSessionState yang membaca credentials.json baru.
pub async fn reload_app_ui(port: u16) -> bool {
    use futures_util::{SinkExt, StreamExt};
    let Some(ws_url) = find_ui_ws_url(port).await else {
        return false;
    };
    let Ok(req) = ws_url.into_client_request() else {
        return false;
    };
    let Ok(Ok((mut ws, _))) =
        tokio::time::timeout(Duration::from_millis(4000), tokio_tungstenite::connect_async(req)).await
    else {
        return false;
    };
    let sent = ws
        .send(Message::Text(
            json!({"id": 1, "method": "Page.reload", "params": {"ignoreCache": false}}).to_string(),
        ))
        .await
        .is_ok();
    if !sent {
        let _ = ws.close(None).await;
        return false;
    }
    // tunggu ack; koneksi yang diputus target justru tanda reload terjadi
    let acked = tokio::time::timeout(Duration::from_millis(5000), async {
        while let Some(ev) = ws.next().await {
            match ev {
                Ok(Message::Text(t)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                            return true;
                        }
                    }
                }
                Ok(Message::Close(_)) | Err(_) => return true,
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    let _ = ws.close(None).await;
    acked
}

/// Hapus cache kuota renderer: semua kunci localStorage berawalan
/// "zcode:usage-entitlement" (snapshot entitlement "Today's balance" / bar
/// kuota GLM, TTL 10 menit). Temuan app.asar: widget kuota membaca snapshot
/// dari cache ini dan sebagian mematikan auto-refresh — setelah ganti akun,
/// tanpa pembersihan ini bar masih menampilkan kuota akun LAMA sampai user
/// mengirim pesan pertama. Return = jumlah kunci yang dihapus.
pub async fn clear_usage_entitlement_cache(port: u16) -> Option<u32> {
    let expr = r#"(() => {
      try {
        const ks = Object.keys(window.localStorage || {})
          .filter((k) => k.indexOf('zcode:usage-entitlement') === 0);
        for (const k of ks) { window.localStorage.removeItem(k); }
        return JSON.stringify({ n: ks.length });
      } catch (e) { return JSON.stringify({ n: 0 }); }
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("n").and_then(|x| x.as_u64()).map(|h| h as u32)
}

/// Baca stempel `cachedAt` TERBARU dari kunci cache entitlement renderer (ms
/// epoch versi Date.now() renderer). 0 bila belum ada cache sama sekali.
/// Hook entitlement aplikasi (temuan app.asar 3.16.2: useUsageEntitlement)
/// menulis ulang localStorage HANYA setelah fetch baru berhasil — jadi nilai
/// yang bertambah setelah perintah refresh adalah bukti kuota akun baru
/// benar-benar sudah ditarik dan panel "Today's balance" sudah diperbarui.
pub async fn usage_cache_newest_at(port: u16) -> Option<i64> {
    let expr = r#"(() => {
      let m = 0;
      try {
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            if (typeof j.cachedAt === 'number' && j.cachedAt > m) m = j.cachedAt;
          } catch (e) {}
        }
      } catch (e) {}
      return JSON.stringify({ m });
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("m").and_then(|x| x.as_i64())
}

/// Normalisasi nama model untuk pencocokan seed: persis aturan aplikasi
/// (`ect` di app.asar — buang prefiks "model:", "_" menjadi "-", kecilkan).
fn norm_model(s: &str) -> String {
    s.trim()
        .trim_start_matches("model:")
        .replace('_', "-")
        .to_lowercase()
}

/// Susun peta seed panel kuota dari respons mentah billing:
/// nama model ternormalisasi -> {remaining, number, reset(ms)}.
pub fn seeds_from_balance(raw: &Value) -> serde_json::Map<String, Value> {
    let arr = raw
        .get("balances")
        .and_then(|v| v.as_array())
        .or_else(|| raw.get("data").and_then(|d| d.get("balances")).and_then(|v| v.as_array()));
    let mut out = serde_json::Map::new();
    for b in arr.into_iter().flatten() {
        let total = b.get("total_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if total <= 0.0 {
            continue;
        }
        let remaining = b.get("remaining_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let reset = b
            .get("period_end")
            .and_then(|v| v.as_f64())
            .map(|f| (f as i64).saturating_mul(1000))
            .filter(|t| *t > 0);
        let seed = json!({"remaining": remaining, "number": total, "reset": reset});
        for k in ["show_name", "entitlement_id"] {
            if let Some(name) = b.get(k).and_then(|v| v.as_str()) {
                let n = norm_model(name);
                if !n.is_empty() {
                    out.insert(n, seed.clone());
                }
            }
        }
    }
    out
}

/// SEMAI + TULIS LANGSUNG state panel kuota di renderer — tanpa memuat ulang
/// layar, tanpa fetch lewat aplikasi:
///
/// 1. Cache localStorage entitlement disinkronkan dengan `seeds` (data kuota
///    akun aktif dari API) — dipakai hook saat panel di-mount berikutnya.
/// 2. State hook React `{snapshot, loading, error}` milik widget kuota yang
///    SEDANG ter-mount ditimpa lewat `hook.queue.dispatch(...)` — panel
///    ter-render ulang seketika. Inilah satu-satunya jalur yang pasti kena:
///    fungsi `refresh` hook tidak terjangkau traversal fiber (tersimpan
///    sebagai [fn, deps] useCallback), dan snapshot memo layanan renderer
///    (Vst) mengalahkan cache localStorage saat mount — terbukti panel
///    tetap menampilkan akun lama walau cache sudah benar.
///
/// Slot state dijaga ketat: hanya yang memuat snapshot kuota sungguhan
/// (snapshot.quota.limits = array) yang disentuh. Return (cache, state).
pub async fn seed_and_patch_quota(port: u16, seeds: &str) -> Option<(u32, u32)> {
    if seeds.trim().is_empty() {
        return Some((0, 0));
    }
    let mut expr = String::from("(() => { const seeds = ");
    expr.push_str(seeds);
    expr.push_str(
        r#";
      const norm = (s) => String(s ?? '').replace(/^model:/i, '').replace(/_/g, '-').toLowerCase();
      const patchLimits = (limits) => {
        let ubah = false;
        for (const lim of limits) {
          const models = (lim.usageDetails ?? []).map((d) => norm(d.modelCode));
          for (const m of models) {
            const seed = seeds[m];
            if (seed && typeof seed.remaining === 'number' && typeof seed.number === 'number' && seed.number > 0) {
              lim.remaining = seed.remaining;
              lim.number = seed.number;
              if (typeof lim.percentage === 'number') lim.percentage = seed.remaining / seed.number;
              if (seed.reset) {
                lim.nextResetTime = seed.reset;
                if (lim.periodEnd) lim.periodEnd = seed.reset;
                if (lim.expiresAt) lim.expiresAt = seed.reset;
              }
              ubah = true;
              break;
            }
          }
        }
        return ubah;
      };
      const templateTerbaru = () => {
        let best = null;
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            const lims = j && j.snapshot && j.snapshot.quota && j.snapshot.quota.limits;
            if (Array.isArray(lims) && (!best || (j.cachedAt ?? 0) > best.cachedAt)) {
              best = { cachedAt: j.cachedAt ?? 0, snapshot: j.snapshot };
            }
          } catch (e) {}
        }
        return best ? best.snapshot : null;
      };
      const buatSnapshot = (lama) => {
        const base = (lama && lama.quota && Array.isArray(lama.quota.limits) && lama.quota.limits.length)
          ? lama : templateTerbaru();
        if (!base) return null;
        let snap;
        try { snap = JSON.parse(JSON.stringify(base)); } catch (e) { return null; }
        if (!snap.quota || !Array.isArray(snap.quota.limits)) return null;
        if (!patchLimits(snap.quota.limits)) return null;
        snap.generatedAt = Date.now();
        if (typeof snap.serverTime === 'number') snap.serverTime = Math.floor(Date.now() / 1000);
        return snap;
      };
      // 1) sinkronkan cache localStorage (untuk mount panel berikutnya)
      let nCache = 0;
      try {
        const ls = window.localStorage || {};
        for (const k of Object.keys(ls)) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(ls.getItem(k));
            const snap = buatSnapshot(j && j.snapshot);
            if (snap) { j.cachedAt = Date.now(); j.snapshot = snap; ls.setItem(k, JSON.stringify(j)); nCache++; }
          } catch (e) {}
        }
      } catch (e) {}
      // 2) timpa state hook {snapshot, loading, error} yang ter-mount
      let rootFiber = null;
      for (const el of [document.body.firstElementChild, document.body]) {
        if (!el) continue;
        for (const k of Object.keys(el)) {
          if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
        }
        if (rootFiber) break;
      }
      if (!rootFiber) return JSON.stringify({ cache: nCache, state: 0, why: 'root' });
      if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
      let g = 0;
      while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
      const seen = new Set();
      const stack = [rootFiber];
      let nState = 0;
      let jaga = 0;
      while (stack.length && jaga++ < 300000) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        let h = f.memoizedState;
        let g2 = 0;
        while (h && g2++ < 400) {
          const s = h.memoizedState;
          const quotaSnapshot = s && typeof s === 'object' && !Array.isArray(s)
            && s.snapshot && typeof s.snapshot === 'object'
            && s.snapshot.quota && Array.isArray(s.snapshot.quota.limits);
          if (quotaSnapshot && ('loading' in s) && ('error' in s)
              && h.queue && typeof h.queue.dispatch === 'function') {
            const snap = buatSnapshot(s.snapshot);
            if (snap) {
              try { h.queue.dispatch({ snapshot: snap, loading: false, error: null }); nState++; } catch (e) {}
            }
          }
          h = h.next;
        }
        if (f.child) stack.push(f.child);
        if (f.sibling) stack.push(f.sibling);
      }
      // 3) pasang pengamat pembuka panel (idempoten) dalam satu evaluasi yang sama
      //    supaya tidak perlu evaluasi CDP & penjelajahan 300k fiber kedua kalinya
      try {
        const patchDariCache = () => {
          const latest = templateTerbaru();
          if (!latest) return 0;
          let rf = null;
          for (const el of [document.body.firstElementChild, document.body]) {
            if (!el) continue;
            for (const k of Object.keys(el)) {
              if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rf = el[k]; break; }
            }
            if (rf) break;
          }
          if (!rf) return 0;
          if (rf.stateNode && rf.stateNode.current) rf = rf.stateNode.current;
          let gg = 0;
          while (rf.return && gg++ < 500) rf = rf.return;
          const sn = new Set();
          const st = [rf];
          let nn = 0, jg = 0;
          while (st.length && jg++ < 300000) {
            const ff = st.pop();
            if (!ff || sn.has(ff)) continue;
            sn.add(ff);
            let hh = ff.memoizedState, gg2 = 0;
            while (hh && gg2++ < 400) {
              const ss = hh.memoizedState;
              const qs = ss && typeof ss === 'object' && !Array.isArray(ss)
                && ss.snapshot && typeof ss.snapshot === 'object'
                && ss.snapshot.quota && Array.isArray(ss.snapshot.quota.limits);
              if (qs && ('loading' in ss) && ('error' in ss)
                  && hh.queue && typeof hh.queue.dispatch === 'function') {
                try {
                  const cp = JSON.parse(JSON.stringify(latest));
                  cp.generatedAt = Date.now();
                  hh.queue.dispatch({ snapshot: cp, loading: false, error: null });
                  nn++;
                } catch (e) {}
              }
              hh = hh.next;
            }
            if (ff.child) st.push(ff.child);
            if (ff.sibling) st.push(ff.sibling);
          }
          return nn;
        };
        if (window.__zrQuotaARM && window.__zrQuotaARM.disarm) window.__zrQuotaARM.disarm();
        let terakhir = 0, jumlah = 0, tunda = null;
        const kick = () => {
          const now = Date.now();
          if (now - terakhir < 1200 || jumlah >= 4) return;
          terakhir = now; jumlah++;
          try { patchDariCache(); } catch (e) {}
        };
        const mo = new MutationObserver((muts) => {
          for (const mu of muts) {
            for (const nd of mu.addedNodes) {
              if (!nd || nd.nodeType !== 1) continue;
              const cocok = (nd.matches && nd.matches('[role="dialog"],[role="menu"],[role="listbox"],[data-state="open"]'))
                || (nd.querySelector && nd.querySelector('[role="dialog"],[role="menu"],[role="listbox"],[data-state="open"]'));
              if (cocok) {
                if (tunda) clearTimeout(tunda);
                tunda = setTimeout(kick, 250);
                return;
              }
            }
          }
        });
        mo.observe(document.body, { childList: true, subtree: true });
        const stop = setTimeout(() => { try { mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; }, 300000);
        window.__zrQuotaARM = { armedAt: Date.now(), disarm: () => { clearTimeout(stop); try { if (tunda) clearTimeout(tunda); mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; } };
      } catch (e) {}
      return JSON.stringify({ cache: nCache, state: nState });
    })()"#,
    );
    let v = cdp_eval(port, &expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    Some((
        parsed.get("cache").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        parsed.get("state").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
    ))
}

/// Diagnostik penyegaran widget kuota terhadap renderer ZCode yang SEDANG
/// jalan (perintah tersembunyi `zr __kuota-diag`): dump kunci cache
/// entitlement + isinya, petakan fiber React (root terlihat? berapa fiber
/// dijelajahi? bentuk hook apa yang ada?), picu refresh di tempat, lalu
/// pantau apakah cache ditulis ulang (tanda fetch baru benar-benar terjadi).
/// Mengembalikan rangkuman teks; None bila kanal debugging tidak ditemukan.
pub async fn diag_quota_refresh() -> Option<String> {
    const SCAN_JS: &str = r#"(() => {
      const stat = { root: false, visited: 0, hookStates: 0, withRefresh: 0,
        cl: 0, em: 0, sample: [] };
      let rootFiber = null;
      for (const el of [document.body.firstElementChild, document.body]) {
        if (!el) continue;
        for (const k of Object.keys(el)) {
          if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
        }
        if (rootFiber) break;
      }
      if (!rootFiber) return JSON.stringify({ ...stat, why: 'root' });
      stat.root = true;
      if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
      let g = 0;
      while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
      const seen = new Set();
      const stack = [rootFiber];
      let jaga = 0;
      while (stack.length && jaga++ < 300000) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        stat.visited++;
        let h = f.memoizedState;
        let g2 = 0;
        while (h && g2++ < 300) {
          const s = h.memoizedState;
          if (s && typeof s === 'object') {
            stat.hookStates++;
            if (typeof s.refresh === 'function') {
              stat.withRefresh++;
              if (s.entitlements && ('enabledStartPlanProviderIds' in s)) stat.cl++;
              if (('snapshot' in s) && ('loading' in s) && ('error' in s)) stat.em++;
              if (stat.sample.length < 8) {
                stat.sample.push(Object.keys(s).filter((k) => k !== 'refresh').slice(0, 8));
              }
            }
          }
          h = h.next;
        }
        if (f.child) stack.push(f.child);
        if (f.sibling) stack.push(f.sibling);
      }
      return JSON.stringify(stat);
    })()"#;
    const DUMP_JS: &str = r#"(() => {
      const rows = [];
      try {
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            const s = j.snapshot ?? {};
            rows.push({
              k,
              cachedAt: j.cachedAt ?? null,
              provider: s.provider?.id ?? null,
              generatedAt: s.generatedAt ?? null,
              limits: (s.quota?.limits ?? []).slice(0, 6).map((l) => ({
                type: l.type ?? null,
                remaining: l.remaining ?? null,
                number: l.number ?? null,
                reset: l.nextResetTime ?? null,
              })),
            });
          } catch (e) { rows.push({ k, err: String(e) }); }
        }
      } catch (e) {}
      return JSON.stringify(rows);
    })()"#;
    let port = discover_debug_port().await?;
    let mut out = format!("[diag] port CDP = {}\n", port);
    out.push_str(&format!(
        "[diag] fiber React: {}\n",
        cdp_eval(port, SCAN_JS).await.unwrap_or_else(|| String::from("(eval gagal)"))
    ));
    out.push_str(&format!(
        "[diag] cache sebelum:\n{}\n",
        cdp_eval(port, DUMP_JS).await.unwrap_or_else(|| String::from("(eval gagal)"))
    ));
    let t0 = usage_cache_newest_at(port).await.unwrap_or(0);
    let n = refresh_usage_widgets(port).await.unwrap_or(0);
    out.push_str(&format!("[diag] pemicu refresh ditemukan = {} · cachedAt t0 = {}\n", n, t0));
    for i in 0..12u32 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let t = usage_cache_newest_at(port).await.unwrap_or(0);
        if t > t0 {
            out.push_str(&format!(
                "[diag] cache DITULIS ULANG (+{} ms) pada pantauan #{}:\n{}\n",
                t - t0,
                i + 1,
                cdp_eval(port, DUMP_JS).await.unwrap_or_else(|| String::from("(eval gagal)"))
            ));
            return Some(out);
        }
    }
    out.push_str("[diag] cache TIDAK ditulis ulang dalam ~8 detik -- refresh di tempat gagal senyap (normal saat panel tertutup).\n");
    // uji penyemaian: baca nilai limit cache saat ini lalu tulis ulang NILAI
    // YANG SAMA lewat jalur seed_usage_cache (aman) — membuktikan jalur
    // penyemaian panel bekerja di renderer hidup
    const EXTRACT_JS: &str = r#"(() => {
      let best = null;
      for (const k of Object.keys(window.localStorage || {})) {
        if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
        try {
          const j = JSON.parse(window.localStorage.getItem(k));
          const lims = j && j.snapshot && j.snapshot.quota && j.snapshot.quota.limits;
          if (!Array.isArray(lims)) continue;
          const m = {};
          for (const lim of lims) {
            for (const d of (lim.usageDetails ?? [])) {
              const key = String(d.modelCode ?? '').replace(/^model:/i, '').replace(/_/g, '-').toLowerCase();
              if (!key) continue;
              m[key] = { remaining: lim.remaining ?? 0, number: lim.number ?? 0, reset: lim.nextResetTime ?? null };
            }
          }
          if (Object.keys(m).length && (!best || (j.cachedAt ?? 0) > best.cachedAt)) {
            best = { cachedAt: j.cachedAt ?? 0, seeds: m };
          }
        } catch (e) {}
      }
      return JSON.stringify(best ? best.seeds : null);
    })()"#;
    let Some(seeds) = cdp_eval(port, EXTRACT_JS).await else {
        out.push_str("[diag] uji semaian: eval gagal.\n");
        return Some(out);
    };
    if seeds == "null" {
        out.push_str("[diag] uji semaian: tidak ada cache dengan limits untuk disemai.\n");
        return Some(out);
    }
    let t1 = usage_cache_newest_at(port).await.unwrap_or(0);
    match seed_and_patch_quota(port, &seeds).await {
        Some((cache, state)) if cache > 0 || state > 0 => {
            let t2 = usage_cache_newest_at(port).await.unwrap_or(0);
            out.push_str(&format!(
                "[diag] uji semaian: OK -- cache={} state(hook)={} (cachedAt {} -> {})\n",
                cache, state, t1, t2
            ));
        }
        lain => out.push_str(&format!("[diag] uji semaian: GAGAL ({:?})\n", lain)),
    }
    Some(out)
}

/// Memicu PEMBARUAN HANYA WIDGET KUOTA (tanpa memuat ulang layar): jelajahi
/// pohon fiber React dan panggil fungsi `refresh` internal hook entitlement —
/// bentuk hasil hook yang dikenal (temuan app.asar):
///   { entitlements, enabledStartPlanProviderIds, refresh }  (hook CL, bar GLM)
///   { snapshot, loading, error, refresh }                   (hook EM)
/// Panggilan `refresh({force,silent,reason:'auth'})` adalah pola yang DIPAKAI
/// aplikasi sendiri saat identitas berubah: widget men-fetch ulang snapshot
/// lewat usageStatsService (main process membaca credentials.json TERBARU dari
/// disk) lalu memutakhirkan state-nya — percakapan & bagian layar lain
/// tidak tersentuh. Return = jumlah fungsi refresh yang dipanggil.
pub async fn refresh_usage_widgets(port: u16) -> Option<u32> {
    let v = cdp_eval(port, WALK_REFRESH_JS).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("n").and_then(|x| x.as_u64()).map(|h| h as u32)
}

/// Jelajahi pohon fiber React dan panggil fungsi `refresh` hook entitlement
/// (bentuk CL: {entitlements, enabledStartPlanProviderIds, refresh} dan EM:
/// {snapshot, loading, error, refresh}) — dipakai refresh_usage_widgets dan
/// pengamat panel di arm_quota_auto_refresh.
// ---------- FAILOVER PERMINTAAN DI HOST (app-server) ----------
//
// Temuan REA: request model dieksekusi di proses HOST ("app-server",
// ZCode.exe zcode.cjs app-server --stdio — Electron sebagai Node), BUKAN di
// renderer (bukti live: counter fetch/XHR renderer = 0 selama turn aktif).
// Host membaca credentials.json per-request; ketika kuota habis, response
// SSE membawa "exceed quota limit" (responseStatus 200), runtime mem-bocorkan
// error ke turn dengan retryable:false — turn mati seketika, dan jarak antar
// request di agent loop (~0.3 dtk) lebih cepat dari penggantian akun apapun.
//
// Solusi (permintaan eksplisit pengguna — tangkap, tahan, ganti, lepas):
// tool meluncurkan ZCode dengan NODE_OPTIONS=--inspect=0 sehingga tiap
// app-server mendengarkan inspector Node; watcher memasang wrapper di
// globalThis.fetch host: response provider yang membawa error kuota DITAHAN,
// Authorization diganti token akun sehat (__zrSpareToken), request yang SAMA
// diulang, dan response baru dilepaskan ke runtime — turn tidak pernah tahu
// ada kegagalan. Wrapper pasif untuk semua request lain.

/// Enumerasi port LISTEN milik SEMUA proses ZCode.exe (main + anak
/// app-server): return (pid, port).
#[cfg(windows)]
fn zcode_all_listening_ports() -> Vec<(u32, u16)> {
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
        let mut out: Vec<(u32, u16)> = rows
            .iter()
            .filter(|r| r.dwState == 2 && owners.contains(&r.dwOwningPid))
            .map(|r| {
                let p = r.dwLocalPort as u16;
                (r.dwOwningPid, p.swap_bytes())
            })
            .filter(|(_, p)| *p > 0)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(target_os = "linux")]
fn zcode_all_listening_ports() -> Vec<(u32, u16)> {
    use std::collections::HashMap;

    // Peta inode socket -> port lokal untuk semua socket TCP berstatus LISTEN (0A)
    let mut inode_to_port: HashMap<u64, u16> = HashMap::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(txt) = std::fs::read_to_string(path) else { continue };
        for line in txt.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 || cols[3] != "0A" {
                continue;
            }
            let Some(hex_port) = cols[1].rsplit(':').next() else { continue };
            let Ok(port) = u16::from_str_radix(hex_port, 16) else { continue };
            if port == 0 {
                continue;
            }
            let Ok(inode) = cols[9].parse::<u64>() else { continue };
            if inode > 0 {
                inode_to_port.insert(inode, port);
            }
        }
    }
    if inode_to_port.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<(u32, u16)> = Vec::new();
    for pid in crate::zproc::get_zcode_pids() {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{}/fd", pid)) else { continue };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else { continue };
            let s = target.to_string_lossy();
            let Some(rest) = s.strip_prefix("socket:[") else { continue };
            let Some(num) = rest.strip_suffix(']') else { continue };
            if let Ok(inode) = num.parse::<u64>() {
                if let Some(&port) = inode_to_port.get(&inode) {
                    out.push((pid, port));
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn zcode_all_listening_ports() -> Vec<(u32, u16)> {
    Vec::new()
}

/// Temukan SEMUA inspector Node app-server: probe /json/list di tiap port
/// listening ZCode, ambil target type "node" (bukan UI page CDP).
/// Return daftar (pid, ws_url).
pub async fn discover_node_inspectors() -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = Vec::new();
    for (pid, port) in zcode_all_listening_ports() {
        if out.iter().any(|(_, w)| w.contains(&format!(":{}", port))) {
            continue;
        }
        let targets: Option<Value> = tokio::time::timeout(Duration::from_millis(1200), async {
            let spec = zr_net::RequestSpec::get(format!("http://127.0.0.1:{}/json/list", port))
                .total_timeout(Duration::from_millis(1000))
                .redirects(false);
            let body = http_client().send(spec).await.ok()?.text().await.ok()?;
            serde_json::from_str::<Value>(&body).ok()
        })
        .await
        .ok()
        .flatten();
        let Some(v) = targets else { continue };
        let Some(arr) = v.as_array() else { continue };
        for t in arr {
            let tipe = t.get("type").and_then(|x| x.as_str()).unwrap_or("");
            let url = t.get("url").and_then(|x| x.as_str()).unwrap_or("");
            let ws = t
                .get("webSocketDebuggerUrl")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            // inspector Node: type "node", script-nya app-server/plugin host
            if tipe == "node" && ws.starts_with("ws://") && (url.contains("app-server") || url.contains("zcode.cjs") || url.contains("__zcode-plugin-host"))
            {
                out.push((pid, ws));
            }
        }
    }
    out
}

/// Runtime.evaluate ke WS inspector manapun (protokol sama dengan CDP).
pub async fn inspector_eval(ws_url: &str, expression: &str) -> Option<String> {
    use futures_util::{SinkExt, StreamExt};
    let req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(ws_url).ok()?;
    let (mut ws, _) = tokio::time::timeout(Duration::from_millis(3000), tokio_tungstenite::connect_async(req))
        .await
        .ok()?
        .ok()?;
    ws.send(Message::Text(
        json!({"id": 1, "method": "Runtime.evaluate", "params": {"expression": expression, "returnByValue": true, "awaitPromise": true}})
            .to_string(),
    ))
    .await
    .ok()?;
    let mut value = None;
    let _ = tokio::time::timeout(Duration::from_millis(6000), async {
        while let Some(ev) = ws.next().await {
            match ev {
                Ok(Message::Text(t)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                            value = v.pointer("/result/result/value").map(|x| x.to_string());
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

/// Bangun skrip injeksi `zr-hook.cjs` (versi terbaru) untuk dievaluasi via inspector Node.
/// Hook lama (v3/v4, header Authorization ganda) otomatis DIGANTI oleh versi baru.
pub fn host_failover_js() -> String {
    let v = crate::hosthook::HOOK_VERSION;
    format!(
        r#"(() => {{
  const prev = Number(globalThis.__zrHookVersion) || 0;
  if (prev >= {v}) return 'sudah-v' + prev;
  (() => {{
  {hook_cjs}
  }})();
  return (Number(globalThis.__zrHookVersion) || 0) >= {v}
    ? 'terpasang-v{v} (sebelumnya v' + prev + ')'
    : 'gagal: ' + String(globalThis.__zrHookInstallError || '?');
}})()"#,
        v = v,
        hook_cjs = crate::hosthook::HOOK_CJS
    )
}

/// Aktifkan Node inspector (`127.0.0.1:9229`) pada proses ZCode `app-server`
/// yang sudah terlanjur berjalan sebelum `zcode.cjs` ditambal (tanpa perlu
/// me-restart ZCode Desktop).
async fn aktifkan_inspector_app_server_hidup() {
    static LAST_TRY_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = crate::logging::now_ms();
    let prev = LAST_TRY_MS.load(Ordering::Relaxed);
    if now - prev < 25_000 {
        return;
    }
    LAST_TRY_MS.store(now, Ordering::Relaxed);

    #[cfg(windows)]
    {
        let exe = crate::zproc::resolve_zcode_exe();
        let _ = tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new("powershell");
            let ps_script = format!(
                "$z = '{}'; Get-CimInstance Win32_Process -Filter \"Name='ZCode.exe'\" | Where-Object {{ $_.CommandLine -match 'app-server' }} | ForEach-Object {{ $env:ELECTRON_RUN_AS_NODE='1'; & $z -e \"try{{process._debugProcess($($_.ProcessId))}}catch(e){{}}\" }}",
                exe.replace('\'', "''")
            );
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ps_script]);
            let _ = crate::zproc::run_output(&mut cmd, 4500);
        })
        .await;
    }
    #[cfg(target_os = "linux")]
    {
        // Di Linux/POSIX, sinyal SIGUSR1 adalah mekanisme native Node.js untuk
        // menyalakan inspector (127.0.0.1:9229) pada proses yang sedang berjalan.
        let _ = tokio::task::spawn_blocking(|| {
            for pid in crate::zproc::get_zcode_pids() {
                let Ok(raw) = std::fs::read(format!("/proc/{}/cmdline", pid)) else { continue };
                let cmdline = String::from_utf8_lossy(&raw).replace('\0', " ");
                if cmdline.contains("app-server") {
                    unsafe {
                        let _ = libc::kill(pid as libc::pid_t, libc::SIGUSR1);
                    }
                }
            }
        })
        .await;
    }
}

/// Pasang hook failover v3 di SEMUA app-server yang terjangkau + lapor status.
/// Return ringkasan untuk log; dipanggil watcher berkala (idempoten).
pub async fn pasang_failover_host(spare_token: Option<String>) -> String {
    let cjs_ok = crate::hosthook::pasang_ke_zcode_cjs();
    let pids = crate::zproc::get_zcode_pids();
    let awalan_flag = format!("v{}:", crate::hosthook::HOOK_VERSION);
    let hitung_flag_v3 = |daftar: &[u32]| -> usize {
        daftar
            .iter()
            .filter(|pid| {
                let p = crate::cfg::store_dir().join(format!("hook-alive-{}.flag", pid));
                std::fs::read_to_string(&p)
                    .map(|s| s.trim().starts_with(awalan_flag.as_str()))
                    .unwrap_or(false)
            })
            .count()
    };
    let mut flag_hidup = hitung_flag_v3(&pids);
    let mut inspectors = discover_node_inspectors().await;

    // Bila ZCode sedang berjalan namun belum ada app-server yang ber-flag v3
    // dan belum ada port inspector yang terbuka, nyalakan inspector via _debugProcess.
    if flag_hidup == 0 && inspectors.is_empty() && !pids.is_empty() {
        aktifkan_inspector_app_server_hidup().await;
        inspectors = discover_node_inspectors().await;
    }

    if inspectors.is_empty() {
        let status_cjs = if cjs_ok {
            "terpasang di zcode.cjs"
        } else {
            "belum terpasang di zcode.cjs"
        };
        let status_spare = if spare_token.as_deref().map_or(false, |t| !t.is_empty()) {
            "siap"
        } else {
            "kosong"
        };
        return format!(
            "zr-hook v{} ({}, proses aktif ber-hook: {}, spare: {})",
            crate::hosthook::HOOK_VERSION, status_cjs, flag_hidup, status_spare
        );
    }

    let skrip_v3 = host_failover_js();
    let mut dipasang = 0;
    let mut sudah = 0;
    let mut spare_ok = false;
    for (_, ws) in &inspectors {
        if let Some(v) = inspector_eval(ws, &skrip_v3).await {
            if v.contains("terpasang") {
                dipasang += 1;
            } else if v.contains("sudah") {
                sudah += 1;
            }
        }
        if let Some(tok) = &spare_token {
            let expr = format!("globalThis.__zrSpareToken = {}; 'ok'", serde_json::json!(tok));
            if let Some(v) = inspector_eval(ws, &expr).await {
                if v.contains("ok") {
                    spare_ok = true;
                }
            }
        }
    }
    flag_hidup = hitung_flag_v3(&pids);
    format!(
        "zr-hook v{} aktif (inspector={} · {} baru / {} sudah · flag={} · cadangan: {})",
        crate::hosthook::HOOK_VERSION,
        inspectors.len(),
        dipasang,
        sudah,
        flag_hidup,
        if spare_ok { "siap" } else if spare_token.is_some() { "gagal" } else { "kosong" }
    )
}

// ---------- pindah model di UI (GLM-5.3-Flash <-> GLM-5.4) ----------
//
// Temuan REA (app.asar 3.16.2 + 3.19.0, terverifikasi live lewat kanal debugging):
// - selector model chat = button[data-testid="chat-model-select-trigger"],
//   aria-label-nya "GLM-5.3-Flash Max" (model + level pikir terakhir) dan
//   data-model-current-value-nya "custom:account%3Azai-start-plan:GLM-5.3-Flash".
// - Di ZCode <=3.16.2: dropdownnya [role="menu"] (Radix DropdownMenu) berisi
//   [role="menuitemradio"] dengan data-testid "chat-model-select-item-...:<Model>".
// - Di ZCode >=3.19.0: dropdown diganti Radix Popover gabungan
//   [data-testid="composer-model-panel"] (role="dialog") berisi [role="listbox"]
//   dengan button[role="option"] ber-data-testid "chat-model-select-item-...:<Model>"
//   (klik item TIDAK otomatis menutup popover agar slider Effort bisa diatur).
// - Klik sintetis (pointerdown/mousedown/pointerup/mouseup/click) diterima
//   UI di kedua versi: model benar-benar berganti lewat jalur resmi aplikasi
//   (store + RPC session/setModel dijalankan aplikasinya sendiri), lalu panel
//   ditutup kembali lewat klik-luar / Escape.

/// Urutan klik sintetis pada tengah elemen yang cocok dengan selector JS.
fn js_click_element(selector_js: &str) -> String {
    format!(
        r#"(() => {{
      const el = ({sel});
      if (!el) return 'no-el';
      if (el.disabled || el.getAttribute('aria-disabled') === 'true' || el.getAttribute('data-model-option-locked') === 'true') {{
        return 'disabled';
      }}
      try {{ el.scrollIntoView({{ block: 'nearest', inline: 'nearest' }}); }} catch (_) {{}}
      const r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) return 'hidden';
      const o = {{ bubbles: true, cancelable: true, view: window, clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 }};
      el.dispatchEvent(new PointerEvent('pointermove', {{ ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }}));
      el.dispatchEvent(new PointerEvent('pointerdown', {{ ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse', buttons: 1 }}));
      el.dispatchEvent(new MouseEvent('mousedown', o));
      el.dispatchEvent(new PointerEvent('pointerup', {{ ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }}));
      el.dispatchEvent(new MouseEvent('mouseup', o));
      el.dispatchEvent(new MouseEvent('click', o));
      return 'clicked';
    }})()"#,
        sel = selector_js
    )
}

/// Ekspresi JS untuk mencari tombol trigger selector model yang tampak di layar.
fn js_visible_model_trigger() -> &'static str {
    r#"(() => {
      const all = [...document.querySelectorAll('[data-testid="chat-model-select-trigger"]')];
      return all.find((el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }) || all[0] || null;
    })()"#
}

/// Ekspresi JS untuk mencari item model `target` di dropdown/popover ZCode
/// (mendukung button[role="option"] di 3.19.0+ maupun [role="menuitemradio"] di 3.16.2).
fn js_find_model_item(target: &str) -> String {
    let target_json = serde_json::to_string(target).unwrap_or_else(|_| String::from("\"\""));
    format!(
        r#"(() => {{
      const want = ({t}).trim().toLowerCase();
      if (!want) return null;
      const sufColon = ':' + want;
      const sufSlash = '/' + want;
      const exactTid = 'chat-model-select-item-' + want;
      const els = [...document.querySelectorAll(
        '[data-testid^="chat-model-select-item-"], [role="option"][data-testid], [role="menuitemradio"][data-testid]'
      )];
      return els.find((el) => {{
        const r = el.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) return false;
        const tid = (el.getAttribute('data-testid') || '').toLowerCase();
        if (tid.endsWith(sufColon) || tid.endsWith(sufSlash) || tid === exactTid) return true;
        const titleSpan = el.querySelector('span[title]');
        if (titleSpan && (titleSpan.getAttribute('title') || '').trim().toLowerCase() === want) return true;
        return false;
      }}) || null;
    }})()"#,
        t = target_json
    )
}

/// Model dari label selector ("GLM-5.3-Flash Max" -> "GLM-5.3-Flash"): kata
/// terakhir yang merupakan level pikir dibuang bila ada.
pub fn model_of_label(label: &str) -> String {
    let mut parts: Vec<&str> = label.trim().split_whitespace().collect();
    if let Some(last) = parts.last() {
        let l = last.to_lowercase();
        if matches!(l.as_str(), "max" | "high" | "medium" | "low" | "off" | "minimal" | "none" | "xhigh") && parts.len() > 1 {
            parts.pop();
        }
    }
    parts.join(" ")
}

/// Label model yang TAMPIL di selector chat ("GLM-5.3-Flash Max"). None =
/// selector tidak ada (tidak ada chat terbuka) atau kosong.
pub async fn ui_selected_model(port: u16) -> Option<String> {
    let expr = r#"(() => {
      const all = [...document.querySelectorAll('[data-testid="chat-model-select-trigger"]')];
      const b = all.find((el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }) || all[0];
      if (!b) return '';
      const aria = (b.getAttribute('aria-label') || '').trim();
      if (aria) return aria;
      const cur = (b.getAttribute('data-model-current-value') || '').trim();
      if (cur) {
        const last = cur.split(':').pop() || cur;
        if (last) return last;
      }
      return (b.textContent || '').trim();
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let v = v.trim().to_string();
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// Cek apakah dropdown / popover pemilihan model di ZCode sedang terbuka
/// (misalnya karena pengguna sedang mengklik atau memilih provider/model).
pub async fn ui_is_model_menu_open(port: u16) -> bool {
    let expr = r#"(() => {
      const m = document.querySelector('[data-testid="composer-model-panel"], [role="menu"]');
      if (!m) return 'closed';
      const r = m.getBoundingClientRect();
      return (r.width > 10 && r.height > 10) ? 'open' : 'closed';
    })()"#;
    cdp_eval(port, expr).await.as_deref() == Some("open")
}

/// Tutup dropdown / popover model bila masih terbuka: klik-luar di titik aman
/// (mengenai backdrop / area chat di luar panel) dan fallback Escape.
/// Mengembalikan true bila panel memang sempat terbuka.
async fn ui_close_model_menu(port: u16) -> bool {
    let expr = r#"(() => {
      const sel = '[data-testid="composer-model-panel"], [role="menu"]';
      const m = document.querySelector(sel);
      if (!m) return 'already-closed';
      const r = m.getBoundingClientRect();
      const px = r.x >= 56
        ? Math.round(r.x - 48)
        : (r.right + 48 < window.innerWidth ? Math.round(r.right + 48) : 8);
      const py = Math.max(8, Math.round(r.y + 16));
      const tgt = document.elementFromPoint(px, py) || document.body;
      const o = { bubbles: true, cancelable: true, view: window, clientX: px, clientY: py };
      tgt.dispatchEvent(new PointerEvent('pointerdown', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse', buttons: 1 }));
      tgt.dispatchEvent(new MouseEvent('mousedown', o));
      tgt.dispatchEvent(new PointerEvent('pointerup', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }));
      tgt.dispatchEvent(new MouseEvent('mouseup', o));
      tgt.dispatchEvent(new MouseEvent('click', o));
      if (document.querySelector(sel)) {
        m.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true, cancelable: true }));
      }
      return document.querySelector(sel) ? 'still-open' : 'closed';
    })()"#;
    let res = cdp_eval(port, expr).await;
    res.as_deref() != Some("already-closed")
}

/// Ganti model di ZCode yang sedang berjalan lewat dropdown/popover model — jalur UI
/// resmi aplikasi (store + RPC session/setModel dijalankan ZCode sendiri,
/// pilihan juga tersimpan sebagai model terakhir workspace). target: nama
/// model persis, mis. "GLM-5.4" / "GLM-5.3-Flash". true = label selector
/// benar-benar berubah ke target.
pub async fn ui_switch_model(port: u16, target: &str) -> bool {
    let target_lc = target.to_lowercase();
    for _ in 0..2u32 {
        if let Some(label) = ui_selected_model(port).await {
            if model_of_label(&label).to_lowercase() == target_lc {
                let _ = ui_close_model_menu(port).await;
                return true;
            }
        }
        if ui_close_model_menu(port).await {
            tokio::time::sleep(Duration::from_millis(45)).await;
        }
        let buka = js_click_element(js_visible_model_trigger());
        if cdp_eval(port, &buka).await.as_deref() != Some("clicked") {
            tokio::time::sleep(Duration::from_millis(120)).await;
            continue;
        }
        let klik = js_click_element(&js_find_model_item(target));
        let mut item_clicked = false;
        let open_deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        while tokio::time::Instant::now() < open_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if cdp_eval(port, &klik).await.as_deref() == Some("clicked") {
                item_clicked = true;
                break;
            }
        }
        if !item_clicked {
            let _ = cdp_eval(port, &klik).await;
        }
        let switch_deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
        while tokio::time::Instant::now() < switch_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if let Some(label) = ui_selected_model(port).await {
                if model_of_label(&label).to_lowercase() == target_lc {
                    let _ = ui_close_model_menu(port).await;
                    return true;
                }
            }
        }
    }
    // menu/popover bisa tertinggal terbuka — pastikan tertutup apa pun hasilnya
    let _ = ui_close_model_menu(port).await;
    false
}

/// Input TERPERCAYA lewat satu sesi CDP: klik composer, sisipkan teks via
/// Input.insertText (setara ketikan fisik - diterima editor kaya yang
/// menolak execCommand), kirim dengan Enter terpercaya, lalu verifikasi.
/// Return keterangan hasil untuk log.
#[allow(dead_code)]
pub async fn cdp_composer_send(port: u16, text: &str) -> Option<String> {
    cdp_composer_send_ex(port, text, false).await
}

/// `paksa` = lewati guard banner (dipakai saat log CLI SUDAH membuktikan
/// turn mati, mis. `turn.failed` reason=auth_failed).
#[allow(dead_code)]
pub async fn cdp_composer_send_ex(port: u16, text: &str, paksa: bool) -> Option<String> {
    use futures_util::{SinkExt, StreamExt};
    let Some(ws_url) = find_ui_ws_url(port).await else { return None };
    let Ok(req) = ws_url.into_client_request() else { return None };
    let Ok(Ok((mut ws, _))) =
        tokio::time::timeout(Duration::from_millis(4000), tokio_tungstenite::connect_async(req)).await
    else {
        return None;
    };
    async fn rpc(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        id: u64,
        method: &str,
        params: Value,
    ) -> Option<Value> {
        ws.send(Message::Text(
            json!({"id": id, "method": method, "params": params}).to_string(),
        ))
        .await
        .ok()?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(5000);
        while tokio::time::Instant::now() < deadline {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                            return Some(v);
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                _ => {}
            }
        }
        None
    }
    // 1) guard + ekstrak teks user terakhir + posisi composer (satu eval)
    let expr1 = with_banner_fn(r#"(() => {
      const adaError = __zrBanner() !== '';
      const allRows = [...document.querySelectorAll('[data-testid^="v4-row-"]')];
      const rows = allRows.filter((r) => (r.className || '').includes('group/user-row'));
      const last = rows[rows.length - 1];
      if (!last && allRows.length === 0) return JSON.stringify({ ok: false, why: 'tidak ada pesan user di pane' });
      let teks = '';
      if (last) {
        const klon = last.cloneNode(true);
        for (const b of klon.querySelectorAll('button')) b.remove();
        teks = (klon.textContent || '').trim();
      }
      const ed = document.querySelector('[data-testid="v4-composer-input"]');
      if (!ed) return JSON.stringify({ ok: false, why: 'composer tidak ada' });
      const draftLen = (ed.textContent || '').trim().length;
      if (draftLen > 0) return JSON.stringify({ ok: false, why: 'composer sedang berisi draf user' });
      const r = ed.getBoundingClientRect();
      return JSON.stringify({ ok: true, adaError, jmlUserRow: rows.length, teks: teks.slice(0, 4000),
        cx: Math.round(r.x + r.width / 2), cy: Math.round(r.y + r.height / 2) });
    })()"#);
    let Some(v) = rpc(&mut ws, 1, "Runtime.evaluate", json!({"expression": expr1, "returnByValue": true})).await else {
        let _ = ws.close(None).await; return None;
    };
    let Some(g) = v
        .pointer("/result/result/value")
        .and_then(|x| x.as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    else {
        let _ = ws.close(None).await; return None;
    };
    if g.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        let kenapa = g.get("why").and_then(|x| x.as_str()).unwrap_or("?").to_string();
        let _ = ws.close(None).await;
        return Some(format!("gagal: {}", kenapa));
    }
    if !paksa && g.get("adaError").and_then(|x| x.as_bool()) != Some(true) {
        let _ = ws.close(None).await;
        return Some(String::from("lewati: tidak ada bubble error kuota di pane terbuka"));
    }
    let jml_sebelum = g.get("jmlUserRow").and_then(|x| x.as_u64()).unwrap_or(0);
    let cx = g.get("cx").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let cy = g.get("cy").and_then(|x| x.as_f64()).unwrap_or(0.0);
    // 2) klik terpercaya ke composer (menaruh caret)
    for tipe in ["mouseMoved", "mousePressed", "mouseReleased"] {
        let _ = rpc(&mut ws, 10, "Input.dispatchMouseEvent", json!({
            "type": tipe, "x": cx, "y": cy, "button": "left",
            "clickCount": if tipe == "mouseMoved" { 0 } else { 1 }
        })).await;
    }
    tokio::time::sleep(Duration::from_millis(180)).await;
    // 3) Input.insertText (terpercaya - setara ketikan)
    let _ = rpc(&mut ws, 20, "Input.insertText", json!({ "text": text })).await;
    tokio::time::sleep(Duration::from_millis(180)).await;
    // 4) verifikasi teks masuk composer
    let _ = rpc(&mut ws, 30, "Runtime.evaluate", json!({
        "expression": r#"(() => { const ed = document.querySelector('[data-testid="v4-composer-input"]'); return JSON.stringify({ panjang: (ed && ed.textContent || '').trim().length }); })()"#,
        "returnByValue": true })).await;
    // 5) Enter terpercaya
    for (id, tipe, txt) in [(40u64, "rawKeyDown", "\r"), (41, "keyUp", "")] {
        let _ = rpc(&mut ws, id, "Input.dispatchKeyEvent", json!({
            "type": tipe, "modifiers": 0, "windowsVirtualKeyCode": 13,
            "code": "Enter", "key": "Enter", "text": txt
        })).await;
    }
    tokio::time::sleep(Duration::from_millis(900)).await;
    // 6) verifikasi akhir: composer kosong (pesan berhasil disubmit)
    let Some(v2) = rpc(&mut ws, 50, "Runtime.evaluate", json!({
        "expression": r#"(() => { const ed = document.querySelector('[data-testid="v4-composer-input"]'); const kosong = !ed || (ed.textContent || '').trim().length === 0; const rows = [...document.querySelectorAll('[data-testid^="v4-row-"]')].filter((r) => (r.className || '').includes('group/user-row')).length; const masihBanner = /Start Plan quota has been used up|exceed quota limit|Provider authentication failed/i.test((document.body && document.body.innerText) || ''); return JSON.stringify({ kosong, rows, masihBanner }); })()"#,
        "returnByValue": true })).await else {
        let _ = ws.close(None).await; return None;
    };
    let _ = ws.close(None).await;
    let ok_akhir = v2
        .pointer("/result/result/value")
        .and_then(|x| x.as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .map(|v| {
            let kosong = v.get("kosong").and_then(|x| x.as_bool()).unwrap_or(false);
            let rows_naik = v.get("rows").and_then(|x| x.as_u64()).unwrap_or(0) > jml_sebelum;
            let banner_hilang = !v.get("masihBanner").and_then(|x| x.as_bool()).unwrap_or(true);
            kosong && (rows_naik || banner_hilang || jml_sebelum > 0)
        })
        .unwrap_or(false);
    Some(if ok_akhir {
        String::from("ok (percakapan dilanjutkan otomatis via composer)")
    } else {
        String::from("gagal: composer tidak terkirim (insertText/Enter ditolak)")
    })
}

/// Upaya terbaik MELANJUTKAN turn yang mati karena kuota: cari tombol
/// retry/regenerate yang terlihat di percakapan dan klik yang terakhir
/// (klik sintetis sama dengan yang diterima dropdown model). true = tombol
/// ditemukan & diklik; false = tidak ada affordance yang dikenal (UI ZCode
/// 3.16.2 tidak menampilkan tombol retry setelah kegagalan kuota — pemanggil
/// harus memberi panduan "kirim ulang pesan terakhir").
pub async fn klik_lanjutkan_turn(port: u16) -> Option<bool> {
    let expr = r#"(() => {
      const cocok = (s) => /^(retry|regenerate|regenerate response|try again|coba lagi|ulangi)$/i.test((s || '').trim());
      let target = null;
      for (const el of document.querySelectorAll('button, [role="button"]')) {
        const aria = (el.getAttribute('aria-label') || '').trim();
        const tid = el.getAttribute('data-testid') || '';
        if (cocok(aria) || /retry|regenerate/i.test(tid)) { target = el; } // ambil yang TERAKHIR
      }
      if (!target) return JSON.stringify({ klik: 0 });
      const r = target.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) return JSON.stringify({ klik: 0 });
      const o = { bubbles: true, cancelable: true, view: window, clientX: r.x + r.width / 2, clientY: r.y + r.height / 2 };
      target.dispatchEvent(new PointerEvent('pointermove', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }));
      target.dispatchEvent(new PointerEvent('pointerdown', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse', buttons: 1 }));
      target.dispatchEvent(new MouseEvent('mousedown', o));
      target.dispatchEvent(new PointerEvent('pointerup', { ...o, pointerId: 1, isPrimary: true, pointerType: 'mouse' }));
      target.dispatchEvent(new MouseEvent('mouseup', o));
      target.dispatchEvent(new MouseEvent('click', o));
      return JSON.stringify({ klik: 1, aria: target.getAttribute('aria-label'), tid: target.getAttribute('data-testid') });
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("klik").and_then(|x| x.as_u64()).map(|k| k > 0)
}

/// Kirim tombol keyboard TERPERCAYA lewat CDP Input domain (setara keyboard
#[allow(dead_code)]
async fn cdp_input_key(port: u16, key: &str) -> bool {
    use futures_util::{SinkExt, StreamExt};
    let Some(ws_url) = find_ui_ws_url(port).await else { return false };
    let Ok(req) = ws_url.into_client_request() else { return false };
    let Ok(Ok((mut ws, _))) =
        tokio::time::timeout(Duration::from_millis(4000), tokio_tungstenite::connect_async(req)).await
    else {
        return false;
    };
    let (vk, code, text): (i64, &str, &str) = match key {
        "Enter" => (13, "Enter", "\r"),
        "Escape" => (27, "Escape", ""),
        _ => return false,
    };
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_millis() as u64 + 7)
        .unwrap_or(7);
    let kirim = |tipe: &str, tambahan: serde_json::Value| -> String {
        let mut p = json!({
            "type": tipe,
            "modifiers": 0,
            "windowsVirtualKeyCode": vk,
            "code": code,
            "key": key,
        });
        if let Value::Object(map) = &mut p {
            for (k, v) in tambahan.as_object().unwrap_or(&serde_json::Map::new()) {
                map.insert(k.clone(), v.clone());
            }
        }
        json!({"id": id, "method": "Input.dispatchKeyEvent", "params": p}).to_string()
    };
    let _ = ws.send(Message::Text(kirim(
        "keyDown",
        json!({ "text": text, "unmodifiedText": text, "autoRepeat": false, "location": 0 }),
    )))
    .await;
    let _ = ws.send(Message::Text(kirim("keyUp", json!({})))).await;
    // baca dua ack (abaikan isinya; cukup pastikan koneksi hidup)
    let _ = tokio::time::timeout(Duration::from_millis(2500), async {
        while let Some(ev) = ws.next().await {
            match ev {
                Ok(Message::Text(_)) => {}
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    })
    .await;
    let _ = ws.close(None).await;
    true
}

/// Fungsi JS bersama: deteksi banner error yang MEMATIKAN turn di pane ZCode.
/// Return '' | 'quota' | 'auth'. Banner auth ("Provider authentication
/// failed", HTTP 401) dicek ketat: teks di dalam bubble chat / blok kode /
/// composer TIDAK dihitung, supaya isi percakapan tidak memicu auto-continue.
pub const ZR_BANNER_FN: &str = r#"const __zrBanner = () => {
  const body = document.body; if (!body) return '';
  const t = body.innerText || '';
  const reQ = /Start Plan quota has been used up|exceed quota limit|insufficient_quota|blocked due to unusual activity|quota.*exhausted/i;
  const reA = /Provider authentication failed|reason=auth_failed/i;
  if (reQ.test(t)) return 'quota';
  if (!reA.test(t)) return '';
  const w = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  let n;
  while ((n = w.nextNode())) {
    if (!reA.test(n.nodeValue || '')) continue;
    const el = n.parentElement;
    if (!el || el.closest('[data-testid^="v4-row-"], [data-testid="v4-composer-input"], pre, code')) continue;
    return 'auth';
  }
  return '';
};"#;

/// Jenis banner error yang sedang tampil: "" | "quota" | "auth".
pub async fn jenis_banner_ui(port: u16) -> String {
    cdp_eval(port, &with_banner_fn("(() => __zrBanner())()"))
        .await
        .map(|s| s.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

/// Bungkus ekspresi CDP agar `__zrBanner()` tersedia — dalam BLOK supaya
/// eval berulang tidak bentrok deklarasi `const` di scope global.
fn with_banner_fn(expr: &str) -> String {
    format!("{{ {}\n{} }}", ZR_BANNER_FN, expr)
}

/// Deteksi cepat apakah banner habis kuota ("Your Start Plan quota has been used up")
/// ATAU banner "Provider authentication failed" sedang tampil di pane ZCode Desktop.
#[allow(dead_code)]
pub async fn ada_banner_kuota_ui(port: u16) -> bool {
    !jenis_banner_ui(port).await.is_empty()
}

/// LANJUTKAN turn yang mati karena kuota — satu-satunya jalur: klik tombol
/// retry/regenerate bila UI menyediakan. TIDAK pernah mengetik apa pun ke
/// composer: dulu bila tombol tidak ada fungsi ini mengirim "Lanjutkan" (atau
/// pesan user terakhir) + Enter via input terpercaya, dan itu mengirim pesan
/// hantu ke panel yang sedang terbuka — ditiadakan atas permintaan pengguna.
/// Guard: hanya jalan bila bubble error kuota memang ada di pane terbuka.
/// Return keterangan hasil untuk log.
pub async fn lanjutkan_turn(port: u16) -> String {
    lanjutkan_turn_ex(port, false).await
}

/// Seperti [`lanjutkan_turn`]; `paksa` = turn terbukti mati dari log (guard
/// banner dilewati, guard draf composer tetap berlaku).
pub async fn lanjutkan_turn_ex(port: u16, paksa: bool) -> String {
    // ---- 1) guard: bubble error kuota harus ada di pane terbuka + teks user
    let expr_guard = with_banner_fn(r#"(() => {
      const adaError = __zrBanner() !== '';
      const rows = [...document.querySelectorAll('[data-testid^="v4-row-"]')];
      let lastUserIdx = -1;
      for (let i = rows.length - 1; i >= 0; i--) {
        if ((rows[i].className || '').includes('group/user-row')) {
          lastUserIdx = i;
          break;
        }
      }
      if (lastUserIdx < 0 && rows.length === 0) return JSON.stringify({ ok: false, why: 'tidak ada pesan user di pane' });
      const last = lastUserIdx >= 0 ? rows[lastUserIdx] : null;
      const adaAsistenSetelah = lastUserIdx < 0 ? true : (lastUserIdx < rows.length - 1);
      let teks = '';
      if (last) {
        const klon = last.cloneNode(true);
        for (const b of klon.querySelectorAll('button')) b.remove();
        teks = (klon.textContent || '').trim();
      }
      let adaRetry = false;
      for (const el of document.querySelectorAll('button, [role="button"]')) {
        const aria = (el.getAttribute('aria-label') || '').trim();
        const tid = el.getAttribute('data-testid') || '';
        if (/^(retry|regenerate|try again|coba lagi|ulangi)$/i.test(aria) || /retry|regenerate/i.test(tid)) { adaRetry = true; break; }
      }
      return JSON.stringify({ ok: true, adaError, adaRetry, adaAsistenSetelah, teks: teks.slice(0, 4000) });
    })()"#);
    let Some(v) = cdp_eval(port, &expr_guard).await else {
        return String::from("gagal: eval guard");
    };
    let Ok(g) = serde_json::from_str::<Value>(&v) else {
        return String::from("gagal: parse guard");
    };
    if g.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        let why = g.get("why").and_then(|x| x.as_str()).unwrap_or("?");
        return format!("gagal: {}", why);
    }
    if !paksa && g.get("adaError").and_then(|x| x.as_bool()) != Some(true) {
        return String::from("lewati: tidak ada bubble error kuota di pane terbuka");
    }
    // ---- 2) tombol retry resmi bila UI menyediakan ----
    if g.get("adaRetry").and_then(|x| x.as_bool()) == Some(true) {
        if let Some(true) = klik_lanjutkan_turn(port).await {
            return String::from("ok (tombol retry UI diklik)");
        }
    }
    // ---- 3) tanpa tombol retry -> berhenti. Jalur lama mengetik "Lanjutkan"
    // (atau pesan user terakhir) ke composer + Enter; itu mengirim pesan hantu
    // ke panel terbuka dan ditiadakan.
    String::from("lewati: tidak ada tombol retry di panel terbuka")
}
/// Mode uji resurrection: laporkan APA yang akan dilakukan tanpa mengirim.
pub async fn lanjutkan_turn_uji(port: u16) -> String {
    let expr = r#"(() => {
      const adaError = /Start Plan quota has been used up/i.test(document.body.innerText || '');
      const rows = [...document.querySelectorAll('[data-testid^="v4-row-"]')];
      const userRows = rows.filter((r) => (r.className || '').includes('group/user-row'));
      const last = userRows[userRows.length - 1];
      let adaRetry = false;
      for (const el of document.querySelectorAll('button, [role="button"]')) {
        const aria = (el.getAttribute('aria-label') || '').trim();
        const tid = el.getAttribute('data-testid') || '';
        if (/^(retry|regenerate|try again|coba lagi|ulangi)$/i.test(aria) || /retry|regenerate/i.test(tid)) { adaRetry = true; break; }
      }
      let teks = '';
      if (last) {
        const klon = last.cloneNode(true);
        for (const b of klon.querySelectorAll('button')) b.remove();
        teks = (klon.textContent || '').trim();
      }
      const ed = document.querySelector('[data-testid="v4-composer-input"]');
      return JSON.stringify({
        paneSesi: [...document.querySelectorAll('[data-session-id]')].map((e) => e.getAttribute('data-session-id')).slice(0, 3),
        adaError, adaRetry,
        jmlUserRow: userRows.length,
        teksPanjang: teks.length,
        teksDepan: teks.slice(0, 60),
        composerKosong: !ed || (ed.textContent || '').trim().length === 0,
      });
    })()"#;
    let Some(v) = cdp_eval(port, expr).await else {
        return String::from("gagal: eval");
    };
    format!("hasil uji: {}", v)
}

pub const WALK_REFRESH_JS: &str = r#"(() => {
  const cocok = (o) => o && typeof o === 'object' && typeof o.refresh === 'function' && (
    (o.entitlements && ('enabledStartPlanProviderIds' in o)) ||
    (('snapshot' in o) && ('loading' in o) && ('error' in o)));
  let rootFiber = null;
  for (const el of [document.body.firstElementChild, document.body]) {
    if (!el) continue;
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
    }
    if (rootFiber) break;
  }
  if (!rootFiber) return JSON.stringify({ n: 0, why: 'root' });
  if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
  let g = 0;
  while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
  const seen = new Set();
  const stack = [rootFiber];
  const dilakukan = new Set();
  let n = 0;
  let jaga = 0;
  while (stack.length && jaga++ < 300000) {
    const f = stack.pop();
    if (!f || seen.has(f)) continue;
    seen.add(f);
    let h = f.memoizedState;
    let g2 = 0;
    while (h && g2++ < 300) {
      const s = h.memoizedState;
      if (cocok(s) && !dilakukan.has(s.refresh)) {
        dilakukan.add(s.refresh);
        try { s.refresh({ force: true, silent: true, reason: 'auth' }); n++; } catch (e) {}
      }
      h = h.next;
    }
    if (f.child) stack.push(f.child);
    if (f.sibling) stack.push(f.sibling);
  }
  return JSON.stringify({ n: n });
})()"#;

/// PASANG pengamat panel kuota di renderer (idempoten): saat panel/popover
/// DIBUKA, state hook kuota yang baru termount ditimpa dengan snapshot dari
/// cache localStorage (yang disemai data akun baru saat switch) — panel
/// selalu menampilkan akun aktif tanpa reload layar. Pengamat berhenti
/// sendiri setelah 5 menit dan dibatasi 4 pemicu; dipasang ulang tiap switch.
#[allow(dead_code)]
pub async fn arm_quota_auto_refresh(port: u16) -> Option<bool> {
    let expr = r#"(() => {
      const patchDariCache = () => {
        let best = null;
        for (const k of Object.keys(window.localStorage || {})) {
          if (k.indexOf('zcode:usage-entitlement') !== 0) continue;
          try {
            const j = JSON.parse(window.localStorage.getItem(k));
            const lims = j && j.snapshot && j.snapshot.quota && j.snapshot.quota.limits;
            if (Array.isArray(lims) && (!best || (j.cachedAt ?? 0) > best.cachedAt)) {
              best = { cachedAt: j.cachedAt ?? 0, snapshot: j.snapshot };
            }
          } catch (e) {}
        }
        if (!best) return 0;
        let rootFiber = null;
        for (const el of [document.body.firstElementChild, document.body]) {
          if (!el) continue;
          for (const k of Object.keys(el)) {
            if (k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$')) { rootFiber = el[k]; break; }
          }
          if (rootFiber) break;
        }
        if (!rootFiber) return 0;
        if (rootFiber.stateNode && rootFiber.stateNode.current) rootFiber = rootFiber.stateNode.current;
        let g = 0;
        while (rootFiber.return && g++ < 500) rootFiber = rootFiber.return;
        const seen = new Set();
        const stack = [rootFiber];
        let n = 0, jaga = 0;
        while (stack.length && jaga++ < 300000) {
          const f = stack.pop();
          if (!f || seen.has(f)) continue;
          seen.add(f);
          let h = f.memoizedState;
          let g2 = 0;
          while (h && g2++ < 400) {
            const s = h.memoizedState;
            const quotaSnapshot = s && typeof s === 'object' && !Array.isArray(s)
              && s.snapshot && typeof s.snapshot === 'object'
              && s.snapshot.quota && Array.isArray(s.snapshot.quota.limits);
            if (quotaSnapshot && ('loading' in s) && ('error' in s)
                && h.queue && typeof h.queue.dispatch === 'function') {
              try {
                const snap = JSON.parse(JSON.stringify(best.snapshot));
                snap.generatedAt = Date.now();
                h.queue.dispatch({ snapshot: snap, loading: false, error: null });
                n++;
              } catch (e) {}
            }
            h = h.next;
          }
          if (f.child) stack.push(f.child);
          if (f.sibling) stack.push(f.sibling);
        }
        return n;
      };
      try { if (window.__zrQuotaARM && window.__zrQuotaARM.disarm) window.__zrQuotaARM.disarm(); } catch (e) {}
      let terakhir = 0, jumlah = 0, tunda = null;
      const kick = () => {
        const now = Date.now();
        if (now - terakhir < 1200 || jumlah >= 4) return;
        terakhir = now; jumlah++;
        try { patchDariCache(); } catch (e) {}
      };
      const mo = new MutationObserver((muts) => {
        for (const mu of muts) {
          for (const nd of mu.addedNodes) {
            if (!nd || nd.nodeType !== 1) continue;
            const cocok = (nd.matches && nd.matches('[role="dialog"],[role="menu"],[role="listbox"],[data-state="open"]'))
              || (nd.querySelector && nd.querySelector('[role="dialog"],[role="menu"],[role="listbox"],[data-state="open"]'));
            if (cocok) {
              if (tunda) clearTimeout(tunda);
              tunda = setTimeout(kick, 250);
              return;
            }
          }
        }
      });
      mo.observe(document.body, { childList: true, subtree: true });
      const stop = setTimeout(() => { try { mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; }, 300000);
      window.__zrQuotaARM = { disarm: () => { clearTimeout(stop); try { if (tunda) clearTimeout(tunda); mo.disconnect(); } catch (e) {} window.__zrQuotaARM = null; } };
      let langsung = 0;
      try { langsung = patchDariCache(); } catch (e) {}
      return JSON.stringify({ ok: true, langsung });
    })()"#;
    let v = cdp_eval(port, expr).await?;
    let parsed: Value = serde_json::from_str(&v).ok()?;
    parsed.get("ok").and_then(|x| x.as_bool())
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
