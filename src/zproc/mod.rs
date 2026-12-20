// zproc/mod.rs — Manajemen proses ZCode, keep-alive, registri daemon & submodul
mod daemon;
mod switch;

pub use daemon::*;
pub use switch::*;

use crate::cfg;
use crate::hotsw;
use crate::logging::{self, log_error, log_info, log_info_quiet, log_warn, outln};
use crate::store;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// Jalankan perintah dan kumpulkan output dengan batas waktu (execSync timeout versi JS).
/// CREATE_NO_WINDOW: proses daemon berjalan tanpa console Ã¢â‚¬â€ tanpa flag ini setiap
/// subprocess menciptakan jendela console sesaat (kedipan kotak di layar).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_output(cmd: &mut Command, timeout_ms: u64) -> Option<std::process::Output> {
    use std::io::Read;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed().as_millis() as u64 >= timeout_ms {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break None,
        }
    };
    let stdout = t1.join().unwrap_or_default();
    let stderr = t2.join().unwrap_or_default();
    Some(std::process::Output { status: status?, stdout, stderr })
}



/// Cari executable di PATH (atau path langsung bila mengandung pemisah folder).
pub fn find_in_path(cmd: &str) -> Option<PathBuf> {
    if cmd.is_empty() {
        return None;
    }
    let p = Path::new(cmd);
    if cmd.contains('/') || (cfg!(windows) && cmd.contains('\\')) {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(cmd);
        if !cand.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exec_ok = std::fs::metadata(&cand)
                .map(|m| (m.permissions().mode() & 0o111) != 0)
                .unwrap_or(false);
            if !exec_ok {
                continue;
            }
        }
        return Some(cand);
    }
    None
}

#[cfg(target_os = "linux")]
fn proc_stat_state_and_ppid(pid: u32) -> Option<(char, u32)> {
    let raw = std::fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    let rparen = raw.rfind(')')?;
    let rest = raw.get(rparen + 2..)?;
    let mut parts = rest.split_whitespace();
    let state = parts.next()?.chars().next()?;
    let ppid = parts.next()?.parse::<u32>().ok()?;
    Some((state, ppid))
}

#[cfg(target_os = "linux")]
fn proc_is_zombie(pid: u32) -> bool {
    matches!(proc_stat_state_and_ppid(pid), Some(('Z', _)))
}

#[cfg(target_os = "linux")]
fn is_zcode_proc(pid: u32, target_canon: Option<&Path>) -> bool {
    if pid == std::process::id() || pid <= 1 || proc_is_zombie(pid) {
        return false;
    }
    if let Ok(exe_raw) = std::fs::read_link(format!("/proc/{}/exe", pid)) {
        let exe_str = exe_raw.to_string_lossy();
        let cleaned = exe_str.strip_suffix(" (deleted)").unwrap_or(&exe_str);
        let cleaned_path = Path::new(cleaned);
        if let Some(tc) = target_canon {
            if cleaned_path == tc {
                return true;
            }
        }
        let lower_full = cleaned.to_lowercase();
        if lower_full.contains("/.mount_zcode") {
            return true;
        }
        if let Some(base) = cleaned_path.file_name().and_then(|n| n.to_str()) {
            let bl = base.to_lowercase();
            if bl == "zcode" || bl == "zcode-desktop" || (bl.starts_with("zcode") && bl.ends_with(".appimage")) {
                return true;
            }
        }
    }
    if let Ok(raw) = std::fs::read(format!("/proc/{}/cmdline", pid)) {
        if !raw.is_empty() {
            let cmd = String::from_utf8_lossy(&raw).replace('\0', " ");
            if cmd.contains("zcode.cjs") && (cmd.contains("app-server") || cmd.contains("--stdio")) {
                return true;
            }
        }
    }
    false
}

