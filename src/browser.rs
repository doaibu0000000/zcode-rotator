#![allow(dead_code)]
// browser.rs — LoginBrowser: jendela browser kecil dengan CDP (DevTools protocol)
// untuk mengisi form + mengklik otomatis (captcha tetap dikerjakan manusia),
// penjaga proses browser, dan sapu profil sisa. Port dari zcode-rotator.js.
use crate::device::DeviceProfile;
use crate::logging::{self, log_step};
use crate::net;
use crate::zproc::sleep_ms;
use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Klien HTTP untuk endpoint CDP lokal (127.0.0.1) — tanpa proxy.
fn cdp_client() -> std::sync::Arc<zr_net::HttpClient> {
    static C: OnceLock<std::sync::Arc<zr_net::HttpClient>> = OnceLock::new();
    C.get_or_init(|| {
        let cfg = zr_net::config::ClientConfig {
            shards: 1,
            max_retries: 0,
            ..zr_net::config::ClientConfig::default()
        };
        zr_net::HttpClient::new(cfg)
    })
    .clone()
}

/// GET ke endpoint CDP lokal, kembalikan body teks (lossy) — None bila gagal.
async fn cdp_get_text(port: u16, path: &str, timeout_ms: u64) -> Option<String> {
    let url = format!("http://127.0.0.1:{}{}", port, path);
    let spec = zr_net::RequestSpec::get(url)
        .total_timeout(Duration::from_millis(timeout_ms))
        .redirects(false);
    let resp = cdp_client().send(spec).await.ok()?;
    let bytes = resp.bytes().await.ok()?;
    Some(String::from_utf8_lossy(&bytes).to_string())
}

// pohon proses browser yang sedang dibuka tool (dibunuh saat proses keluar)
fn live_browser_pids() -> &'static Mutex<std::collections::HashSet<u32>> {
    static P: OnceLock<Mutex<std::collections::HashSet<u32>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

fn browser_exit_hook_installed() -> &'static Mutex<bool> {
    static B: OnceLock<Mutex<bool>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(false))
}

