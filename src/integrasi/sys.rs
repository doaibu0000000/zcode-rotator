// integrasi/sys.rs — Eksekutor proses, unduh/ekstrak arsip, env Windows & config MCP
use super::*;

// ---------------------------------------------------------------------------
// Menjalankan proses
// ---------------------------------------------------------------------------

pub(super) fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

pub(super) fn siapkan_ext(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    path_prefix: &[&Path],
    extra_env: &[(&str, &str)],
) -> Command {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let path_val = if path_prefix.is_empty() {
        path_segar()
    } else {
        let mut parts: Vec<String> = path_prefix.iter().map(|p| p.to_string_lossy().to_string()).collect();
        parts.push(path_segar());
        parts.join(sep)
    };
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .env("PATH", path_val)
        .env("NO_COLOR", "1")
        .env("FORCE_COLOR", "0")
        .env("npm_config_fund", "false")
        .env("npm_config_audit", "false")
        .env("npm_config_update_notifier", "false")
        .env("PYTHONIOENCODING", "utf-8")
        .env("UV_NO_PROGRESS", "1")
        .env("CARGO_TERM_COLOR", "never");
    for (k, v) in extra_env {
        if v.is_empty() {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    cmd.current_dir(cwd.map(|p| p.to_path_buf()).unwrap_or_else(home));
    hide_window(&mut cmd);
    cmd
}

pub(super) fn siapkan(exe: &Path, args: &[&str], cwd: Option<&Path>) -> Command {
    siapkan_ext(exe, args, cwd, &[], &[])
}

pub(super) fn strip_ansi(s: &str) -> String {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07").unwrap());
    re.replace_all(s, "").to_string()
}

pub(super) fn alirkan<R: Read + Send + 'static>(r: R, tx: std::sync::mpsc::Sender<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut br = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let s = String::from_utf8_lossy(&buf).to_string();
                    // Progress bar memakai \r: ambil segmen terakhir yang berisi.
                    let seg = s.split('\r').map(|x| x.trim_end_matches('\n')).filter(|x| !x.trim().is_empty()).last();
                    if let Some(seg) = seg {
                        if tx.send(seg.to_string()).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    })
}

pub(super) fn nama_exe(exe: &Path) -> String {
    exe.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| exe.display().to_string())
}

/// Jalankan proses, alirkan stdout+stderr ke log, kembalikan Err bila exit code ≠ 0.
pub(super) fn jalankan_ext(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    path_prefix: &[&Path],
    extra_env: &[(&str, &str)],
    cx: &Ctx,
) -> Hasil {
    (cx.log)(&format!("$ {} {}", nama_exe(exe), args.join(" ")));
    let mut cmd = siapkan_ext(exe, args, cwd, path_prefix, extra_env);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Gagal menjalankan {}: {}", nama_exe(exe), e))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let t1 = alirkan(child.stdout.take().expect("stdout"), tx.clone());
    let t2 = alirkan(child.stderr.take().expect("stderr"), tx);
    let mut tail: VecDeque<String> = VecDeque::new();
    for line in rx {
        let l = strip_ansi(&line);
        let l = l.trim_end();
        if l.trim().is_empty() {
            continue;
        }
        (cx.log)(l);
        let short: String = l.chars().take(140).collect();
        (cx.progress)(&short);
        tail.push_back(l.to_string());
        if tail.len() > 10 {
            tail.pop_front();
        }
    }
    let _ = t1.join();
    let _ = t2.join();
    let st = child.wait().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(tail.into_iter().collect::<Vec<_>>().join("\n"))
    } else {
        let last = tail.back().cloned().unwrap_or_default();
        Err(format!(
            "{} gagal (kode {}){}",
            nama_exe(exe),
            st.code().unwrap_or(-1),
            if last.is_empty() { String::new() } else { format!(": {last}") }
        ))
    }
}

pub(super) fn jalankan(exe: &Path, args: &[&str], cwd: Option<&Path>, cx: &Ctx) -> Hasil {
    jalankan_ext(exe, args, cwd, &[], &[], cx)
}