pub fn get_zcode_pids() -> Vec<u32> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut pids = Vec::new();
        unsafe {
            let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                Ok(h) => h,
                Err(_) => return pids,
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    if name.eq_ignore_ascii_case("ZCode.exe") {
                        pids.push(entry.th32ProcessID);
                    }
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        pids
    }
    #[cfg(target_os = "linux")]
    {
        let resolved = resolve_zcode_exe();
        let target_canon = std::fs::canonicalize(&resolved).ok();
        let mut pids = Vec::new();
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
                if is_zcode_proc(pid, target_canon.as_deref()) {
                    pids.push(pid);
                }
            }
        }
        pids
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let me = std::process::id();
        let mut pids = Vec::new();
        if let Ok(out) = Command::new("pgrep").args(["-i", "-x", "ZCode"]).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Ok(p) = line.trim().parse::<u32>() {
                    if p != me && p > 1 {
                        pids.push(p);
                    }
                }
            }
        }
        pids
    }
    #[cfg(all(not(windows), not(unix)))]
    {
        Vec::new()
    }
}

/// Apakah aplikasi ZCode (bukan proses tool kita) sedang berjalan?
pub fn is_zcode_running() -> bool {
    get_zcode_pids().iter().any(|_| true)
}

fn zcode_kill_targets() -> Vec<u32> {
    // CATATAN: versi Node melindungi "leluhur" tool dari daftar kill karena tool
    // berjalan SEBAGAI ZCode.exe (bunuh ZCode = bunuh diri). Versi Rust adalah
    // proses terpisah Ã¢â‚¬â€ membunuh ZCode tidak menyentuh tool, jadi SEMUA proses
    // ZCode boleh dibunuh (kecuali yang sedang memegang lock login).
    let locked: HashSet<u32> = store::locked_login_pids().into_iter().collect();
    get_zcode_pids()
        .into_iter()
        .filter(|p| !locked.contains(p))
        .collect()
}

// Tutup halus semua proses ZCode (taskkill tanpa /F di Windows, SIGTERM di Unix).
pub fn close_zcode_gracefully() {
    let pids = zcode_kill_targets();
    if pids.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("taskkill");
        for p in &pids {
            c.arg("/PID").arg(p.to_string());
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = c.status();
    }
    #[cfg(unix)]
    {
        for p in &pids {
            unsafe {
                let _ = libc::kill(*p as libc::pid_t, libc::SIGTERM);
            }
        }
    }
}