/// Dipanggil sebelum proses berakhir: bunuh semua browser yang diluncurkan tool.
pub fn kill_live_browsers_on_exit() {
    let pids: Vec<u32> = live_browser_pids().lock().unwrap().drain().collect();
    for pid in pids {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        #[cfg(unix)]
        {
            unsafe {
                let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        #[cfg(all(not(windows), not(unix)))]
        {
            let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        }
    }
}

/// Penjaga terpisah (PowerShell tersembunyi di Windows, /bin/sh detached di Unix):
/// bila proses tool mati mendadak sementara browser masih terbuka, semua proses
/// pemegang profil itu ditutup paksa + profilnya dihapus — browser tak pernah jadi yatim.
pub fn spawn_browser_watchdog(profile: &str) {
    #[cfg(windows)]
    let _ = (|| -> Option<()> {
        let prof = profile.replace('\'', "''");
        if prof.is_empty() {
            return None;
        }
        logging::ensure_dirs();
        let wd_log = crate::cfg::logs_dir()
            .join("watchdog.log")
            .to_string_lossy()
            .to_string()
            .replace('\'', "''");
        let script = String::from("$m=")
            + &std::process::id().to_string()
            + ";while($true){if(-not (Get-Process -Id $m -ErrorAction SilentlyContinue)){break};Start-Sleep -Milliseconds 600};"
            + "Get-CimInstance Win32_Process |"
            + "Where-Object { $_.Name -match '^(msedge|chrome|brave)\\.exe$' -and $_.CommandLine -like '*"
            + &prof
            + "*' } |"
            + "ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue };"
            + "Add-Content -LiteralPath '"
            + &wd_log
            + "' -Value ('['+(Get-Date -Format o)+'] tool pid='+$m+' mati -> browser profil login ditutup paksa oleh watchdog');"
            + "for($i=0;$i -lt 10;$i++){Start-Sleep -Milliseconds 1000;Remove-Item -LiteralPath '"
            + &prof
            + "' -Recurse -Force -ErrorAction SilentlyContinue;if(-not (Test-Path -LiteralPath '"
            + &prof
            + "')){break}}";
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            c.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        Some(())
    })();

    #[cfg(unix)]
    let _ = (|| -> Option<()> {
        use std::os::unix::process::CommandExt;
        if profile.is_empty() {
            return None;
        }
        logging::ensure_dirs();
        let sh_esc = |s: &str| s.replace('\'', "'\\''");
        let prof = sh_esc(profile);
        let wd_log = sh_esc(&crate::cfg::logs_dir().join("watchdog.log").to_string_lossy());
        let pid = std::process::id();
        let script = format!(
            "m={pid};prof='{prof}';log='{wd_log}';\
while kill -0 \"$m\" 2>/dev/null; do sleep 1; done;\
if [ -d /proc ]; then \
  for d in /proc/[0-9]*; do \
    p=\"${{d#/proc/}}\"; [ \"$p\" = \"$$\" ] && continue; \
    if [ -r \"$d/cmdline\" ] && tr '\\0' ' ' < \"$d/cmdline\" 2>/dev/null | grep -Fq -- \"$prof\"; then \
      kill -9 \"$p\" 2>/dev/null || true; \
    fi; \
  done; \
else \
  pkill -9 -f -- \"$prof\" 2>/dev/null || true; \
fi;\
printf '[%s] tool pid=%s mati -> browser profil login ditutup paksa oleh watchdog\\n' \"$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo now)\" \"$m\" >> \"$log\" 2>/dev/null || true;\
i=0; while [ \"$i\" -lt 10 ]; do sleep 1; rm -rf -- \"$prof\" 2>/dev/null || true; [ ! -e \"$prof\" ] && break; i=$((i+1)); done"
        );
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let _ = c.spawn();
        Some(())
    })();
}

pub fn register_live_browser(child: &Option<std::process::Child>, profile: &str) {
    if let Some(c) = child {
        live_browser_pids().lock().unwrap().insert(c.id());
    }
    let mut hook = browser_exit_hook_installed().lock().unwrap();
    if !*hook {
        *hook = true;
    }
    drop(hook);
    spawn_browser_watchdog(profile);
}

pub fn unregister_live_browser(child: &Option<std::process::Child>) {
    if let Some(c) = child {
        live_browser_pids().lock().unwrap().remove(&c.id());
    }
}

/// Bunuh SEMUA proses browser yang baris perintahnya memakai folder profil
/// sementara milik tool.
pub fn kill_browser_by_profile(profile: &str) {
    if profile.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        let prof = profile.replace('\'', "''");
        let ps = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='msedge.exe' OR Name='chrome.exe' OR Name='brave.exe'\" | Where-Object {{ $_.CommandLine -like '*{}*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}",
            prof
        );
        crate::zproc::run_output(Command::new("powershell").args(["-NoProfile", "-Command", &ps]), 20000);
    }
    #[cfg(target_os = "linux")]
    {
        let me = std::process::id();
        let Ok(rd) = std::fs::read_dir("/proc") else { return };
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            if pid == me || pid <= 1 {
                continue;
            }
            let Ok(raw) = std::fs::read(e.path().join("cmdline")) else { continue };
            if raw.is_empty() {
                continue;
            }
            let cmdline = String::from_utf8_lossy(&raw).replace('\0', " ");
            if cmdline.contains(profile) {
                unsafe {
                    let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = Command::new("pkill")
            .args(["-9", "-f", "--", profile])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Hapus folder profil sisa sesi login/klaim sebelumnya (pid pemiliknya sudah mati).
pub fn clean_stale_login_profiles() {
    let tmp = logging::tmp_dir();
    let Ok(rd) = std::fs::read_dir(&tmp) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let rest = match name.strip_prefix("zr-") {
            Some(r) => r,
            None => continue,
        };
        let after_kind = if let Some(r) = rest.strip_prefix("login-") {
            r
        } else if let Some(r) = rest.strip_prefix("klaim-") {
            r
        } else if let Some(r) = rest.strip_prefix("captcha-") {
            r
        } else {
            continue;
        };
        let pid_str: String = after_kind.chars().take_while(|c| c.is_ascii_digit()).collect();
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        if pid == std::process::id() {
            continue;
        }
        if crate::zproc::pid_alive(pid) {
            continue;
        }
        let _ = std::fs::remove_dir_all(e.path());
    }
}

/// Tulis preferensi profil browser SEBELUM jendela menyala: bubble
/// "Terjemahkan halaman?" dimatikan di tingkat profil (Chrome/Edge/Brave —
/// flag --disable-features saja tidak mempan di varian Edge/Brave), bahasa
/// sumber halaman diblokir dari tawaran terjemahan, plus bubble simpan
/// password & promo sinkron. Format tak dikenal diabaikan Chromium — aman.
pub fn write_profile_prefs(profile: &std::path::Path) {
    let _ = std::fs::create_dir_all(profile);
    let dir = profile.join("Default");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let prefs = serde_json::json!({
        "translate": { "enabled": false },
        "translate_blocked_languages": ["en", "id", "ms"],
        "edge_translate": { "enabled": false },
        "credentials_enable_service": false,
        "credentials_enable_autosignin": false,
        "sync_promo": { "show_on_first_run_allowed": false },
        // jangan biarkan browser berjalan di latar setelah jendela terakhir
        // ditutup — prosesnya harus benar-benar keluar supaya penutupan
        // jendela oleh user terdeteksi (is_alive) dan tool berhenti bersih
        "background_mode": { "enabled": false }
    });
    let _ = std::fs::write(
        dir.join("Preferences"),
        serde_json::to_string(&prefs).unwrap_or_default(),
    );
    // Local State (tingkat browser, bukan profil): togol translate Edge/Chrome
    let local_state = serde_json::json!({ "translate": { "enabled": false } });
    let _ = std::fs::write(profile.join("Local State"), local_state.to_string());
}

pub fn find_browser_exe() -> Option<String> {
    find_all_browser_exes().into_iter().next()
}

/// Semua browser terpasang (config dulu, lalu Chrome/Chromium/Edge/Brave) —
/// dipakai bergiliran per akun supaya stack browser (TLS/HTTP2) ikut bervariasi.
pub fn find_all_browser_exes() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let cfg_browser = crate::cfg::cfg().browser_exe.clone();
    if !cfg_browser.is_empty() {
        if std::path::Path::new(&cfg_browser).exists() {
            out.push(cfg_browser);
        } else if let Some(found) = crate::zproc::find_in_path(&cfg_browser) {
            out.push(found.to_string_lossy().to_string());
        }
    }
    #[cfg(windows)]
    {
        let la = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let candidates = [
            String::from("C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe"),
            String::from("C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe"),
            String::from("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"),
            String::from("C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe"),
            format!("{}\\Google\\Chrome\\Application\\chrome.exe", la),
            String::from("C:\\Program Files\\BraveSoftware\\Brave-Browser\\Application\\brave.exe"),
        ];
        for c in candidates {
            if std::path::Path::new(&c).exists() && !out.contains(&c) {
                out.push(c);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let mut seen_canon: std::collections::HashSet<PathBuf> = out
            .iter()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p)))
            .collect();
        let mut push_unique = |p: PathBuf| {
            let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen_canon.insert(canon) {
                out.push(p.to_string_lossy().to_string());
            }
        };
        let path_names = [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "microsoft-edge-stable",
            "brave-browser",
            "brave",
            "vivaldi",
            "vivaldi-stable",
            "google-chrome-beta",
            "microsoft-edge-beta",
        ];
        for name in path_names {
            if let Some(p) = crate::zproc::find_in_path(name) {
                push_unique(p);
            }
        }
        let abs_candidates = [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/microsoft-edge",
            "/usr/bin/microsoft-edge-stable",
            "/usr/bin/brave-browser",
            "/snap/bin/chromium",
            "/snap/bin/brave",
            "/var/lib/flatpak/exports/bin/com.google.Chrome",
            "/var/lib/flatpak/exports/bin/org.chromium.Chromium",
            "/var/lib/flatpak/exports/bin/com.brave.Browser",
            "/var/lib/flatpak/exports/bin/com.microsoft.Edge",
        ];
        for c in abs_candidates {
            let p = PathBuf::from(c);
            if p.is_file() {
                push_unique(p);
            }
        }
    }
    out
}

// ---------- ekspresi JS yang dijalankan di halaman ----------

pub fn fill_login_expression(email: &str, password: &str) -> String {
    let em = serde_json::to_string(email).unwrap_or_default();
    let pw = serde_json::to_string(password).unwrap_or_default();
    format!(
        r#"JSON.stringify((() => {{
    const vis = e => !!(e && e.offsetParent);
    const setVal = (el, v) => {{
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
      setter.call(el, v);
      el.dispatchEvent(new Event('input', {{ bubbles: true }}));
      el.dispatchEvent(new Event('change', {{ bubbles: true }}));
    }};
    const btn = [...document.querySelectorAll('button')].find(b => vis(b) && /continue with email/i.test(b.textContent || ''));
    if (btn) {{ btn.click(); return {{ stage: 'method' }}; }}
    const em = [...document.querySelectorAll('input')].find(e => vis(e) && (e.type === 'email' || /mail/i.test(e.name + e.placeholder)));
    const pw = [...document.querySelectorAll('input')].find(e => vis(e) && e.type === 'password');
    if (!em || !pw) return {{ stage: 'waiting' }};
    let changed = false;
    if (!em.value) {{ setVal(em, {em}); changed = true; }}
    if (!pw.value) {{ setVal(pw, {pw}); changed = true; }}
    return {{ stage: 'filled', changed }};
  }})())"#
    )
}