/// Jalankan cepat & tangkap stdout (untuk cek versi). None bila gagal.
pub(super) fn keluaran_ext(exe: &Path, args: &[&str], cwd: Option<&Path>, path_prefix: &[&Path]) -> Option<String> {
    let mut cmd = siapkan_ext(exe, args, cwd, path_prefix, &[]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    if s.trim().is_empty() {
        s = String::from_utf8_lossy(&out.stderr).to_string();
    }
    Some(s.trim().to_string())
}

pub(super) fn keluaran(exe: &Path, args: &[&str]) -> Option<String> {
    keluaran_ext(exe, args, None, &[])
}

// ---------------------------------------------------------------------------
// Unduh & ekstrak
// ---------------------------------------------------------------------------

pub(super) fn fmt_mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

pub(super) fn parse_content_length_terakhir(raw: &str) -> Option<u64> {
    let mut current: Option<u64> = None;
    let mut in_2xx = false;
    for line in raw.lines() {
        let l = line.trim();
        if l.starts_with("HTTP/") {
            in_2xx = l
                .split_whitespace()
                .nth(1)
                .and_then(|c| c.parse::<u16>().ok())
                .map(|c| (200..300).contains(&c))
                .unwrap_or(false);
            if in_2xx {
                current = None;
            }
            continue;
        }
        if in_2xx {
            if let Some((k, v)) = l.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    if let Ok(n) = v.trim().parse::<u64>() {
                        if n > 0 {
                            current = Some(n);
                        }
                    }
                }
            }
        }
    }
    current
}

pub(super) fn unduh(url: &str, dest: &Path, label: &str, total: Option<u64>, cx: &Ctx) -> Result<(), String> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("Gagal membuat folder {}: {e}", p.display()))?;
    }
    let _ = std::fs::remove_file(dest);
    let hdr_path = dest.with_extension("zr-hdr");
    let _ = std::fs::remove_file(&hdr_path);
    (cx.log)(&format!(
        "Mengunduh {label}{} …",
        total.map(|t| format!(" ({})", fmt_mb(t))).unwrap_or_default()
    ));
    let curl = system32("curl.exe");
    let dest_s = dest.to_string_lossy().to_string();
    let hdr_s = hdr_path.to_string_lossy().to_string();
    let mut cmd = siapkan(
        &curl,
        &["-L", "--fail", "--retry", "3", "--retry-delay", "2", "-sS", "-D", &hdr_s, "-o", &dest_s, url],
        None,
    );
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Gagal menjalankan curl: {e}"))?;
    let mut err_pipe = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let mut total_eff = total;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if total_eff.is_none() {
                    if let Ok(raw) = std::fs::read_to_string(&hdr_path) {
                        total_eff = parse_content_length_terakhir(&raw);
                    }
                }
                let got = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
                let msg = match total_eff {
                    Some(t) if t > 0 => format!(
                        "Mengunduh {label}: {} / {} ({:.0}%)",
                        fmt_mb(got),
                        fmt_mb(t),
                        (got as f64 / t as f64 * 100.0).min(100.0)
                    ),
                    _ => format!("Mengunduh {label}: {}", fmt_mb(got)),
                };
                (cx.progress)(&msg);
                std::thread::sleep(Duration::from_millis(220));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&hdr_path);
                return Err(e.to_string());
            }
        }
    };
    let _ = std::fs::remove_file(&hdr_path);
    let err_s = err_thread.join().unwrap_or_default();
    if !status.success() {
        let _ = std::fs::remove_file(dest);
        return Err(format!("Unduhan {label} gagal: {}", err_s.trim()));
    }
    let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    (cx.progress)(&format!("Mengunduh {label}: {} (100%)", fmt_mb(size)));
    (cx.log)(&format!("Selesai mengunduh {label} ({}).", fmt_mb(size)));
    Ok(())
}

pub(super) fn ekstrak(arsip: &Path, ke: &Path, cx: &Ctx) -> Result<(), String> {
    std::fs::create_dir_all(ke).map_err(|e| e.to_string())?;
    (cx.progress)("Mengekstrak arsip…");
    let tar = system32("tar.exe");
    let a = arsip.to_string_lossy().to_string();
    let k = ke.to_string_lossy().to_string();
    let mut cmd = siapkan(&tar, &["-xf", &a, "-C", &k], None);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Gagal menjalankan tar: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let tar_err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    // Fallback PowerShell Expand-Archive bila tar gagal pada arsip .zip tertentu.
    if arsip.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("zip")).unwrap_or(false) {
        let ps = system32("WindowsPowerShell\\v1.0\\powershell.exe");
        let a_esc = a.replace('\'', "''");
        let k_esc = k.replace('\'', "''");
        let script = format!("Expand-Archive -LiteralPath '{a_esc}' -DestinationPath '{k_esc}' -Force");
        let mut pcmd = siapkan(&ps, &["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script], None);
        pcmd.stdout(Stdio::null()).stderr(Stdio::piped());
        if let Ok(pout) = pcmd.output() {
            if pout.status.success() {
                return Ok(());
            }
        }
    }
    Err(format!("Ekstrak gagal: {tar_err}"))
}

pub(super) fn fetch_json(url: &str, label: &str, cx: &Ctx) -> Result<Value, String> {
    (cx.progress)(&format!("Memeriksa metadata {label}…"));
    let curl = system32("curl.exe");
    let mut cmd = siapkan(
        &curl,
        &["-L", "--fail", "--retry", "3", "--retry-delay", "2", "-sS", "-A", "zcode-rotator", url],
        None,
    );
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Gagal menjalankan curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Gagal membaca {label}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("Respons {label} tidak valid: {e}"))
}

