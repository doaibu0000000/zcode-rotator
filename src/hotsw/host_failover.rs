// hotsw/host_failover.rs — Penemuan inspector Node app-server & injeksi live hook failover
use super::*;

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