// Klik otomatis alur login: mulai verifikasi -> Sign in -> centang ToS -> Continue.
// Captcha tetap dikerjakan manusia — tool hanya menekan tombol-tombolnya.
pub fn auto_click_expression() -> String {
    String::from(
        r#"(function(){
    const vis = e => !!(e && e.offsetParent);
    const out = { verify: 0, signin: 0, tos: 0, approve: 0 };
    const capBody = document.getElementById('aliyunCaptcha-captcha-body');
    const capWin = document.getElementById('aliyunCaptcha-window-float');
    const capOpen = capWin && !capWin.classList.contains('aliyunCaptcha-hidden');
    // 1) bar captcha ada, popup masih tertutup, belum pernah diklik, email+password sudah terisi
    if (capBody && vis(capBody) && capWin && !capOpen && !capBody.dataset.zrClicked) {
      const em = document.querySelector('input[type="email"]');
      const pw = document.querySelector('input[type="password"]');
      if ((!em || em.value) && (!pw || pw.value)) {
        capBody.dataset.zrClicked = '1';
        capBody.click();
        out.verify = 1;
        return out;
      }
    }
    // 2) captcha sudah lulus -> klik Sign in
    if (/verification passed|verifikasi berhasil|验证通过/i.test(document.body ? document.body.innerText : '')) {
      const b = [...document.querySelectorAll('button')].find(x => vis(x) && !x.disabled && /^sign in$/i.test((x.textContent || '').trim()) && !x.dataset.zrClicked);
      if (b) {
        b.dataset.zrClicked = '1';
        b.click();
        out.signin = 1;
        return out;
      }
    }
    // 3+4) halaman persetujuan: checkbox ToS belum dicentang + tombol Continue/Approve
    let cb = [...document.querySelectorAll('input[type="checkbox"]')].find(c => vis(c) && !c.checked)
      || [...document.querySelectorAll('[role="checkbox"]')].find(c => vis(c) && c.getAttribute('aria-checked') !== 'true');
    const cont = [...document.querySelectorAll('button')].find(x => vis(x) && /^(continue|lanjutkan|setujui|approve|authorize|izinkan|accept|同意)$/i.test((x.textContent || '').trim()));
    if (cb && cont) {
      if (cb.click) { cb.click(); out.tos = 1; }
      const klik = () => {
        const c2 = [...document.querySelectorAll('button')].find(x => vis(x) && !x.disabled && /^(continue|lanjutkan|setujui|approve|authorize|izinkan|accept|同意)$/i.test((x.textContent || '').trim()) && !x.dataset.zrClicked);
        if (c2) { c2.dataset.zrClicked = '1'; c2.click(); }
      };
      if (!cont.disabled && !cont.dataset.zrClicked) { cont.dataset.zrClicked = '1'; cont.click(); out.approve = 1; }
      else setTimeout(klik, 600); // Continue baru aktif sesaat setelah checkbox dicentang
      return out;
    }
    return out;
  })()"#,
    )
}

pub fn approve_page_click_expression() -> String {
    String::from(
        r#"(function(){ const b = [...document.querySelectorAll('button')].find(x => x.offsetParent && !x.dataset.zrClicked && /approve|authorize|setujui|izinkan|accept|同意/i.test(x.textContent || '')); if (b) { b.dataset.zrClicked = '1'; b.click(); return 1; } return 0; })()"#,
    )
}