/// Satu-satunya subfolder di `dir` (akar arsip GitHub/rilis).
pub(super) fn akar_tunggal(dir: &Path) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if dirs.len() == 1 {
        dirs.into_iter().next()
    } else {
        None
    }
}

pub(super) struct TempDir(pub(super) PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn folder_kerja(tag: &str) -> TempDir {
    let ts = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
    TempDir(std::env::temp_dir().join(format!("zr-integrasi-{tag}-{ts}")))
}

pub(super) fn salin_rek(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_file() {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let p = e.path();
        let t = dst.join(e.file_name());
        if p.is_dir() {
            salin_rek(&p, &t)?;
        } else {
            std::fs::copy(&p, &t)?;
        }
    }
    Ok(())
}

pub(super) fn hapus_folder(p: &Path) -> Result<(), String> {
    if p.exists() {
        std::fs::remove_dir_all(p).map_err(|e| format!("Gagal menghapus {}: {e}", p.display()))?;
    }
    Ok(())
}

/// Info aset rilis terbaru GitHub: (tag, nama aset, url, ukuran).
pub(super) fn github_rilis(repo: &str, cocok: &dyn Fn(&str) -> bool, cx: &Ctx) -> Result<(String, String, String, u64), String> {
    (cx.progress)("Memeriksa rilis terbaru di GitHub…");
    let curl = system32("curl.exe");
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut cmd = siapkan(
        &curl,
        &["-L", "--fail", "-sS", "-H", "Accept: application/vnd.github+json", "-A", "zcode-rotator", &url],
        None,
    );
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Gagal menjalankan curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Gagal membaca rilis {repo}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("Respons GitHub tidak valid: {e}"))?;
    let tag = v["tag_name"].as_str().unwrap_or("").to_string();
    for a in v["assets"].as_array().cloned().unwrap_or_default() {
        let name = a["name"].as_str().unwrap_or("");
        if cocok(name) {
            return Ok((
                tag,
                name.to_string(),
                a["browser_download_url"].as_str().unwrap_or("").to_string(),
                a["size"].as_u64().unwrap_or(0),
            ));
        }
    }
    Err(format!("Aset rilis {repo} ({tag}) tidak ditemukan."))
}

// ---------------------------------------------------------------------------
// Variabel lingkungan user (Windows)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub(super) fn siarkan_env() {
    use windows::core::w;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    unsafe {
        let s = w!("Environment");
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(s.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            None,
        );
    }
}

#[cfg(windows)]
pub(super) fn tambah_path_user(dir: &Path, cx: &Ctx) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ};
    use winreg::{RegKey, RegValue};
    let d = dir.to_string_lossy().to_string();
    let Ok(env) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
    else {
        (cx.log)("Peringatan: gagal membuka registry Environment user.");
        return;
    };
    let cur: String = env.get_value("Path").unwrap_or_default();
    let norm = |s: &str| expand_env(s.trim()).trim_end_matches('\\').to_lowercase();
    if cur.split(';').any(|p| norm(p) == norm(&d)) {
        return;
    }
    let baru = if cur.trim().is_empty() {
        d.clone()
    } else if cur.ends_with(';') {
        format!("{cur}{d}")
    } else {
        format!("{cur};{d}")
    };
    let mut wide: Vec<u16> = baru.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.iter().flat_map(|c| c.to_le_bytes()).collect();
    match env.set_raw_value("Path", &RegValue { bytes, vtype: REG_EXPAND_SZ }) {
        Ok(_) => {
            siarkan_env();
            (cx.log)(&format!("Ditambahkan ke PATH user: {d}"));
        }
        Err(e) => (cx.log)(&format!("Peringatan: gagal menambah PATH user: {e}")),
    }
}

#[cfg(not(windows))]
pub(super) fn tambah_path_user(_dir: &Path, _cx: &Ctx) {}

pub(super) fn hapus_entry_dari_path(cur: &str, target: &str) -> Option<String> {
    let norm = |s: &str| expand_env(s.trim()).trim_end_matches('\\').to_lowercase();
    let target_norm = norm(target);
    let mut removed = false;
    let kept: Vec<&str> = cur
        .split(';')
        .filter(|p| {
            let t = p.trim();
            if t.is_empty() {
                return false;
            }
            if norm(t) == target_norm {
                removed = true;
                false
            } else {
                true
            }
        })
        .collect();
    removed.then(|| kept.join(";"))
}