pub fn force_kill_zcode() {
    let pids = zcode_kill_targets();
    if pids.is_empty() {
        log_warn("Tidak ada proses ZCode yang bisa ditutup (daftar kosong).");
        return;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        unsafe {
            for p in &pids {
                if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, *p) {
                    let _ = TerminateProcess(h, 1);
                    let _ = CloseHandle(h);
                }
            }
        }
        if !is_zcode_running() {
            return;
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("taskkill");
        c.arg("/F").arg("/T");
        for p in &pids {
            c.arg("/PID").arg(p.to_string());
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        match c.output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let snippet: String = err.trim().chars().take(160).collect();
                if err.contains("Access is denied") {
                    log_warn(&format!(
                        "Tidak bisa memaksa menutup sebagian proses ZCode (Access is denied): ZCode ini dulu menyala sebagai ADMIN sementara tool sekarang non-admin. Tutup ZCode sekali lewat Task Manager (klik kanan ZCode.exe -> End task); setelah ini tool menyalakan ZCode dengan status sama seperti dirinya, jadi tidak terulang. ({})",
                        snippet
                    ));
                } else {
                    log_warn(&format!(
                        "taskkill /F gagal untuk {} proses ZCode ({}).",
                        pids.len(),
                        snippet
                    ));
                }
            }
            Err(e) => log_warn(&format!("taskkill gagal dijalankan: {}", e)),
        }
    }
    #[cfg(unix)]
    {
        for p in &pids {
            unsafe {
                let _ = libc::kill(*p as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

// Path ZCode.exe bisa berbeda di PC lain Ã¢â‚¬â€ coba kandidat yang wajar sebelum menyerah pada config.
/// Kandidat lokasi binary ZCode di Linux/macOS (dipakai default_config & resolve_zcode_exe).
#[cfg(not(windows))]
fn unix_zcode_candidates() -> Vec<String> {
    let home = cfg::home();
    let mut cands: Vec<String> = Vec::new();
    for name in ["zcode", "ZCode", "zcode-desktop"] {
        if let Some(p) = find_in_path(name) {
            cands.push(p.to_string_lossy().to_string());
        }
    }
    #[cfg(target_os = "macos")]
    {
        cands.push(String::from("/Applications/ZCode.app/Contents/MacOS/ZCode"));
        if !home.is_empty() {
            cands.push(format!("{}/Applications/ZCode.app/Contents/MacOS/ZCode", home));
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        for p in [
            "/opt/ZCode/zcode",
            "/opt/ZCode/ZCode",
            "/opt/zcode/zcode",
            "/usr/bin/zcode",
            "/usr/local/bin/zcode",
            "/usr/lib/zcode/zcode",
            "/usr/share/zcode/zcode",
        ] {
            cands.push(String::from(p));
        }
        if !home.is_empty() {
            let hp = Path::new(&home);
            for rel in [
                ".local/bin/zcode",
                ".local/share/ZCode/zcode",
                ".local/share/zcode/zcode",
                "Applications/ZCode.AppImage",
            ] {
                cands.push(hp.join(rel).to_string_lossy().to_string());
            }
            for dir in [hp.join("Applications"), hp.join("Desktop"), hp.to_path_buf()] {
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        let fname = e.file_name().to_string_lossy().to_lowercase();
                        if fname.contains("zcode") && fname.ends_with(".appimage") && e.path().is_file() {
                            cands.push(e.path().to_string_lossy().to_string());
                        }
                    }
                }
            }
        }
    }
    cands
}

#[cfg(not(windows))]
pub fn default_zcode_exe_path() -> String {
    for p in unix_zcode_candidates() {
        if Path::new(&p).is_file() {
            return p;
        }
    }
    #[cfg(target_os = "macos")]
    {
        String::from("/Applications/ZCode.app/Contents/MacOS/ZCode")
    }
    #[cfg(not(target_os = "macos"))]
    {
        String::from("/opt/ZCode/zcode")
    }
}

pub fn resolve_zcode_exe() -> String {
    let c = cfg::cfg();
    #[cfg(windows)]
    {
        let pf = std::env::var("ProgramFiles").unwrap_or_default();
        let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
        let la = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let mut candidates: Vec<String> = vec![c.zcode_exe.clone()];
        if !la.is_empty() {
            candidates.push(format!("{}\\Programs\\ZCode\\ZCode.exe", la));
        }
        candidates.push(format!("{}\\AppData\\Local\\Programs\\ZCode\\ZCode.exe", cfg::home()));
        if !pf.is_empty() {
            candidates.push(format!("{}\\ZCode\\ZCode.exe", pf));
        }
        if !pf86.is_empty() {
            candidates.push(format!("{}\\ZCode\\ZCode.exe", pf86));
        }
        for p in candidates.iter() {
            if std::path::Path::new(p).exists() {
                return p.clone();
            }
        }
        c.zcode_exe.clone()
    }
    #[cfg(not(windows))]
    {
        if !c.zcode_exe.is_empty() {
            if Path::new(&c.zcode_exe).is_file() {
                return c.zcode_exe.clone();
            }
            if let Some(found) = find_in_path(&c.zcode_exe) {
                return found.to_string_lossy().to_string();
            }
        }
        for p in unix_zcode_candidates() {
            if Path::new(&p).is_file() {
                return p;
            }
        }
        c.zcode_exe.clone()
    }
}

pub fn start_zcode() {
    let exe = resolve_zcode_exe();
    #[cfg(windows)]
    {
        // Selalu nyalakan ZCode dengan status admin yang sama dengan tool;
        // bila tool sendiri berjalan sebagai admin, ZCode diluncurkan dengan
        // token non-elevated supaya sesi tool non-admin berikutnya tetap bisa
        // menutupnya (taskkill /F "Access is denied").
        let dir = std::path::Path::new(&exe).parent().unwrap_or(std::path::Path::new("."));
        let mut args: Vec<String> = Vec::new();
        // Kanal ganti-akun-langsung: port debugging dipilih Chromium sendiri dan
        // tercatat di file DevToolsActivePort (dibaca hotsw saat switch tanpa
        // tutup-buka). Tanpa flag ini opsi [2] hanya bisa menulis credentials.
        if cfg::cfg().hot_switch {
            args.push(String::from("--remote-debugging-port=0"));
        }
        // NODE_OPTIONS=--inspect=0: semua proses Node anak (app-server per
        // sesi = eksekutor request model) mendengarkan inspector Node — pintu
        // failover permintaan (tangkap response kuota-habis, tahan, ganti
        // token akun sehat, ulangi) tanpa menutup aplikasi dan tanpa memutus
        let node_opts = crate::hosthook::node_options();
        // ZR_HOOK/ZR_DATA_DIR: hook di dalam ZCode (NODE_OPTIONS maupun suntikan
        // zcode.cjs) membaca file koordinasi milik salinan ini, bukan store global
        let hook = crate::hosthook::hook_path().to_string_lossy().to_string();
        let data_dir = cfg::store_dir().to_string_lossy().to_string();
        let env_set: Vec<(&str, &str)> = if cfg::cfg().hot_switch {
            vec![
                ("NODE_OPTIONS", node_opts.as_str()),
                ("ZR_HOOK", hook.as_str()),
                ("ZR_DATA_DIR", data_dir.as_str()),
            ]
        } else {
            vec![("ZR_HOOK", hook.as_str()), ("ZR_DATA_DIR", data_dir.as_str())]
        };
        let res = crate::winutil::spawn_non_elevated(
            &exe,
            &args,
            &dir.to_string_lossy(),
            &["ELECTRON_RUN_AS_NODE"], // penting: agar ZCode.exe jalan sebagai aplikasi, bukan node
            &env_set,
        );
        if let Err(e) = res {
            log_error(&format!(
                "Gagal menjalankan ZCode.exe ({}): {} - cek \"zcodeExe\" di {}",
                exe,
                e,
                cfg::config_path().display()
            ));
        }
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(&exe);
        c.env_remove("ELECTRON_RUN_AS_NODE")
            .env("ZR_HOOK", crate::hosthook::hook_path())
            .env("ZR_DATA_DIR", cfg::store_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = Path::new(&exe).parent().filter(|p| !p.as_os_str().is_empty() && p.is_dir()) {
            c.current_dir(dir);
        }
        if cfg::cfg().hot_switch {
            let node_opts = crate::hosthook::node_options();
            if !node_opts.is_empty() {
                c.env("NODE_OPTIONS", node_opts);
            }
            c.arg("--remote-debugging-port=0");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                c.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        let res = c.spawn();
        if let Err(e) = res {
            log_error(&format!(
                "Gagal menjalankan ZCode ({}): {} - cek \"zcodeExe\" di {}",
                exe,
                e,
                cfg::config_path().display()
            ));
        }
    }
}

pub async fn sleep_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub async fn wait_zcode_up(max_ms: u64) -> bool {
    let deadline = logging::now_ms() + max_ms as i64;
    while logging::now_ms() < deadline {
        if is_zcode_running() {
            return true;
        }
        sleep_ms(25).await;
    }
    false
}

fn set_restarting(v: bool) {
    *logging::RESTARTING.lock().unwrap() = v;
}

/// Tutup ZCode sepenuhnya: tutup rapi dulu, paksa bila perlu, tunggu benar-benar mati.
async fn close_zcode_fully() {
    log_info_quiet("Menutup aplikasi ZCode ...");
    hotsw::clear_cached_debug_port();
    close_zcode_gracefully();
    let cfg_wait_ms = (cfg::cfg().graceful_close_max_sec * 1000.0).max(0.0) as i64;
    let graceful_deadline = logging::now_ms() + cfg_wait_ms.min(180);
    let mut gone;
    loop {
        gone = !is_zcode_running();
        if gone || logging::now_ms() >= graceful_deadline {
            break;
        }
        sleep_ms(20).await;
    }
    if !gone {
        log_info_quiet("Belum keluar -- paksa tutup (proses tool dilindungi) ...");
        force_kill_zcode();
        let force_deadline = logging::now_ms() + 6000;
        loop {
            gone = !is_zcode_running();
            if gone || logging::now_ms() >= force_deadline {
                break;
            }
            sleep_ms(20).await;
        }
    }
}

/// Nyalakan ZCode + verifikasi benar-benar menyala; coba ulang sekali bila perlu.
async fn start_zcode_verified() -> bool {
    start_zcode();
    let mut up = wait_zcode_up(6000).await;
    if !up {
        log_warn("ZCode belum terdeteksi menyala -- mencoba sekali lagi ...");
        start_zcode();
        up = wait_zcode_up(8000).await;
    }
    if up {
        log_info_quiet("ZCode dibuka kembali dan terdeteksi berjalan.");
    } else {
        log_error("ZCode gagal menyala otomatis -- silakan buka manual. Credentials akun baru sudah aktif.");
    }
    up
}

pub async fn restart_zcode() {
    set_restarting(true);
    if is_zcode_running() {
        close_zcode_fully().await;
        sleep_ms((cfg::cfg().restart_delay_sec * 1000.0).max(0.0) as u64).await;
    }
    start_zcode_verified().await;
    set_restarting(false);
}

/// Reset identitas device aplikasi ZCode (deviceMid + telemetri): aplikasi
/// berikutnya menyala sebagai "PC baru" — deviceMid baru ter-registrasi via
/// telemetri, yang di cara manual membuat grant plan turun seketika.
/// File lama diamankan dengan akhiran .bak supaya bisa dikembalikan.
pub fn reset_zcode_device_identity() {
    let v2 = std::path::PathBuf::from(cfg::zcode_data_home()).join(".zcode").join("v2");
    let stamp = logging::now_ms();
    for f in ["telemetry-state.json", "onboarding-record.json"] {
        let p = v2.join(f);
        if p.exists() {
            let bak = v2.join(format!("{}.bak-{}", f, stamp));
            match std::fs::rename(&p, &bak) {
                Ok(()) => log_info_quiet(&format!("identitas device direset: {} -> {}", f, bak.display())),
                Err(e) => log_warn(&format!("gagal reset {}: {}", f, e)),
            }
        }
    }
}

/// AKTIVASI ALA PC BARU — replikasi persis cara manual: tutup aplikasi,
/// tulis kredensial akun ini, reset identitas device aplikasi, lalu buka
/// ZCode. Aplikasi menyala sebagai device baru dengan akun ini aktif —
/// grant Start Plan turun otomatis tanpa captcha.
pub async fn activate_like_new_pc(name: &str) -> store::AResult<()> {
    outln(&format!("  [AKTIFASI] {} — tutup ZCode, reset identitas device, buka ulang ...", name));
    perform_switch(name, SwitchMode::WriteOnly, true).await?;
    close_zcode_fully().await;
    reset_zcode_device_identity();
    sleep_ms(1200).await;
    start_and_wait_zcode().await;
    outln("  [AKTIFASI] ZCode menyala sebagai device baru — grant plan turun otomatis;");
    outln("      biarkan aplikasi terbuka ±1 menit lalu cek: `zr list`.");
    Ok(())
}

/// Nyalakan ZCode (dipakai saat aplikasi sedang mati dan akun baru sudah ditulis).
pub async fn start_and_wait_zcode() -> bool {
    set_restarting(true);
    let up = async {
        start_zcode();
        let mut up = wait_zcode_up(6000).await;
        if !up {
            log_warn("Belum terdeteksi menyala -- mencoba sekali lagi ...");
            start_zcode();
            up = wait_zcode_up(8000).await;
        }
        up
    }
    .await;
    set_restarting(false);
    up
}

/// Penjaga: bila ZCode tertutup (siapa pun alasannya), buka ulang secepatnya.
pub fn start_keep_alive() {
    if !cfg::cfg().keep_zcode_open {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(
            (cfg::cfg().keep_alive_check_sec.max(1.0) * 1000.0) as u64,
        ));
        if *logging::RESTARTING.lock().unwrap() {
            continue;
        }
        if !is_zcode_running() {
            log_warn("ZCode tertutup Ã¢â‚¬â€ membuka ulang otomatis ...");
            start_zcode();
        }
    });
}

pub fn write_pid() {
    let _ = store::atomic_write(&cfg::pid_path(), &std::process::id().to_string());
}

// ---------- registri daemon lintas-folder (advisory) ----------
//
// Dengan store per-salinan, pid file tidak lagi dibagi antar folder — dua
// folder bisa sama-sama menjalankan daemon dan berebut ZCode yang SAMA
// (satu PC = satu credentials.json). Registri ini di ~\.zcode-rotator
// (terbaca semua salinan) hanya memberi PERINGATAN, tidak memblokir; entri
// ber-pid mati dipangkas otomatis saat dibaca.

fn daemon_registry_path() -> PathBuf {
    cfg::legacy_store_dir().join("daemons.json")
}

/// Baca registri; entri ber-pid mati dibuang sekaligus (pruning best-effort).
fn daemon_registry_read() -> Map<String, Value> {
    let mut map = Map::new();
    if let Ok(txt) = std::fs::read_to_string(daemon_registry_path()) {
        if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&txt) {
            map = o;
        }
    }
    map.retain(|_, v| v.get("pid").and_then(|p| p.as_u64()).map(|p| pid_alive(p as u32)).unwrap_or(false));
    map
}

fn daemon_registry_tulis() {
    let mut map = daemon_registry_read();
    map.insert(
        cfg::store_dir().to_string_lossy().to_string(),
        serde_json::json!({ "pid": std::process::id(), "at": logging::now_ms() }),
    );
    daemon_registry_simpan(&map);
}

fn daemon_registry_hapus() {
    let mut map = daemon_registry_read();
    if map.remove(&cfg::store_dir().to_string_lossy().to_string()).is_some() {
        daemon_registry_simpan(&map);
    }
}

fn daemon_registry_simpan(map: &Map<String, Value>) {
    let p = daemon_registry_path();
    if let Some(induk) = p.parent() {
        let _ = std::fs::create_dir_all(induk);
    }
    match serde_json::to_string(map) {
        Ok(txt) => {
            let _ = store::atomic_write(&p, &txt);
        }
        Err(_) => {}
    }
}

/// Peringatkan bila daemon dari folder BERBEDA masih hidup (tidak memblokir).
fn daemon_registry_peringatkan() {
    let map = daemon_registry_read();
    let kunci = cfg::store_dir().to_string_lossy().to_string();
    for (folder, v) in map.iter() {
        if folder == &kunci {
            continue;
        }
        let pid = v.get("pid").and_then(|p| p.as_u64()).unwrap_or(0);
        outln(&format!(
            "[!] Daemon lain masih hidup dari folder: {} (PID {}) — dua daemon akan berebut ZCode yang sama. Hentikan salah satu dengan \"zr stop\" di foldernya.",
            folder, pid
        ));
    }
}

/// Apakah proses dengan PID ini masih hidup? Ã¢â‚¬â€ OpenProcess API murni
/// (dulu: tasklist subprocess yang menciptakan jendela berkedip dari daemon).
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => {
                    let _ = CloseHandle(h);
                    true
                }
                Err(_) => false,
            }
        }
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        if proc_is_zombie(pid) {
            return false;
        }
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(all(not(windows), not(unix)))]
    {
        let _ = pid;
        false
    }
}