pub fn read_localstorage_token_expression() -> String {
    String::from(r#"(function(){ try { return localStorage.getItem("token") || ""; } catch (e) { return ""; } })()"#)
}

/// SATU sapuan otomasi signup per tik (dipanggil tiap ±450 ms oleh menu [4]):
/// isi form + klik captcha/tombol + baca status halaman — semuanya dalam SATU
/// evaluasi CDP. `document.body.innerText` (mahal: memaksa re-layout seluruh
/// halaman) dibaca SEKALI dan dipakai bersama; dulu tiga evaluasi terpisah
/// membacanya DUA KALI setiap 450 ms dan bersaing di main thread renderer
/// dengan pemuatan halaman + inisialisasi captcha — di PC kecil/sinyal lemot
/// itulah yang membuat captcha lama muncul dan jendela terasa berat.
pub fn signup_tick_expression(email: &str, password: &str, name: &str) -> String {
    let em = serde_json::to_string(email).unwrap_or_default();
    let pw = serde_json::to_string(password).unwrap_or_default();
    let nm = serde_json::to_string(name).unwrap_or_default();
    format!(
        r#"(() => {{
    const vis = e => !!(e && e.offsetParent);
    const out = {{ fill: {{ stage: 'waiting' }}, click: {{ verify: 0, submit: 0 }}, status: {{}} }};
    // ---- 1) isi form (ketik per karakter dengan jeda acak — nilai yang
    // muncul seketika tanpa satu pun ketikan adalah tanda otomasi yang kuat
    // bagi telemetri form)
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
    const typeInto = async (el, v) => {{
      try {{
        el.focus();
        for (let i = 1; i <= v.length; i++) {{
          setter.call(el, v.slice(0, i));
          el.dispatchEvent(new Event('input', {{ bubbles: true }}));
          await new Promise(r => setTimeout(r, 10 + Math.random() * 45));
        }}
        el.dispatchEvent(new Event('change', {{ bubbles: true }}));
      }} catch (e) {{}}
      el.removeAttribute('data-zr-typing');
    }};
    const em = [...document.querySelectorAll('input')].find(e => vis(e) && (e.type === 'email' || /mail/i.test(e.name + e.placeholder)));
    const pws = [...document.querySelectorAll('input')].filter(e => vis(e) && e.type === 'password');
    if (em && pws.length) {{
      const nm = [...document.querySelectorAll('input')].find(e => vis(e) && e.type === 'text' && e !== em && /name|nama/i.test(e.name + e.placeholder + e.id));
      const want = [[nm, {nm}], [em, {em}]].concat(pws.map(p => [p, {pw}]));
      let started = 0;
      for (const [el, v] of want) {{
        if (!el || el.value || el.dataset.zrTyping) continue;
        el.dataset.zrTyping = '1';
        typeInto(el, v);
        started++;
      }}
      out.fill = started ? {{ stage: 'typing', started }} : {{ stage: 'filled' }};
    }}
    // ---- 2) innerText SEKALI untuk keputusan klik + status halaman
    const t = (document.body && document.body.innerText) || '';
    // cooldown rate-limit ("Too many requests ... after N seconds"): selama
    // jendelanya berlaku JANGAN menekan apa pun — tiap klik menyegarkan
    // hitungan limit di server sehingga jendelanya tak pernah selesai
    // (dulu inilah sumber "too many" yang berulang sampai alur menyerah).
    // Cooldown dipasang sekali pada sighting pertama; begitu habis, tombol
    // boleh ditekan ulang dan bila halaman masih menolak, jendela baru
    // dipasang dari hitungan terbarunya.
    let rateLeft = 0;
    try {{
      const now = Date.now();
      const m = t.match(/too many[^\n]*?(\d+)\s*sec/i);
      // cooldown rate-limit disimpan di localStorage — TETAP HIDUP lintas
      // reload halaman (halaman dimuat ulang supaya captcha segar). Nilai
      // > 5 menit dianggap sisa sesi lama dan dibuang.
      let until = 0;
      try {{ until = +(localStorage.getItem('zrRateUntil') || 0); }} catch (e) {{}}
      if (until > now + 300000) until = 0;
      if (m && until <= now) {{
        until = now + (parseInt(m[1], 10) + 3) * 1000;
        try {{ localStorage.setItem('zrRateUntil', String(until)); }} catch (e) {{}}
      }}
      rateLeft = until > now ? Math.ceil((until - now) / 1000) : 0;
      if (rateLeft === 0) {{ try {{ localStorage.removeItem('zrRateUntil'); }} catch (e) {{}} }}
    }} catch (e) {{}}
    const passed = /verification passed|verifikasi berhasil|验证通过/i.test(t);
    const capBody = document.getElementById('aliyunCaptcha-captcha-body');
    const capWin = document.getElementById('aliyunCaptcha-window-float');
    const capOpen = capWin && !capWin.classList.contains('aliyunCaptcha-hidden');
    if (capBody && vis(capBody) && capWin && !capOpen && !capBody.dataset.zrClicked) {{
      const emq = document.querySelector('input[type="email"]');
      const pwq = document.querySelector('input[type="password"]');
      if ((!emq || emq.value) && (!pwq || pwq.value)) {{
        capBody.dataset.zrClicked = '1';
        capBody.click();
        out.click.verify = 1;
      }}
    }} else if (passed && rateLeft === 0) {{
      // Klik HANYA memakai verifikasi captcha yang lebih baru dari klik
      // terakhir: token captcha dipakai server SEKALI — klik ulang dengan
      // token lama selalu "captcha verification failed" dan hanya menambah
      // hitungan rate-limit. Pengecualian: dokumen yang belum pernah salah
      // boleh satu klik ulang "mentah" setelah 12 dtk tanpa error apa pun.
      const b = [...document.querySelectorAll('button')].find(x => vis(x) && !x.disabled && /^(create account|sign ?up|daftar)$/i.test((x.textContent || '').trim()));
      if (b) {{
        const last = +(b.dataset.zrSubmitAt || 0);
        const freshPass = +(document.body.dataset.zrPassedAt || 0);
        const deadRetry = !document.body.dataset.zrEverErr && Date.now() - last > 12000;
        if (Date.now() - last > 3000 && (freshPass > last || deadRetry)) {{
          b.dataset.zrSubmitAt = String(Date.now());
          b.click();
          out.click.submit = 1;
        }}
      }}
    }}
    // ---- 3) status halaman dari teks yang sama
    const err = (t.match(/already (?:exists|registered)[^\n]*|too many[^\n]*|rate ?limited[^\n]*|invalid[^\n]*|captcha[^\n]*(?:failed|required)[^\n]*|email domain[^\n]*|not supported[^\n]*/i) || [])[0] || '';
    // kesegaran captcha + jejak error — dibaca klik-block tick BERIKUTNYA
    if (err) document.body.dataset.zrEverErr = '1';
    if (passed && !document.body.dataset.zrPassedSeen) {{
      document.body.dataset.zrPassedSeen = '1';
      document.body.dataset.zrPassedAt = String(Date.now());
    }}
    if (!passed) {{
      delete document.body.dataset.zrPassedSeen;
      delete document.body.dataset.zrPassedAt;
    }}
    out.status = {{
      url: location.href,
      passed: passed,
      rate_left: rateLeft,
      err: err.slice(0, 160),
      sent: /check your (?:email|inbox)|verification email (?:has been )?sent|kami (?:telah )?mengirim/i.test(t)
    }};
    return out;
  }})()"#
    )
}

// ---------- kelas LoginBrowser ----------

/// Skrip preconnect captcha Aliyun: ditempel di SETIAP dokumen baru sebelum
/// skrip halaman berjalan, sehingga DNS+TCP+TLS ke CDN SDK captcha
/// (`o.alicdn.com`/`g.alicdn.com`) dan endpoint Aliyun Captcha Asia Tenggara
/// (HAR chat.z.ai 2026-12-20: `no8xfe.captcha-open-southeast.aliyuncs.com`,
/// `no8xfe-verify.captcha-open-southeast.aliyuncs.com`,
/// `cloudauth-device-dualstack.ap-southeast-1.aliyuncs.com`,
/// `static-captcha-sgp.aliyuncs.com`) sudah hangat saat widget captcha mount.
fn captcha_preconnect_script() -> String {
    String::from(
        r#"(function(){try{
  if (window.top !== window) return;
  var hosts = [
    'https://o.alicdn.com',
    'https://g.alicdn.com',
    'https://no8xfe.captcha-open-southeast.aliyuncs.com',
    'https://no8xfe-verify.captcha-open-southeast.aliyuncs.com',
    'https://cloudauth-device-dualstack.ap-southeast-1.aliyuncs.com',
    'https://static-captcha-sgp.aliyuncs.com'
  ];
  var tries = 0;
  var add = function(){
    var root = document.head || document.documentElement;
    if (!root && tries++ < 200) return setTimeout(add, 10);
    if (!root) return;
    hosts.forEach(function(h){
      [false, true].forEach(function(xo){
        var key = 'zrpc:' + h + ':' + xo;
        if (root.querySelector('link[data-zr="' + key + '"]')) return;
        var l = document.createElement('link');
        l.rel = 'preconnect'; l.href = h;
        if (xo) l.crossOrigin = 'anonymous';
        l.setAttribute('data-zr', key);
        root.appendChild(l);
      });
    });
  };
  add();
}catch(e){}})()"#,
    )
}

pub struct LoginBrowser {
    pub exe: String,
    pub port: u16,
    pub child: Option<std::process::Child>,
    pub profile: PathBuf,
    pub device: Option<DeviceProfile>,
    /// Login terbantu (TAMBAH AKUN): paksa jaringan langsung — jendela tidak
    /// boleh mewarisi konfigurasi proxy sistem Windows apa pun.
    pub force_direct: bool,
    injected_ws: Option<String>,
    /// Sesi WS yang sudah disuntik skrip preconnect captcha (sekali per sesi).
    preconnect_ws: Option<String>,
    reloaded: bool,
    /// URL yang belum terbuka karena connect() saat launch belum berhasil —
    /// connect() berikutnya menavigasinya begitu tersambung.
    pending_url: Option<String>,
    sink: Option<futures_util::stream::SplitSink<WsStream, Message>>,
    ws_url: Option<String>,
    id: u64,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
}