#[cfg(windows)]
pub(super) fn hapus_path_user(dir: &Path, cx: &Ctx) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ};
    use winreg::{RegKey, RegValue};
    let d = dir.to_string_lossy().to_string();
    let Ok(env) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
    else {
        return;
    };
    let cur: String = env.get_value("Path").unwrap_or_default();
    let Some(baru) = hapus_entry_dari_path(&cur, &d) else {
        return;
    };
    let mut wide: Vec<u16> = baru.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.iter().flat_map(|c| c.to_le_bytes()).collect();
    if env.set_raw_value("Path", &RegValue { bytes, vtype: REG_EXPAND_SZ }).is_ok() {
        siarkan_env();
        (cx.log)(&format!("Dihapus dari PATH user: {d}"));
    }
}

#[cfg(not(windows))]
pub(super) fn hapus_path_user(_dir: &Path, _cx: &Ctx) {}

#[cfg(windows)]
pub(super) fn set_env_user(name: &str, val: Option<&str>) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;
    if let Ok(env) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE) {
        let _ = match val {
            Some(v) => env.set_value(name, &v.to_string()),
            None => env.delete_value(name),
        };
        siarkan_env();
    }
}

#[cfg(not(windows))]
pub(super) fn set_env_user(_name: &str, _val: Option<&str>) {}

#[cfg(windows)]
pub(super) fn get_env_user(name: &str) -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER).open_subkey("Environment").ok()?.get_value::<String, _>(name).ok()
}

#[cfg(not(windows))]
pub(super) fn get_env_user(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

// ---------------------------------------------------------------------------
// Konfigurasi MCP ZCode (~/.zcode/cli/config.json)
// ---------------------------------------------------------------------------

pub(super) fn baca_config() -> Result<Value, String> {
    let p = mcp_config_path();
    if !p.is_file() {
        return Ok(json!({}));
    }
    let s = std::fs::read_to_string(&p).map_err(|e| format!("Gagal membaca {}: {e}", p.display()))?;
    let s = s.trim_start_matches('\u{feff}');
    if s.trim().is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(s).map_err(|e| format!("config.json ZCode tidak valid: {e}"))?;
    Ok(if v.is_object() { v } else { json!({}) })
}

pub(super) fn tulis_config(v: &Value) -> Result<(), String> {
    let p = mcp_config_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    if p.is_file() {
        let _ = std::fs::copy(&p, p.with_file_name("config.json.zr-backup"));
    }
    let s = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    let tmp = p.with_file_name("config.json.zr-tmp");
    std::fs::write(&tmp, format!("{s}\n")).map_err(|e| format!("Gagal menulis config: {e}"))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("Gagal menyimpan config: {e}"))?;
    Ok(())
}

pub fn mcp_server(name: &str) -> Option<Value> {
    baca_config().ok()?.get("mcp")?.get("servers")?.get(name).cloned()
}

pub(super) fn mcp_set(name: &str, command: &Path, args: &[String], cx: &Ctx) -> Result<(), String> {
    let mut v = baca_config()?;
    let root = v.as_object_mut().ok_or("config.json bukan objek")?;
    let mcp = root.entry("mcp").or_insert_with(|| json!({}));
    if !mcp.is_object() {
        *mcp = json!({});
    }
    let servers = mcp.as_object_mut().unwrap().entry("servers").or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    let mut entry = Map::new();
    entry.insert("command".into(), Value::String(command.to_string_lossy().to_string()));
    entry.insert("args".into(), Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()));
    // Pertahankan env/opsi tambahan buatan user bila server sudah ada.
    if let Some(Value::Object(old)) = servers.get(name) {
        for (k, val) in old {
            if k != "command" && k != "args" {
                entry.insert(k.clone(), val.clone());
            }
        }
    }
    servers.as_object_mut().unwrap().insert(name.to_string(), Value::Object(entry));
    tulis_config(&v)?;
    (cx.log)(&format!("MCP \"{name}\" didaftarkan di {}", mcp_config_path().display()));
    Ok(())
}

pub(super) fn mcp_hapus(name: &str, cx: &Ctx) -> Result<bool, String> {
    let mut v = baca_config()?;
    let removed = v
        .get_mut("mcp")
        .and_then(|m| m.get_mut("servers"))
        .and_then(|s| s.as_object_mut())
        .map(|s| s.remove(name).is_some())
        .unwrap_or(false);
    if removed {
        tulis_config(&v)?;
        (cx.log)(&format!("MCP \"{name}\" dihapus dari config ZCode."));
    }
    Ok(removed)
}