impl LoginBrowser {
    pub fn new(exe: String) -> Self {
        LoginBrowser {
            exe,
            port: 20000 + rand::thread_rng().gen_range(0..20000),
            child: None,
            profile: logging::tmp_dir().join(format!("zr-login-{}-{}", std::process::id(), logging::now_ms())),
            device: None,
            force_direct: false,
            injected_ws: None,
            preconnect_ws: None,
            reloaded: false,
            pending_url: None,
            sink: None,
            ws_url: None,
            id: 0,
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn launch(&mut self, start_url: &str, proxy_url: &str) -> bool {
        // chrome hanya menerima host:port di --proxy-server (tanpa auth user:pass)
        let mut proxy_arg: Option<String> = None;
        if !proxy_url.is_empty() {
            let np = net::normalize_proxy(proxy_url);
            if let Ok(u) = url::Url::parse(&np) {
                if !u.username().is_empty() {
                    logging::outln("  [i] Proxy ber-auth: jendela browser memakai host-nya saja (Chrome tidak mendukung user:pass di --proxy-server).");
                }
                proxy_arg = Some(format!(
                    "--proxy-server={}:{}",
                    u.host_str().unwrap_or(""),
                    u.port().unwrap_or(80)
                ));
            }
        }
        for _attempt in 0..3 {
            let mut args: Vec<String> = vec![
                format!("--remote-debugging-port={}", self.port),
                format!("--user-data-dir={}", self.profile.display()),
                String::from("--no-first-run"),
                String::from("--no-default-browser-check"),
                String::from("--no-experiments"),
                String::from("--disable-sync"),
                // matikan bubble "Terjemahkan halaman?" — gangguan di atas captcha
                String::from("--disable-features=Translate,TranslateUI,IntensiveWakeUpThrottling,MediaRouter,PreloadMedia,LiveCaption,CalculateNativeWinOcclusion,AutofillServerCommunication,msSmartScreenProtection,msWebOOUI,msPdfOOUI"),
                // RINGAN & CEPAT: seluruh layanan latar browser dimatikan — tidak
                // ada yang terlihat berubah di jendela, tapi proses tidak lagi
                // menyalakan component updater, unduhan daftar phishing, telemetri
                // UMA/crash, pemindaian ekstensi, dan jaringan latar lainnya.
                String::from("--disable-background-networking"),
                String::from("--disable-component-update"),
                String::from("--disable-client-side-phishing-detection"),
                String::from("--disable-domain-reliability"),
                String::from("--disable-breakpad"),
                String::from("--disable-metrics"),
                String::from("--metrics-recording-only"),
                String::from("--disable-default-apps"),
                String::from("--disable-extensions"),
                String::from("--disable-session-crashed-bubble"),
                String::from("--hide-crash-restore-bubble"),
                String::from("--password-store=basic"),
                String::from("--disable-field-trial-config"),
                // SUPER RINGAN (rombak menu [4]): tanpa proses GPU (kompositing
                // software di jendela sekecil ini nyaris tanpa beza di CPU),
                // timer/throttling latar dimatikan supaya jendela yang tertutup
                // jendela lain (mode 3 paralel) tetap responsif mengisi form,
                // IPC guard anti-flood dilepas agar tiap eval CDP tidak dijeda,
                // dan situs tidak bisa autoplay media.
                String::from("--disable-gpu"),
                String::from("--disable-hang-monitor"),
                String::from("--disable-ipc-flooding-protection"),
                String::from("--disable-background-timer-throttling"),
                String::from("--disable-backgrounding-occluded-windows"),
                String::from("--disable-renderer-backgrounding"),
                String::from("--disable-notifications"),
                String::from("--disable-speech-api"),
                String::from("--disable-back-forward-cache"),
                String::from("--autoplay-policy=user-gesture-required"),
                // tanpa init perangkat audio + log browser dibungkam: I/O
                // startup sedikit lagi, jendela enteng sedikit lagi
                String::from("--mute-audio"),
                String::from("--log-level=3"),
                // hemat byte di sinyal lemot: font web tidak diunduh (teks pakai
                // font sistem — tampilan sedikit berubah, fungsi tidak), dan
                // lihat juga pola blokir jaringan di apply_fast_net()
                String::from("--disable-remote-fonts"),
                // hemat RAM: satu proses renderer per situs (default Chrome:
                // satu per tab+iframe; captcha Aliyun tinggal satu proses
                // bersama halamannya) — 3 jendela paralel terasa jauh lebih enteng
                String::from("--process-per-site"),
                String::from("--disable-site-isolation-trials"),
                // sembunyikan banner "Anda menggunakan flag command-line yang
                // tidak didukung" yang otomatis muncul gara-gara
                // --disable-site-isolation-trials di atas — banner itu
                // menggeser isi halaman & bikin captcha kelihatan sempit
                String::from("--test-type"),
                // tampilan gelap: UI browser + isi halaman di-auto-dark
                String::from("--force-dark-mode"),
                String::from("--enable-features=WebContentsForceDark"),
                // WebRTC tidak boleh menyentuh jaringan di luar proxy: STUN-nya
                // membocorkan IP publik asli ke telemetri halaman/captcha
                String::from("--webrtc-ip-handling-policy=disable_non_proxied_udp"),
            ];
            #[cfg(unix)]
            if unsafe { libc::geteuid() == 0 } {
                // Chromium menolak berjalan sebagai root tanpa --no-sandbox
                args.push(String::from("--no-sandbox"));
            }
            // identitas device palsu (UA + bahasa) bila profil device terpasang
            if let Some(d) = &self.device {
                args.extend(d.chrome_flags());
                args.push(format!("--window-size={},{}", d.win_w, d.win_h));
            } else {
                args.push(String::from("--window-size=520,760"));
            }
            if let Some(pa) = &proxy_arg {
                args.push(pa.clone());
            } else if self.force_direct {
                // TAMBAH AKUN (login terbantu): jaringan langsung pengguna —
                // jangan warisi proxy sistem/PAC/WPAD Windows apa pun
                args.push(String::from("--no-proxy-server"));
            }
            // DNS sistem di sebagian jaringan menolak/membajak chat.z.ai
            // (NXDOMAIN — "DNS_PROBE_FINISHED_NXDOMAIN" di jendela signup)
            // padahal tool lolos via DoH-nya sendiri. Bila resolver sistem
            // gagal, petakan host langsung ke IP hasil DoH: jendela browser
            // tak lagi bergantung DNS sistem. Kini host CAPTCHA Aliyun ikut
            // dipetakan (o.alicdn.com = SDK captcha, captcha-open.aliyun.com
            // = API-nya) — di jaringan ber-DNS rusak dulu jendela terbuka
            // tapi captcha tak kunjung muncul. Ketiganya dicek BERSAMAAN
            // supaya timeout resolver sistem yang lambat tidak menumpuk.
            // (Lewat proxy, proxy yang resolve — MAP tidak diperlukan.)
            if proxy_arg.is_none() {
                let (pin_chat, pin_cdn, pin_api, pin_verify, pin_dev, pin_static) = tokio::join!(
                    net::ensure_doh_pin("chat.z.ai"),
                    net::ensure_doh_pin("o.alicdn.com"),
                    net::ensure_doh_pin("no8xfe.captcha-open-southeast.aliyuncs.com"),
                    net::ensure_doh_pin("no8xfe-verify.captcha-open-southeast.aliyuncs.com"),
                    net::ensure_doh_pin("cloudauth-device-dualstack.ap-southeast-1.aliyuncs.com"),
                    net::ensure_doh_pin("static-captcha-sgp.aliyuncs.com"),
                );
                let mut maps: Vec<String> = Vec::new();
                if let Some(a) = pin_chat {
                    maps.push(format!("MAP chat.z.ai {}", a.ip()));
                }
                if let Some(a) = pin_cdn {
                    maps.push(format!("MAP o.alicdn.com {}", a.ip()));
                }
                if let Some(a) = pin_api {
                    maps.push(format!("MAP no8xfe.captcha-open-southeast.aliyuncs.com {}", a.ip()));
                }
                if let Some(a) = pin_verify {
                    maps.push(format!("MAP no8xfe-verify.captcha-open-southeast.aliyuncs.com {}", a.ip()));
                }
                if let Some(a) = pin_dev {
                    maps.push(format!("MAP cloudauth-device-dualstack.ap-southeast-1.aliyuncs.com {}", a.ip()));
                }
                if let Some(a) = pin_static {
                    maps.push(format!("MAP static-captcha-sgp.aliyuncs.com {}", a.ip()));
                }
                if !maps.is_empty() {
                    args.push(format!("--host-resolver-rules={}", maps.join(",")));
                    // tekan infobar Edge "bendera baris perintah yang tidak
                    // didukung" — muncul tiap peluncuran bila host-resolver-
                    // rules dipakai, dan menutupi area captcha
                    args.push(String::from("--test-type"));
                }
            }
            // preferensi profil (translate off, bubble password off) ditulis
            // SEBELUM browser menyala supaya berlaku sejak sesi pertama
            write_profile_prefs(&self.profile);
            // MUA SEKALI: jendela lahir di halaman kosong dulu — begitu CDP
            // siapa, skrip spoofing device disuntik SEBELUM navigasi, lalu
            // halaman tujuan dibuka. Versi lama memuat halaman tujuan dua
            // kali (buka + reload setelah suntik) — itu yang membuat jendela
            // terasa berat dan lambat.
            args.push(String::from("about:blank"));
            self.child = Command::new(&self.exe)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
            for _ in 0..60 {
                sleep_ms(150).await;
                let ok = matches!(
                    tokio::time::timeout(
                        Duration::from_millis(2500),
                        cdp_get_text(self.port, "/json/version", 2000)
                    )
                    .await,
                    Ok(Some(_))
                );
                if ok {
                    register_live_browser(&self.child, &self.profile.to_string_lossy());
                    // suntik skrip device pada tab kosong lalu buka halaman
                    // tujuan — fingerprint palsu aktif sejak byte pertama
                    // halaman, tanpa reload
                    if self.connect().await {
                        if !start_url.is_empty() {
                            self.cdp_call("Page.navigate", json!({ "url": start_url }), 8000).await;
                        }
                    } else if !start_url.is_empty() {
                        // CDP belum siap ditempel sekarang — connect() pertama
                        // yang berhasil nanti yang menavigasi (lihat connect)
                        self.pending_url = Some(start_url.to_string());
                    }
                    return true;
                }
            }
            if let Some(c) = self.child.as_mut() {
                let _ = c.kill();
            }
            self.port = 20000 + rand::thread_rng().gen_range(0..20000); // port bentrok — coba lain
        }
        false
    }

    pub async fn connect(&mut self) -> bool {
        let targets: Vec<Value> = match tokio::time::timeout(
            Duration::from_millis(4000),
            async {
                let body = cdp_get_text(self.port, "/json", 4000).await?;
                serde_json::from_str::<Vec<Value>>(&body).ok()
            },
        )
        .await
        {
            Ok(Some(t)) => t,
            _ => return false,
        };
        let page = targets
            .iter()
            .find(|t| {
                t.get("type").and_then(|v| v.as_str()) == Some("page")
                    && t.get("url")
                        .and_then(|v| v.as_str())
                        .map_or(false, |u| u.contains("chat.z.ai") || u.contains("zcode.z.ai"))
            })
            .or_else(|| targets.iter().find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page")));
        let page_url = page
            .and_then(|p| p.get("url"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let ws_url = match page.and_then(|p| p.get("webSocketDebuggerUrl")).and_then(|v| v.as_str()) {
            Some(u) => u.to_string(),
            None => return false,
        };
        if self.ws_url.as_deref() == Some(ws_url.as_str()) && self.sink.is_some() {
            return true;
        }
        if let Some(mut s) = self.sink.take() {
            let _ = s.close().await;
        }
        let req = match ws_url.clone().into_client_request() {
            Ok(r) => r,
            Err(_) => return false,
        };
        let stream = match tokio::time::timeout(Duration::from_millis(5000), tokio_tungstenite::connect_async(req)).await {
            Ok(Ok((s, _))) => s,
            _ => {
                self.sink = None;
                self.ws_url = None;
                return false;
            }
        };
        let (sink, mut stream_r) = stream.split();
        let pending = self.pending.clone();
        tokio::spawn(async move {
            while let Some(ev) = stream_r.next().await {
                match ev {
                    Ok(Message::Text(txt)) => {
                        let m: Value = match serde_json::from_str(&txt) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        if let Some(id) = m.get("id").and_then(|v| v.as_u64()) {
                            let sender = pending.lock().unwrap().remove(&id);
                            if let Some(tx) = sender {
                                let _ = tx.send(m);
                            }
                        }
                    }
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
        });
        let need_inject = self.device.is_some() && self.injected_ws.as_deref() != Some(ws_url.as_str());
        self.sink = Some(sink);
        self.ws_url = Some(ws_url);
        // diet jaringan dipasang di SETIAP sesi WS baru (termasuk ganti tab)
        // supaya pola blokir aktif sebelum byte pertama halaman turun
        self.apply_fast_net().await;
        // preconnect captcha: sekali per sesi WS — aktif sebelum byte pertama
        // dokumen, jadi koneksi captcha sudah hangat saat widgetnya mount
        if self.preconnect_ws.as_deref() != self.ws_url.as_deref() {
            let script = captcha_preconnect_script();
            self.cdp_call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": script }), 5000).await;
            self.cdp_call("Runtime.evaluate", json!({ "expression": script, "returnByValue": false }), 5000).await;
            self.preconnect_ws = self.ws_url.clone();
        }
        // identitas device: suntik skrip spoofing SEBELUM skrip halaman berjalan,
        // lalu reload sekali supaya dokumen yang sudah terbuka juga lahir dengan
        // skrip ini (fingerprint halaman selalu versi device palsu).
        if need_inject {
            let script = self.device.as_ref().map(|d| d.spoof_script()).unwrap_or_default();
            self.cdp_call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": script }), 5000).await;
            self.cdp_call("Runtime.evaluate", json!({ "expression": script, "returnByValue": false }), 5000).await;
            self.injected_ws = Some(self.ws_url.clone().unwrap_or_default());
            // Reload hanya untuk tab yang GANTI di tengah jalan (skrip spoofing
            // harus lahir bersama dokumen). Tab kosong hasil launch() TIDAK
            // di-reload — pemanggil menavigasinya ke halaman tujuan begitu
            // suntikan selesai, sehingga SPA dimuat sekali saja.
            if !self.reloaded && !page_url.is_empty() && page_url != "about:blank" {
                self.reloaded = true;
                self.cdp_call("Page.reload", json!({}), 5000).await;
            }
        }
        // navigasi tertunda (connect saat launch belum berhasil) — jalankan
        // sekarang, setelah suntikan device dipasang
        if let Some(u) = self.pending_url.take() {
            self.cdp_call("Page.navigate", json!({ "url": u }), 8000).await;
        }
        true
    }

    /// Kirim satu perintah CDP ke halaman (Runtime/Page/...) dan tunggu jawabannya.
    pub async fn cdp_call(&mut self, method: &str, params: Value, timeout_ms: u64) -> Option<Value> {
        if self.sink.is_none() {
            return None;
        }
        self.id += 1;
        let id = self.id;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({"id": id, "method": method, "params": params}).to_string();
        let send_ok = if let Some(sink) = self.sink.as_mut() {
            sink.send(Message::Text(msg)).await.is_ok()
        } else {
            false
        };
        if !send_ok {
            self.pending.lock().unwrap().remove(&id);
            return None;
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(r)) => Some(r),
            _ => {
                self.pending.lock().unwrap().remove(&id);
                None
            }
        }
    }

    /// Proses browser masih hidup (child belum keluar)? Alur buat akun, login
    /// terbantu, dan jendela captcha memakai ini untuk mendeteksi jendela yang
    /// ditutup USER dan berhenti bersih seketika — bukan menggantung memantau
    /// sampai timeout penuh walau jendelanya sudah tidak ada.
    pub fn is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => c.try_wait().map(|w| w.is_none()).unwrap_or(true),
            None => false,
        }
    }

    /// Jendela masih hidup MENURUT CDP? Proses anak yang di-spawn bisa saja
    /// sudah keluar padahal browser aslinya masih berjalan: Chromium di
    /// Windows sesekali menyerahkan kendali ke proses lain lalu proses
    /// awalnya keluar (perilaku launcher Edge/Brave, sisa new_chrome.exe
    /// pasca-update, dsb). Dulu is_alive() yang berbasis PID anak saja
    /// membuat tool mengira "user menutup jendela" — lalu jendela yang
    /// sehat justru DIBUNUH tool sendiri beberapa detik setelah terbuka.
    /// Sekarang: bila proses anak sudah mati, minta konfirmasi terakhir ke
    /// endpoint CDP-nya sebelum jendela dianggap tertutup.
    pub async fn window_alive(&mut self) -> bool {
        if self.is_alive() {
            return true;
        }
        matches!(
            tokio::time::timeout(
                Duration::from_millis(1500),
                cdp_get_text(self.port, "/json/version", 1200)
            )
            .await,
            Ok(Some(_))
        )
    }

    pub async fn eval_js(&mut self, expression: &str, timeout_ms: u64) -> Option<Value> {        let timeout = if timeout_ms == 0 { 8000 } else { timeout_ms };
        let r = self
            .cdp_call("Runtime.evaluate", json!({"expression": expression, "returnByValue": true}), timeout)
            .await?;
        r.get("result").and_then(|x| x.get("result")).and_then(|x| x.get("value")).cloned()
    }

    /// Diet jaringan untuk jendela tool: analytics/telemetri, file media, dan
    /// file font diblokir DI TINGKAT JARINGAN browser sebelum sempat diunduh.
    /// Halaman signup/chat jadi jauh lebih ringan dimuat — penghematan nyata
    /// di sinyal lemot (fetch yang diblokir gagal seketika, tidak menunggu).
    /// Daftar sengaja sempit: hanya domain pelacak/iklan dan ekstensi file
    /// berat — domain z.ai sendiri, tmail, dan captcha Aliyun TIDAK tersentuh,
    /// jadi gambar captcha tetap dimuat dan digeser manusia seperti biasa.
    async fn apply_fast_net(&mut self) {
        const BLOCKED: &[&str] = &[
            // pelacak / telemetri / iklan
            "*google-analytics.com*",
            "*googletagmanager.com*",
            "*doubleclick.net*",
            "*googleadservices.com*",
            "*sentry.io*",
            "*sentry-cdn.com*",
            "*hotjar.com*",
            "*clarity.ms*",
            "*mixpanel.com*",
            "*segment.io*",
            "*segment.com*",
            "*amplitude.com*",
            "*posthog.com*",
            "*facebook.net*",
            "*bat.bing.com*",
            // analitik Vercel (chat.z.ai = Next.js di Vercel: skrip ini ikut
            // dimuat tiap halaman dan murni telemetri) + Cloudflare insights
            "*/_vercel/insights/*",
            "*/_vercel/speed-insights/*",
            "*va.vercel-scripts.com*",
            "*vitals.vercel-insights.com*",
            "*static.cloudflareinsights.com*",
            // pelacak/apm tambahan yang lazim di aplikasi Next.js
            "*.nr-data.net*",
            "*.newrelic.com*",
            "*.bugsnag.com*",
            "*.logrocket.com*",
            "*.logrocket.io*",
            "*.fullstory.com*",
            "*.quantummetric.com*",
            "*.crisp.chat*",
            "*.wistia.com*",
            "*.wistia.net*",
            "*.vimeo.com*",
            "*.youtube.com/embed*",
            "*.ytimg.com*",
            // gambar dekoratif lewat optimizer Next.js — penghemat byte
            // TERBESAR di sinyal lemot (ilustrasi/avatar halaman auth;
            // fungsi form/captcha tidak memakai URL ini). Gambar captcha
            // Aliyun datang dari domain aliyun/alicdn — tidak tersentuh.
            "*/_next/image*",
            // stylesheet font Google = render-blocking; diblokir supaya paint
            // pertama & mount captcha tidak menunggu unduhan CSS itu (teks
            // pakai font sistem, sama seperti --disable-remote-fonts)
            "*fonts.googleapis.com*",
            "*fonts.gstatic.com*",
            // media berat (tidak ada video/audio di alur signup/login/klaim)
            "*.mp4*",
            "*.webm*",
            "*.mp3*",
            "*.m4a*",
            "*.ogg*",
            "*.flac*",
            "*.mov*",
            // font web — cadangan --disable-remote-fonts (flag saja tak mempan
            // di sebagian varian Edge/Brave)
            "*.woff*",
            "*.ttf*",
            "*.otf*",
        ];
        self.cdp_call("Network.enable", json!({}), 4000).await;
        let urls: Vec<&str> = BLOCKED.to_vec();
        self.cdp_call("Network.setBlockedURLs", json!({ "urls": urls }), 4000).await;
    }

    pub async fn close(&mut self) {
        log_step(
            "close-begin",
            &format!(
                "pid={} port={}",
                self.child.as_ref().map(|c| c.id()).unwrap_or(0),
                self.port
            ),
        );
        unregister_live_browser(&self.child);
        if let Some(mut s) = self.sink.take() {
            let _ = s.close().await;
        }
        // 1) halus: Browser.close lewat CDP — jendela tertutup rapi seketika
        self.close_via_cdp().await;
        // 2) paksa: bunuh satu pohon proses sekaligus (/T) dari pid hasil spawn
        if let Some(pid) = self.child.as_ref().map(|c| c.id()) {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
            #[cfg(unix)]
            {
                unsafe {
                    let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            #[cfg(all(not(windows), not(unix)))]
            {
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
            }
        }
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
        }
        sleep_ms(500).await;
        // 3) profil yang masih terkunci berarti masih ada proses yang lolos ->
        //    sapu semua proses pemegang profil ini, lalu coba hapus lagi
        let prof = self.profile.to_string_lossy().to_string();
        let mut removed = false;
        for i in 0..5 {
            if std::fs::remove_dir_all(&self.profile).is_ok() {
                removed = true;
                break;
            }
            if i == 0 || i == 2 {
                kill_browser_by_profile(&prof);
            }
            sleep_ms(600).await;
        }
        log_step("close-end", &format!("profilDihapus={}", removed));
    }

    /// Tutup browser secara halus lewat CDP (Browser.close).
    async fn close_via_cdp(&self) {
        let _ = (|| async {
            let body = cdp_get_text(self.port, "/json/version", 2000).await?;
            let j: Value = serde_json::from_str(&body).ok()?;
            let ws = j.get("webSocketDebuggerUrl")?.as_str()?.to_string();
            let req = ws.into_client_request().ok()?;
            let (mut s, _) = tokio::time::timeout(Duration::from_millis(1500), tokio_tungstenite::connect_async(req))
                .await
                .ok()?
                .ok()?;
            let _ = s.send(Message::Text(json!({"id": 1, "method": "Browser.close"}).to_string())).await;
            sleep_ms(400).await;
            let _ = s.close(None).await;
            Some(())
        })()
        .await;
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferensi_profil_mematikan_terjemahan_dan_nag() {
        let dir = std::env::temp_dir().join(format!("zr-prefs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_profile_prefs(&dir);
        let raw = std::fs::read_to_string(dir.join("Default").join("Preferences")).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["translate"]["enabled"], serde_json::json!(false));
        assert_eq!(v["credentials_enable_service"], serde_json::json!(false));
        assert!(v["translate_blocked_languages"].as_array().unwrap().iter().any(|x| x == "en"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Peluncuran baru: tab kosong -> suntik spoof -> navigasi SEKALI ke
    /// halaman tujuan (tanpa reload), spoof aktif sejak halaman terbuka.
    /// Butuh browser terpasang + jaringan: jalankan manual dengan
    /// `cargo test --release browser:: -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "butuh browser terpasang + jaringan (jendela terlihat sesaat)"]
    async fn launch_memuat_halaman_sekali_dengan_spoof_sejak_awal() {
        let Some(exe) = find_browser_exe() else {
            println!("tidak ada browser terpasang — lewati");
            return;
        };
        let mut lb = LoginBrowser::new(exe);
        lb.device = Some(DeviceProfile::generate());
        let t0 = std::time::Instant::now();
        assert!(lb.launch("https://chat.z.ai/auth", "").await, "launch gagal");
        // tunggu halaman tujuan termuat (sekali, tanpa reload)
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut url = String::new();
        while std::time::Instant::now() < deadline {
            if let Some(v) = lb.eval_js("location.href", 3000).await {
                if let Some(s) = v.as_str() {
                    url = s.to_string();
                    if s.contains("chat.z.ai") {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let dur = t0.elapsed();
        println!("launch->halaman tujuan {:?} url={}", dur, url);
        assert!(url.contains("chat.z.ai"), "halaman tujuan tidak terbuka: {}", url);
        assert!(!lb.reloaded, "tidak boleh ada reload (halaman harus dimuat sekali)");
        assert!(lb.pending_url.is_none(), "navigasi tertunda tidak boleh tersisa");
        // spoof aktif di halaman TUJUAN: UA harus versi Chrome milik device
        tokio::time::sleep(Duration::from_millis(800)).await;
        let ua = lb
            .eval_js("navigator.userAgent", 3000)
            .await
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_default();
        let want = format!("Chrome/{}.", lb.device.as_ref().unwrap().major);
        assert!(ua.contains(&want), "UA spoof tidak aktif: {} (harus memuat {})", ua, want);
        lb.close().await;
    }

    /// Ekspresi tick gabungan signup harus valid & berbentuk benar
    /// ({fill,click,status}) di dokumen apa pun — diuji di tab kosong.
    /// Jalankan manual: `cargo test --release signup_tick -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "butuh browser terpasang (jendela terlihat sesaat)"]
    async fn signup_tick_berbentuk_benar_di_halaman_kosong() {
        let Some(exe) = find_browser_exe() else {
            println!("tidak ada browser terpasang — lewati");
            return;
        };
        let mut lb = LoginBrowser::new(exe);
        assert!(lb.launch("", "").await, "launch gagal");
        let v = lb.eval_js(&signup_tick_expression("a@b.c", "pw", "nm"), 8000).await;
        let s = v.and_then(|x| serde_json::to_string(&x).ok()).unwrap_or_default();
        println!("tick={}", s);
        assert!(s.contains("\"fill\""), "bagian fill hilang: {}", s);
        assert!(s.contains("\"click\""), "bagian click hilang: {}", s);
        assert!(s.contains("\"status\""), "bagian status hilang: {}", s);
        assert!(s.contains("waiting"), "tab kosong harus fill=waiting: {}", s);
        lb.close().await;
    }
}
