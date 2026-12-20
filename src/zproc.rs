// zproc.rs Ã¢â‚¬â€ manajemen proses ZCode (port bagian "Proses ZCode" zcode-rotator.js)
//
// PENTING: operasi kill/cek HARUS mengeluarkan proses tool ini + leluhurnya dari
// daftar, kalau tidak, tool akan membunuh dirinya sendiri saat me-restart aplikasi.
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

// ---------- ganti akun (performSwitch) ----------

/// Tulis credentials.json dari snapshot akun target. Dipakai dua kali saat
/// switch dengan restart: sebelum ZCode ditutup (jaga-jaga app menimpa balik)
/// dan sekali lagi SETELAH ZCode pasti mati (tulisan final yang tak bisa
/// ditimpa siapa pun).
fn write_switch_files(acc: &store::Account) {
    let jwt = crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if !jwt.is_empty() {
        crate::hosthook::tulis_active_token(&acc.name, &jwt);
    }
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    if let Some(parent) = cred_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = store::atomic_write(&cred_path, &acc.raw);
    bootstrap_app_state(cred_path.parent().unwrap_or(std::path::Path::new(".")));
}

/// Lengkapi file state aplikasi yang HILANG di PC/laptop baru supaya UI langsung
/// mengenali akun yang ditulis (temuan REA atas app.asar: chip akun kiri-bawah
/// menampilkan "Connect" bila restoreCachedSession gagal — salah satunya karena
/// providerFamilyDomain/connectionSelections belum ada dan migrasi bawaan
/// aplikasi tidak ada di versi lama). Hanya mengisi nilai yang tidak ada —
/// tidak pernah menimpa pilihan pengguna.
fn bootstrap_app_state(v2_dir: &Path) {
    // 1) provider_config.json: providerOrder minimal berisi "zai"
    let pc_path = v2_dir.join("provider_config.json");
    let pc_needs_fix = (|| -> bool {
        match std::fs::read_to_string(&pc_path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => {
                    let has_zai = v
                        .get("config")
                        .and_then(|c| c.get("providerOrder"))
                        .and_then(|o| o.as_array())
                        .map(|a| a.iter().any(|x| x.as_str() == Some("zai")))
                        .unwrap_or(false);
                    !has_zai
                }
                Err(_) => false, // korup -> biarkan aplikasi yang pulihkan
            },
            Err(_) => true, // tidak ada -> buat
        }
    })();
    if pc_needs_fix {
        let doc = serde_json::json!({
            "schemaVersion": 1,
            "config": {
                "providerOrder": ["zai"],
                "providerConfigRules": { "providerRules": [] },
                "modelConfigRules": {
                    "providerModelRules": [],
                    "manualProviderModelRules": []
                }
            }
        });
        let _ = store::atomic_write(&pc_path, &serde_json::to_string_pretty(&doc).unwrap_or_default());
        log_info_quiet("provider_config.json dilengkapi (providerOrder zai) — state PC/laptop baru.");
    }

    // 2) setting.json: providerFamilyDomain + providerFamilyConnectionSelections
    let st_path = v2_dir.join("setting.json");
    let mut obj: Map<String, Value> = match std::fs::read_to_string(&st_path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        Err(_) => Map::new(),
    };
    let mut changed = false;
    if !obj.contains_key("providerFamilyDomain") {
        obj.insert(String::from("providerFamilyDomain"), Value::String(String::from("zai")));
        changed = true;
    }
    if !obj.contains_key("providerFamilyDomainMigrated") {
        obj.insert(String::from("providerFamilyDomainMigrated"), Value::Bool(true));
        changed = true;
    }
    if !obj.contains_key("providerFamilyConnectionSelections") {
        obj.insert(
            String::from("providerFamilyConnectionSelections"),
            serde_json::json!({ "zai": { "kind": "individual-coding-plan" } }),
        );
        changed = true;
    }
    if changed {
        let doc = Value::Object(obj);
        let _ = store::atomic_write(&st_path, &serde_json::to_string_pretty(&doc).unwrap_or_default());
        log_info_quiet("setting.json dilengkapi (providerFamilyDomain/ConnectionSelections) — state PC/laptop baru.");
    }
}

// ---------- verifikasi pasca-restart (temuan REA: app.asar mencatat hasil
// restore sesi OAuth di log aplikasi; kita bisa TAHU kenapa UI masih Connect) ----------

/// Rekam ukuran file log terbaru sebelum ZCode dinyalakan ulang; dipakai untuk
/// membaca HANYA baris baru milik sesi startup yang barusan.
fn snapshot_log_sizes() -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for f in crate::taillog::list_log_files() {
        if let Ok(st) = std::fs::metadata(&f) {
            out.push((f, st.len()));
        }
    }
    out
}

/// Baca tambahan file log sejak ukuran terekam; file yang BARU muncul setelah
/// snapshot (rotasi tanggal) dibaca dari nol.
fn read_log_growth(snapshot: &[(PathBuf, u64)]) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut lines = Vec::new();
    for f in crate::taillog::list_log_files() {
        let prev = snapshot
            .iter()
            .find(|(p, _)| p == &f)
            .map(|(_, s)| *s)
            .unwrap_or(0);
        let Ok(st) = std::fs::metadata(&f) else { continue };
        let size = st.len();
        let start = if size >= prev { prev } else { 0 };
        if size == start {
            continue;
        }
        let Ok(mut fh) = std::fs::File::open(f) else { continue };
        if fh.seek(SeekFrom::Start(start)).is_err() {
            continue;
        }
        let len = (size - start).min(4 * 1024 * 1024) as usize;
        let mut buf = vec![0u8; len];
        if fh.read(&mut buf).is_err() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        for line in crate::taillog::split_lines(&text) {
            if !line.trim().is_empty() {
                lines.push(line.to_string());
            }
        }
    }
    lines
}

/// Nama tampilan akun dari user_id (uuid user_info) — untuk mencocokkan akun
/// yang benar-benar dimuat aplikasi dengan akun target switch.
fn account_name_by_user_id(user_id: &str, hint: Option<&store::Account>) -> Option<String> {
    if user_id.is_empty() {
        return None;
    }
    if let Some(acc) = hint {
        if let Some(id) = store::account_identity(&acc.cred_obj) {
            let uid = id
                .info
                .get("user_id")
                .or_else(|| id.info.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if uid == user_id {
                return Some(acc.name.clone());
            }
        }
    }
    for n in store::list_account_names() {
        if let Ok(acc) = store::load_account(&n) {
            if let Some(id) = store::account_identity(&acc.cred_obj) {
                let uid = id
                    .info
                    .get("user_id")
                    .or_else(|| id.info.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if uid == user_id {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn can_restore_cached_session_cleanly(acc: &store::Account) -> bool {
    if !is_zcode_running() || !ensure_target_credentials(acc) {
        return false;
    }
    let (ok, _) = crate::crypt::verify_snapshot_local(&acc.cred_obj);
    if !ok {
        return false;
    }
    let ap = crate::net::decrypt_field(&acc.cred_obj, "oauth:active_provider");
    if ap != "zai" {
        return false;
    }
    if store::account_identity(&acc.cred_obj).is_none() {
        return false;
    }
    if store::credentials_access_has_exp(&acc.raw) {
        return false;
    }
    !crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken").is_empty()
}

fn parse_oauth_log_verdict(acc: &store::Account, snapshot: &[(PathBuf, u64)]) -> Option<Result<String, String>> {
    let lines = read_log_growth(snapshot);
    let mut oauth_lines: Vec<&String> = lines.iter().filter(|l| l.contains("oauthService")).collect();
    if oauth_lines.is_empty() {
        return None;
    }
    oauth_lines.reverse(); // terbaru dulu
    let joined = oauth_lines
        .iter()
        .map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(rest) = joined.split("restoreCachedSession restored:").nth(1) {
        let id = rest
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .to_string();
        let loaded = account_name_by_user_id(&id, Some(acc));
        return Some(match loaded {
            Some(name) if name == acc.name => Ok(name),
            Some(name) => Err(format!(
                "ZCode memuat akun \"{}\", bukan \"{}\" — credentials.json tertimpa aplikasi. Ulangi switch.",
                name, acc.name
            )),
            None => Ok(id),
        });
    }
    if joined.contains("clearCorruptOAuthSession") || joined.contains("decrypt failed") {
        return Some(Err(String::from(
            "kredensial tidak bisa didekrip di PC ini (snapshot bukan buatan PC ini) — pindahkan lewat: Export di PC lama -> Import di PC ini",
        )));
    }
    if joined.contains("no active provider") {
        return Some(Err(String::from(
            "oauth:active_provider hilang dari credentials.json — ulangi switch akun ini",
        )));
    }
    if joined.contains("missing cached user profile") {
        return Some(Err(String::from(
            "profil pengguna (oauth:zai:user_info) tidak valid — tambahkan ulang akun (menu [2])",
        )));
    }
    if joined.contains("login JWT expired") {
        return Some(Err(String::from(
            "token sesi kedaluwarsa — login ulang akun ini (menu [2])",
        )));
    }
    if joined.contains("missing zcodejwttoken") {
        return Some(Err(String::from(
            "credentials.json kehilangan zcodejwttoken — ulangi switch akun ini",
        )));
    }
    if joined.contains("signed-out") {
        return Some(Err(String::from(
            "aplikasi menganggap sesi tidak ada — cek zr diag",
        )));
    }
    None
}

/// Setelah ZCode menyala, tunggu sebentar lalu cari jejak restore OAuth di
/// TAMBAHAN log aplikasi. Hasil: Ok(nama_akun) | Gagal(pesan) | Netral(pesan).
/// Pola log berasal dari app.asar 3.15.x ([oauthService] restoreCachedSession).
async fn verify_switch_startup(acc: &store::Account, snapshot: &[(PathBuf, u64)]) -> Result<String, String> {
    // Cek cepat (hingga 150ms): bila log sudah tertulis, pakai langsung.
    let fast_deadline = logging::now_ms() + 150;
    loop {
        if let Some(v) = parse_oauth_log_verdict(acc, snapshot) {
            return v;
        }
        if logging::now_ms() >= fast_deadline {
            break;
        }
        sleep_ms(30).await;
    }
    // Bila ZCode sudah berjalan dan seluruh prasyarat restoreCachedSession
    // pada credentials.json di disk terpenuhi penuh, tidak perlu menahan
    // terminal 5 detik menunggu cold-boot Electron menulis log: kembalikan
    // segera dan pantau log di latar belakang.
    if can_restore_cached_session_cleanly(acc) {
        let acc_bg = acc.clone();
        let snap_bg = snapshot.to_vec();
        tokio::spawn(async move {
            let bg_deadline = logging::now_ms() + 15_000;
            while logging::now_ms() < bg_deadline {
                if let Some(v) = parse_oauth_log_verdict(&acc_bg, &snap_bg) {
                    if let Err(reason) = v {
                        log_warn(&format!(
                            "Verifikasi latar: ZCode belum menerima sesi \"{}\": {}",
                            acc_bg.name, reason
                        ));
                    }
                    break;
                }
                sleep_ms(250).await;
            }
        });
        return Ok(acc.name.clone());
    }
    let deadline = logging::now_ms() + 15_000;
    loop {
        if let Some(v) = parse_oauth_log_verdict(acc, snapshot) {
            return v;
        }
        if logging::now_ms() >= deadline {
            return Err(String::from(
                "tidak ada jejak restore OAuth baru di log aplikasi — ZCode mungkin tidak berhasil ditutup/dinyalakan ulang, belum selesai boot, atau versi log berbeda. Bila UI masih Connect, jalankan: zr diag",
            ));
        }
        sleep_ms(120).await;
    }
}

fn stamp_switch_state(target: &str, manual: bool) {
    let mut st = store::load_state();
    let obj = store::state_obj_mut(&mut st);
    obj.insert(String::from("currentAccount"), serde_json::Value::String(target.to_string()));
    obj.insert(String::from("lastSwitchAt"), serde_json::Value::String(logging::ts()));
    if manual {
        // masa jaga pilihan manual: daemon tidak boleh mengganti balik
        let hold = logging::now_ms() + (cfg::cfg().manual_hold_min * 60_000.0) as i64;
        let iso = chrono::DateTime::from_timestamp_millis(hold)
            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .unwrap_or_default();
        obj.insert(String::from("manualHoldUntil"), serde_json::Value::String(iso));
    }
    store::save_state(&st);
}

/// Apakah tool ini dijalankan dari terminal DI DALAM aplikasi ZCode?
/// Diketahui dari rantai proses: bila leluhur kita ada yang bernama
/// ZCode.exe, membunuh ZCode berarti ikut mematikan tool ini.
pub fn is_inside_zcode() -> bool {
    #[cfg(windows)]
    {
        use std::collections::HashMap;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut tree: HashMap<u32, (String, u32)> = HashMap::new();
        unsafe {
            let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                Ok(h) => h,
                Err(_) => return false,
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    tree.insert(entry.th32ProcessID, (name, entry.th32ParentProcessID));
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        let mut cur = std::process::id();
        for _ in 0..10 {
            let Some((name, parent)) = tree.get(&cur) else { break };
            if name.eq_ignore_ascii_case("ZCode.exe") {
                return true;
            }
            if *parent == 0 || *parent == cur {
                break;
            }
            cur = *parent;
        }
        false
    }
    #[cfg(target_os = "linux")]
    {
        let resolved = resolve_zcode_exe();
        let target_canon = std::fs::canonicalize(&resolved).ok();
        let mut cur = std::process::id();
        for _ in 0..16 {
            let Some((_, ppid)) = proc_stat_state_and_ppid(cur) else { break };
            if ppid <= 1 || ppid == cur {
                break;
            }
            if is_zcode_proc(ppid, target_canon.as_deref()) {
                return true;
            }
            cur = ppid;
        }
        false
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        false
    }
}

fn spawn_switch_restart_helper(target: &str) {
    let self_exe = cfg::exe_path();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new(&self_exe)
            .args(["__switch-restart", target])
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(&self_exe);
        c.args(["__switch-restart", target])
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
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
        let _ = c.spawn();
    }
}

/// Perintah tersembunyi (dipanggil detached oleh perform_switch): tool berjalan
/// dari terminal di dalam ZCode, jadi membunuh ZCode dari proses tool akan ikut
/// mematikan tool + terminalnya. Helper ini lepas dari pohon proses itu:
/// tunggu induk keluar -> tutup ZCode -> tulis ulang credentials (app pasti
/// mati, tak bisa menimpa) -> nyalakan dengan akun baru.
pub async fn cmd_switch_restart(args: &[String]) {
    let Some(target) = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    sleep_ms(1200).await;
    set_restarting(true);
    let snap = snapshot_log_sizes();
    close_zcode_fully().await;
    if let Ok(acc) = store::load_account(&target) {
        write_switch_files(&acc);
    }
    let up = start_zcode_verified().await;
    set_restarting(false);
    if !up {
        log_error("Helper gagal menyalakan ulang ZCode -- buka manual. Credentials akun baru sudah aktif di file.");
        return;
    }
    if let Ok(acc) = store::load_account(&target) {
        match verify_switch_startup(&acc, &snap).await {
            Ok(loaded) if loaded == acc.name => {
                log_info_quiet(&format!("Verifikasi: ZCode memuat akun \"{}\" (log aplikasi).", acc.name))
            }
            Ok(other) => log_warn(&format!(
                "Verifikasi: ZCode memuat sesi user {} (bukan snapshot \"{}\") — credentials tertimpa aplikasi?",
                other, acc.name
            )),
            Err(reason) => log_warn(&format!("Verifikasi: ZCode belum menerima sesi \"{}\": {}", acc.name, reason)),
        }
    }
    // helper berjalan lepas dari console — penyegaran kuota tetap dijalankan
    // (senyap) supaya bar kuota tidak menampilkan akun lama
    segarkan_kuota_setelah_nyala(false).await;
}

/// Pastikan credentials.json benar-benar memuat sesi akun target. Aplikasi
/// yang sedang berjalan bisa menimpanya balik dengan sesi memorinya di
/// antara penulisan tool dan pembacaan restore — bila isinya bukan target,
/// tulis ulang dari snapshot.
fn ensure_target_credentials(acc: &store::Account) -> bool {
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    let live = std::fs::read_to_string(&cred_path).ok();
    let sama = live
        .as_deref()
        .and_then(|raw| store::parse_credentials(raw).ok())
        .and_then(|o| store::account_identity(&o))
        .zip(store::account_identity(&acc.cred_obj))
        .is_some_and(|(a, b)| a.fingerprint == b.fingerprint);
    if sama {
        return true;
    }
    if let Some(parent) = cred_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    store::atomic_write(&cred_path, &acc.raw).is_ok()
}

/// Seed panel kuota: data kuota AKTIF dalam bentuk peta model -> {remaining,
/// number, reset(ms)} (JSON) — ditarik langsung dari API billing memakai JWT +
/// deviceMid akun yang baru aktif. None bila gagal / tanpa plan.
async fn seed_panel_aktif() -> Option<String> {
    let (nama, _) = store::detect_active_account()?;
    let acc = store::load_account(&nama).ok()?;
    let jwt = crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    if jwt.is_empty() {
        return None;
    }
    let mid = crate::device::ensure_for_account(&nama, &acc.meta).device_mid;
    let (status, raw) = crate::net::fetch_account_balance_raw_with_mid_cached(&jwt, &mid, 90_000).await;
    if status != 200 {
        return None;
    }
    let seeds = hotsw::seeds_from_balance(&raw?);
    if seeds.is_empty() {
        return None;
    }
    serde_json::to_string(&seeds).ok()
}

async fn segarkan_kuota_ui_with_seed(port: u16, _manual: bool, seed_opt: Option<String>) {
    let sj = match seed_opt {
        Some(s) => Some(s),
        None => seed_panel_aktif().await,
    };
    if let Some(sj) = sj {
        match hotsw::seed_and_patch_quota(port, &sj).await {
            Some((cache, state)) if cache > 0 || state > 0 => {
                log_info_quiet(&format!(
                    "Panel kuota disegarkan di tempat: cache={} state={} data akun baru -- tanpa memuat ulang layar.",
                    cache, state
                ));
                return;
            }
            _ => {}
        }
    }
    let _ = hotsw::refresh_usage_widgets(port).await;
    let _dihapus = hotsw::clear_usage_entitlement_cache(port).await.unwrap_or(0);
}

async fn segarkan_kuota_ui(port: u16, manual: bool) {
    segarkan_kuota_ui_with_seed(port, manual, None).await;
}

/// Perintah tersembunyi `zr __js <file>`: jalankan JS arbitrer di renderer UI
/// ZCode via kanal debugging — alat recon/pengembangan (hasil dicetak mentah,
/// dan ditulis ke file ZR_DIAG_OUT bila diisi karena stdout GUI-subsystem
/// tidak selalu sampai ke pipe terminal).
pub async fn cmd_js_eval(path: &str) {
    let expr = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            logging::out_raw(&format!("[js] gagal baca {}: {}\n", path, e));
            return;
        }
    };
    let Some(port) = hotsw::discover_debug_port().await else {
        logging::out_raw(&String::from(
            "[js] kanal debugging ZCode tidak ditemukan (ZCode mati / dinyalakan bukan oleh tool).\n",
        ));
        return;
    };
    let hasil = match hotsw::cdp_eval(port, &expr).await {
        Some(v) => v,
        None => String::from("[js] evaluate gagal / tanpa nilai."),
    };
    logging::out_raw(&format!("{}\n", hasil));
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, &hasil);
        }
    }
}

/// Perintah tersembunyi `zr __model <target>`: uji pindah model via dropdown
/// UI (recon/pengembangan) — hasil ditulis ke ZR_DIAG_OUT bila diisi.
pub async fn cmd_model_switch(target: &str) {
    let Some(port) = hotsw::discover_debug_port().await else {
        logging::out_raw(&String::from(
            "[model] kanal debugging ZCode tidak ditemukan.\n",
        ));
        return;
    };
    let ok = hotsw::ui_switch_model(port, target).await;
    let label = hotsw::ui_selected_model(port).await.unwrap_or_default();
    let hasil = format!("[model] target={} ok={} label={}", target, ok, label);
    logging::out_raw(&format!("{}\n", hasil));
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, &hasil);
        }
    }
}

/// GANTI MODEL MANUAL (menu [2] setelah ganti akun): pindahkan model chat
/// ZCode yang sedang hidup ke `target` ("GLM-5.4" / "GLM-5.3-Flash") lewat
/// dropdown model UI — jalur resmi aplikasi (store + RPC session/setModel
/// dijalankan ZCode sendiri, pilihan tersimpan sebagai model terakhir
/// workspace), jadi percakapan dan layar lain tidak terganggu.
pub async fn switch_model_manual(target: &str) {
    outln(&format!("    [i] Memilih model {} di ZCode ...", target));
    let Some(port) = hotsw::discover_debug_port().await else {
        outln("    [!] Kanal debugging ZCode tidak ditemukan — ZCode mati atau");
        outln("        dinyalakan bukan oleh tool ini; model belum diganti.");
        return;
    };
    if hotsw::ui_switch_model(port, target).await {
        let label = hotsw::ui_selected_model(port).await.unwrap_or_else(|| target.to_string());
        outln(&format!("    [OK] Model aktif sekarang: {}", label));
    } else {
        let label = hotsw::ui_selected_model(port).await.unwrap_or_default();
        outln(&format!(
            "    [!] Belum berhasil memilih {} (model tetap: {}).",
            target,
            if label.is_empty() { "-" } else { &label }
        ));
        outln("        Pastikan ada percakapan terbuka di ZCode, lalu ulangi.");
    }
}

/// Perintah tersembunyi `zr __kuota-segar`: jalankan SELURUH alur penyegaran
/// panel kuota SEKARANG terhadap ZCode yang sedang hidup (picu hook + timpa
/// cache dengan data API akun aktif + pasang pengamat pembuka panel) — tanpa
/// reload layar. Hasil juga ditulis ke file ZR_DIAG_OUT bila diisi.
pub async fn cmd_kuota_segar() {
    let Some(port) = hotsw::discover_debug_port().await else {
        let msg = String::from("[segar] kanal debugging ZCode tidak ditemukan (ZCode mati / dinyalakan bukan oleh tool).\n");
        logging::out_raw(&msg);
        if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
            if !p.trim().is_empty() {
                let _ = std::fs::write(&p, &msg);
            }
        }
        return;
    };
    let t0 = hotsw::usage_cache_newest_at(port).await.unwrap_or(0);
    segarkan_kuota_ui(port, false).await;
    let t1 = hotsw::usage_cache_newest_at(port).await.unwrap_or(0);
    let mut msg = format!(
        "[segar] selesai: cachedAt {} -> {} ({})\n",
        t0,
        t1,
        if t1 > t0 { "cache diperbarui" } else { "cache tidak berubah" }
    );
    if let Some(sj) = seed_panel_aktif().await {
        msg.push_str(&format!("[segar] data seed akun aktif: {}\n", sj));
    }
    logging::out_raw(&msg);
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, &msg);
        }
    }
}

/// Setelah ZCode dinyalakan (tutup-buka / cold start): beri jeda boot
/// menetap, lalu buang cache kuota + muat ulang UI supaya bar kuota
/// menampilkan akun baru sejak awal — tanpa ini boot men-paint snapshot
/// localStorage akun LAMA sebelum fetch baru selesai.
async fn segarkan_kuota_setelah_nyala(manual: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(6000);
    tokio::time::sleep(Duration::from_millis(600)).await;
    while tokio::time::Instant::now() < deadline {
        if let Some(port) = hotsw::discover_debug_port().await {
            segarkan_kuota_ui(port, manual).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn spawn_segarkan_kuota_setelah_nyala(manual: bool) {
    tokio::spawn(async move {
        segarkan_kuota_setelah_nyala(manual).await;
    });
}

/// Jalur ganti-langsung (temuan REA atas app.asar 3.15.3): credentials.json
/// dibaca host dari disk pada setiap panggilan, jadi begitu file ditulis semua
/// permintaan baru memakai akun baru. Identitas di layar diperbarui dengan
/// menyuntikkan profil baru ke state React renderer, lalu — supaya bar kuota
/// ("Today's balance") langsung mengikuti akun baru — cache entitlement
/// renderer dibuang dan layar dimuat ulang (percakapan dibuka kembali
/// otomatis oleh aplikasi). Bila aplikasi sedang mati, cukup nyalakan: akun
/// baru langsung terbaca saat boot (kuota tetap disegarkan setelahnya).
async fn hot_activate(acc: &store::Account, manual: bool) -> store::AResult<bool> {
    if !is_zcode_running() {
        if !cfg::cfg().keep_zcode_open {
            log_info_quiet("ZCode sedang tidak berjalan -- credentials akun baru sudah ditulis (tidak membuka ZCode otomatis).");
            return Ok(false);
        }
        let snap = if manual { Some(snapshot_log_sizes()) } else { None };
        log_info_quiet("ZCode tidak sedang berjalan -- menyalakan dengan akun baru ...");
        let up = start_and_wait_zcode().await;
        if up {
            log_info_quiet("ZCode menyala dengan akun baru.");
            if let Some(snap) = snap {
                report_switch_verdict(acc, snap).await;
            }
            segarkan_kuota_setelah_nyala(manual).await;
        } else {
            log_error("ZCode gagal menyala otomatis -- silakan buka manual. Credentials akun baru sudah aktif.");
        }
        return Ok(up);
    }
    let snap = if manual { Some(snapshot_log_sizes()) } else { None };
    let Some(port) = hotsw::discover_debug_port().await else {
        ensure_target_credentials(acc);
        // ZCode hidup tanpa kanal debugging (dinyalakan manual / oleh build lama):
        // sekali ini tool tutup-buka otomatis supaya akun benar-benar aktif di
        // layar. Setelah ini ZCode selalu dinyalakan tool dengan kanal debugging,
        // jadi pilihan [2] berikutnya berjalan tanpa tutup-buka. Daemon latar
        // belakang tidak ikut — penggunanya sengaja memilih tanpa-restart.
        if manual && cfg::cfg().hot_switch {
            outln("[i] Credentials akun baru sudah ditulis -- permintaan model & kuota berikutnya otomatis memakai akun ini.");
            outln("[i] ZCode sedang berjalan tanpa kanal ganti-langsung (dinyalakan bukan oleh tool).");
            outln("[i] Sekali ini ZCode ditutup-buka otomatis -- setelah itu pilihan [2] langsung aktif tanpa tutup-buka.");
            if is_inside_zcode() {
                spawn_switch_restart_helper(&acc.name);
                log_info_quiet("Terminal di dalam ZCode -- helper terpisah akan menutup-buka ZCode dengan akun baru.");
                return Ok(true);
            }
            set_restarting(true);
            close_zcode_fully().await;
            write_switch_files(&acc);
            let up = start_zcode_verified().await;
            set_restarting(false);
            if up {
                if let Some(s) = snap {
                    report_switch_verdict(acc, s).await;
                }
                segarkan_kuota_setelah_nyala(manual).await;
            } else {
                log_error("ZCode gagal menyala otomatis -- buka manual. Credentials akun baru sudah aktif di file.");
            }
            return Ok(up);
        }
        outln("[i] Credentials akun baru sudah ditulis -- permintaan model & kuota berikutnya otomatis memakai akun ini.");
        outln("[i] Layar ZCode belum bisa disegarkan otomatis: ZCode sedang berjalan tanpa kanal ganti-langsung (dinyalakan bukan oleh tool).");
        outln("[i] Pakai sekali pilihan [1] (tutup-buka) -- setelah itu pilihan [2] langsung aktif tanpa tutup-buka.");
        return Ok(false);
    };

    // ---- A) suntik profil baru + tambal chip TANPA memuat ulang (percakapan utuh) ----
    let debug_hot = std::env::var("ZR_DEBUG_HOT").as_deref() == Ok("1");
    let new_info = crate::net::decrypt_field(&acc.cred_obj, "oauth:zai:user_info");
    if debug_hot {
        eprintln!("[hot] user_info len={} port={}", new_info.len(), port);
    }
    if !new_info.is_empty() {
        // Nama tampilan pendek untuk chip — bentuk yang dipakai aplikasi
        // ("ushna" untuk username "ushna.jamal"; "cinndra454" tanpa titik).
        let display: String = (|| {
            let Ok(v) = serde_json::from_str::<Value>(&new_info) else {
                return String::new();
            };
            for k in ["displayName", "display_name", "name", "nickname"] {
                if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                    let s = s.trim();
                    if !s.is_empty() {
                        return s.to_string();
                    }
                }
            }
            if let Some(s) = v.get("username").and_then(|x| x.as_str()) {
                let s = s.trim();
                if !s.is_empty() {
                    return s.split('.').next().unwrap_or(s).to_string();
                }
            }
            if let Some(s) = v.get("email").and_then(|x| x.as_str()) {
                if let Some(local) = s.split('@').next() {
                    if !local.is_empty() {
                        return local.split('.').next().unwrap_or(local).to_string();
                    }
                }
            }
            String::new()
        })();
        let baru_username: String = (|| {
            let Ok(v) = serde_json::from_str::<Value>(&new_info) else { return String::new() };
            if let Some(s) = v.get("username").and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
            if let Some(s) = v.get("email").and_then(|x| x.as_str()) {
                if let Some(local) = s.split('@').next() {
                    if !local.is_empty() {
                        return local.to_string();
                    }
                }
            }
            String::new()
        })();

        // Jalur cepat (~15ms): suntik profil & tambal chip UI seketika tanpa
        // menunggu panggilan HTTP seed_panel_aktif(); penyegaran widget kuota
        // dijalankan di latar belakang (tokio::spawn) baik untuk manual maupun
        // rotasi otomatis.
        let fast_res = hotsw::fast_apply_account_ui(port, &new_info, &baru_username, &display).await;
        if let Some(fast) = fast_res {
            if debug_hot {
                eprintln!(
                    "[hot] fast: already={} hits={} patched={} lama={:?} kini={:?}",
                    fast.already_active, fast.hits, fast.patched, fast.label_lama, fast.label_kini
                );
            }
            if fast.already_active {
                log_info_quiet("Akun sudah aktif di layar -- tidak ada yang perlu diubah.");
                if manual {
                    outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
                }
                tokio::spawn(async move {
                    segarkan_kuota_ui(port, manual).await;
                });
                return Ok(true);
            }
            let chip_ok = !display.is_empty()
                && fast
                    .label_kini
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case(&display));
            let changed_ok = match (&fast.label_kini, &fast.label_lama) {
                (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
                (Some(a), None) => !a.is_empty(),
                _ => false,
            };
            if chip_ok || (fast.hits > 0 && changed_ok) {
                if fast.patched > 0 {
                    log_info_quiet("Tampilan akun ditambal di tempat -- widget kuota disegarkan di tempat ...");
                } else {
                    log_info_quiet("Profil akun disuntik ke UI -- widget kuota disegarkan di tempat ...");
                }
                if manual {
                    outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
                }
                tokio::spawn(async move {
                    segarkan_kuota_ui(port, manual).await;
                });
                return Ok(true);
            }
        }

        // Fallback bertahap bila UI sedang transien saat evaluasi cepat pertama
        let label_lama = hotsw::ui_login_trigger_label(port).await;
        if !display.is_empty() && label_lama.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(&display)) {
            log_info_quiet("Akun sudah aktif di layar -- tidak ada yang perlu diubah.");
            if manual {
                outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
            }
            segarkan_kuota_ui(port, manual).await;
            return Ok(true);
        }
        if !display.is_empty() {
            if let Some(lama) = label_lama.clone().filter(|l| !l.eq_ignore_ascii_case(&display)) {
                let patched = hotsw::patch_account_chip(port, &lama, &display).await.unwrap_or(0);
                let label_kini = hotsw::ui_login_trigger_label(port).await;
                if debug_hot {
                    eprintln!("[hot] tambal chip fallback: n={} label={:?}", patched, label_kini);
                }
                if label_kini.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(&display)) {
                    log_info_quiet("Tampilan akun ditambal di tempat -- widget kuota disegarkan di tempat ...");
                    if manual {
                        outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
                    }
                    segarkan_kuota_ui(port, manual).await;
                    return Ok(true);
                }
            }
        }
    }

    // id percakapan yang terbuka sekarang — hanya dibutuhkan bila jatuh ke
    // cadangan terakhir (reload layar)
    let before_ids = hotsw::ui_open_session_ids(port).await.unwrap_or_default();

    // ---- C) cadangan terakhir: segarkan seluruh layar; percakapan dibuka
    // kembali otomatis ----
    // percakapan yang terbuka: aplikasi membukanya kembali otomatis setelah
    // layar disegarkan (pane v4 dipulihkan dari layout tersimpan) — id-nya
    // sudah dicatat di atas (before_ids) untuk verifikasi pasca-reload.
    // Hingga 3 upaya: tulis -> bersihkan cache kuota + reload -> verifikasi.
    // Aplikasi bisa menimpa credentials.json dengan sesi lamanya di antara
    // tulis dan baca-restore; tulisan diulang dan layar disegarkan lagi bila
    // verifikasi menyimpang. (Jalur ini hanya untuk kondisi langka di mana
    // suntikan profil DAN tambalan chip sama-sama gagal.)
    let mut verdict: Result<String, String> = Err(String::from("layar tidak berhasil disegarkan lewat kanal debugging"));
    let mut reloaded_any = false;
    for _ in 0..3u32 {
        ensure_target_credentials(acc);
        hotsw::clear_usage_entitlement_cache(port).await;
        if !hotsw::reload_app_ui(port).await {
            break;
        }
        reloaded_any = true;
        match &snap {
            None => {
                verdict = Ok(String::new());
                break;
            }
            Some(s) => {
                let v = verify_switch_startup(acc, s).await;
                let cocok = v.as_ref().is_ok_and(|l| l == &acc.name);
                verdict = v;
                if cocok {
                    break;
                }
            }
        }
    }
    if reloaded_any {
        log_info_quiet("Layar ZCode disegarkan -- akun baru aktif tanpa tutup-buka ...");
        if manual {
            print_switch_verdict(acc, verdict);
            outln("[i] Layar disegarkan -- hanya kali ini, jalur tanpa muat ulang dipakai lagi berikutnya.");
        }
        if !before_ids.is_empty() {
            if hotsw::wait_session_pane_restored(port, &before_ids, 15_000).await {
                outln("[i] Percakapan yang terbuka dibuka kembali otomatis.");
            } else {
                outln("[i] Percakapan sebelumnya belum terbuka otomatis -- buka lagi dari daftar percakapan.");
            }
        }
        return Ok(true);
    }
    outln("[i] Credentials akun baru sudah ditulis -- permintaan model & kuota berikutnya otomatis memakai akun ini.");
    outln("[i] Layar tidak berhasil disegarkan otomatis -- buka ulang ZCode bila nama akun di layar ingin ikut berganti.");
    Ok(false)
}

/// Mode penyelesaian switch setelah credentials.json ditulis.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SwitchMode {
    /// tulis file saja — pemanggil mengatur prosesnya sendiri
    WriteOnly,
    /// aktifkan di aplikasi yang sedang berjalan TANPA tutup-buka
    /// (segarkan layar via kanal debugging; aplikasi mati -> cukup dinyalakan)
    Hot,
    /// jalur klasik: tutup ZCode -> tulis ulang -> nyalakan
    Restart,
}

struct PreClosedRestart {
    target: String,
    backup: Option<PathBuf>,
    log_snapshot: Vec<(PathBuf, u64)>,
}

static PRE_CLOSED_RESTART: Mutex<Option<PreClosedRestart>> = Mutex::new(None);

async fn sync_and_backup_live_before_switch(target: &str) -> store::AResult<Option<PathBuf>> {
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    if !cred_path.exists() {
        return Ok(None);
    }
    // Sinkronkan snapshot akun AKTIF dengan credentials.json live hanya bila
    // isinya berbeda dari snapshot ("fingerprint" = token diputar aplikasi).
    // Bila "exact", file live identik dengan snapshot sehingga tidak perlu
    // cek jaringan maupun tulis ulang ke disk.
    if let Some((active_name, match_kind)) = store::detect_active_account() {
        if active_name != target && match_kind != "exact" {
            if let Ok(live_raw) = std::fs::read_to_string(&cred_path) {
                let valid_live = store::parse_credentials(&live_raw)
                    .ok()
                    .and_then(|o| store::account_identity(&o))
                    .is_some();
                let mut live_healthy = valid_live && !store::credentials_access_has_exp(&live_raw);
                if live_healthy {
                    if let Ok(live_obj) = store::parse_credentials(&live_raw) {
                        let live_jwt = crate::net::decrypt_field(&live_obj, "zcodejwttoken");
                        if !live_jwt.is_empty() {
                            if let Some((st, _)) = crate::net::recent_jwt_balance_raw(&live_jwt, 600_000) {
                                if st == 401 || st == 403 {
                                    live_healthy = false;
                                    log_warn(&format!(
                                        "credentials.json live DITOLAK server (HTTP {}) — snapshot \"{}\" TIDAK disegarkan darinya (jaga snapshot sehat).",
                                        st, active_name
                                    ));
                                }
                            }
                        }
                    }
                }
                if live_healthy {
                    match store::sync_snapshot_with_live(&active_name, &live_raw) {
                        Ok(_) => log_info_quiet(&format!(
                            "Snapshot \"{}\" disegarkan dari credentials.json (token diputar aplikasi).",
                            active_name
                        )),
                        Err(e) => log_warn(&format!("Gagal menyegarkan snapshot \"{}\": {}", active_name, e.msg)),
                    }
                }
            }
        }
    }
    Ok(Some(store::backup_live()?))
}

/// Persiapan paralel saat Opsi 1 (tutup-buka ZCode) sedang menerbitkan token
/// baru ke server: sinkronkan/backup kredensial live lalu tutup ZCode secara
/// bersamaan sehingga ketika token baru siap, ZCode sudah selesai ditutup dan
/// tinggal dinyalakan kembali.
pub async fn prepare_restart_switch(target: &str) {
    if !is_zcode_running() || is_inside_zcode() {
        return;
    }
    let backup = sync_and_backup_live_before_switch(target).await.ok().flatten();
    let log_snapshot = snapshot_log_sizes();
    set_restarting(true);
    close_zcode_fully().await;
    *PRE_CLOSED_RESTART.lock().unwrap() = Some(PreClosedRestart {
        target: target.to_string(),
        backup,
        log_snapshot,
    });
}

pub async fn perform_switch(target: &str, mode: SwitchMode, manual: bool) -> store::AResult<bool> {
    let pre_closed = PRE_CLOSED_RESTART
        .lock()
        .unwrap()
        .take()
        .filter(|p| p.target == target && mode == SwitchMode::Restart);
    let acc = match store::load_account(target) {
        Ok(a) => a,
        Err(e) => {
            if pre_closed.is_some() {
                set_restarting(false);
            }
            return Err(e);
        }
    };
    // Validasi nyata sebelum menimpa: SEMUA nilai enkripsi snapshot harus bisa
    // dibaca dengan kunci PC ini.
    let (ok, _bad) = crate::crypt::verify_snapshot_local(&acc.cred_obj);
    if !ok {
        if pre_closed.is_some() {
            set_restarting(false);
        }
        return Err(store::AppError::new(format!(
            "Snapshot \"{}\" dibuat di PC/user lain (tidak bisa didekrip di sini). Pindahkan lewat Export di PC lama -> Import di PC ini.",
            target
        )));
    }
    let cred_path = std::path::PathBuf::from(&cfg::cfg().credentials_path);
    let backup = if let Some(ref pre) = pre_closed {
        pre.backup.clone()
    } else if cred_path.exists() {
        if mode == SwitchMode::Hot && !manual {
            // Jalur rotasi otomatis 0ms: jangan blokir penulisan credentials.json
            // dengan panggilan jaringan ke akun lama; cukup backup lokal seketika.
            store::backup_live().ok()
        } else {
            sync_and_backup_live_before_switch(target).await?
        }
    } else {
        log_info_quiet("credentials.json belum ada (PC/laptop baru) -- dibuat baru dari snapshot akun.");
        None
    };
    // tulisan pertama (ZCode mungkin masih hidup; ditulis ulang lagi setelah mati)
    write_switch_files(&acc);
    stamp_switch_state(target, manual);
    log_info_quiet(&format!(
        "Akun aktif diganti -> \"{}\"{}",
        target,
        match &backup {
            Some(b) => format!(" (backup: {})", b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
            None => String::from(" (file baru)"),
        }
    ));

    if mode == SwitchMode::WriteOnly {
        return Ok(false);
    }

    // Jalur ganti-langsung: aktif di aplikasi berjalan tanpa tutup-buka.
    if mode == SwitchMode::Hot {
        return hot_activate(&acc, manual).await;
    }

    // Terminal berada DI DALAM ZCode: bunuh ZCode dari sini = bunuh diri +
    // terminal induk. Delegasikan ke helper terpisah yang sudah lepas dari
    // pohon proses ZCode.
    if is_zcode_running() && is_inside_zcode() {
        spawn_switch_restart_helper(target);
        log_info_quiet("Terminal di dalam ZCode -- helper terpisah akan menutup-buka ZCode dengan akun baru.");
        return Ok(true);
    }

    if let Some(pre) = pre_closed {
        if is_zcode_running() {
            close_zcode_fully().await;
        }
        write_switch_files(&acc);
        let up = start_zcode_verified().await;
        set_restarting(false);
        if up {
            if manual {
                report_switch_verdict(&acc, pre.log_snapshot).await;
            }
            spawn_segarkan_kuota_setelah_nyala(manual);
        }
        return Ok(up);
    }

    let log_snapshot = if manual { Some(snapshot_log_sizes()) } else { None };

    if is_zcode_running() {
        set_restarting(true);
        // TUTUP DULU, baru tulis: bila credentials ditulis saat app masih
        // hidup, app bisa menimpanya balik saat/karena berjalan dan akun baru
        // tidak pernah terbaca saat menyalak.
        close_zcode_fully().await;
        write_switch_files(&acc);
        start_zcode_verified().await;
        set_restarting(false);
        if let Some(snap) = log_snapshot {
            report_switch_verdict(&acc, snap).await;
        }
        // buang cache kuota renderer (localStorage akun lama) di latar supaya
        // tidak menahan kembalinya terminal menu
        spawn_segarkan_kuota_setelah_nyala(manual);
        return Ok(true);
    }
    // aplikasi sedang mati -> langsung nyalakan dengan akun baru
    log_info_quiet("ZCode tidak sedang berjalan -- menyalakan dengan akun baru ...");
    let up = start_and_wait_zcode().await;
    if up {
        log_info_quiet("ZCode menyala dengan akun baru.");
    } else {
        log_error("ZCode gagal menyala otomatis -- silakan buka manual. Credentials akun baru sudah aktif di file.");
    }
    if up {
        if manual {
            report_switch_verdict(&acc, log_snapshot.unwrap_or_default()).await;
        }
        spawn_segarkan_kuota_setelah_nyala(manual);
    }
    Ok(up)
}

/// Cetak hasil verifikasi restore sesi ke console + log; pesan pada kondisi
/// gagal langsung menyebut penyebab dan solusinya (tidak ada lagi tombol
/// "Connect" tanpa penjelasan).
fn print_switch_verdict(acc: &store::Account, verdict: Result<String, String>) {
    if cfg::data_home_diverges() {
        outln(&format!(
            "[i] Lokasi data aplikasi mengikuti env ({}) — berbeda dari home OS; file ditulis ke sana sesuai perilaku aplikasi.",
            cfg::zcode_data_home()
        ));
    }
    match verdict {
        Ok(loaded) if loaded == acc.name => {
            outln(&format!("    [OK] ZCode memuat akun ( {} )", acc.name));
        }
        Ok(other_id) => {
            outln(&format!(
                "[OK] ZCode memuat sesi zai (user {}). Bila UI masih Connect, jalankan: zr diag",
                other_id
            ));
        }
        Err(reason) => {
            outln(&format!("[!] ZCode belum menerima sesi akun \"{}\" — UI bisa menampilkan Connect.", acc.name));
            outln(&format!("    Penyebab: {}", reason));
        }
    }
}

async fn report_switch_verdict(acc: &store::Account, snapshot: Vec<(PathBuf, u64)>) {
    print_switch_verdict(acc, verify_switch_startup(acc, &snapshot).await);
}

// ---------- daemon ----------

static LAST_SWITCH_AT: Mutex<i64> = Mutex::new(0);
static LAST_RECOVERY_SWEEP_AT: Mutex<i64> = Mutex::new(0);

/// PEMULIHAN SESI OTOMATIS (daemon) — akun yang token business-nya ditolak
/// server (401/403) dipulihkan lewat token sesi chat tersimpan (meta akun),
/// tanpa browser dan tanpa captcha. Latar belakang: token business HS512
/// tidak ber-exp, tetapi server kadang mencabutnya; sebelumnya satu-satunya
/// jalan adalah login ulang manual (menu [2] + captcha). Akun yang sedang
/// AKTIF tidak dipulihkan di sini — pemulihan menimpa credentials.json milik
/// aplikasi yang sedang berjalan; biarkan pemilihan akun normal yang bekerja,
/// sweep berikutnya akan menyembuhkannya begitu tidak lagi aktif.
/// Interval jeda diberi default 30 menit agar hemat (cek kesehatan = 1
/// request balance per akun, pemulihan hanya untuk yang benar-benar mati).
pub async fn recovery_sweep(force: bool) {
    use crate::flows::{self, RefreshOutcome};
    if !cfg::cfg().auto_recovery && !force {
        return;
    }
    let names = store::list_account_names();
    if names.is_empty() {
        return;
    }
    let active = store::detect_active_account().map(|(n, _)| n);
    let mut recovered = 0usize;
    let mut skipped = 0usize;
    for n in &names {
        if active.as_deref() == Some(n.as_str()) {
            continue; // jangan sentuh akun yang sedang dipakai aplikasi
        }
        let Ok(acc) = store::load_account(n) else { continue };
        let jwt = crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
        if jwt.is_empty() {
            continue; // snapshot tanpa zcode JWT — bukan kandidat pemulihan
        }
        let (status, _) = crate::net::fetch_account_balance_ex(&jwt).await;
        if status != 401 && status != 403 {
            continue; // sehat / jaringan bermasalah — tidak ada yang perlu dilakukan
        }
        log_warn(&format!(
            "Token akun \"{}\" ditolak server (HTTP {}) — mencoba pemulihan otomatis tanpa browser ...",
            n, status
        ));
        match flows::refresh_account_session(n).await {
            Ok(RefreshOutcome::Refreshed) => {
                log_info_quiet(&format!(
                    "PEMULIHAN: sesi \"{}\" dipulihkan otomatis — snapshot diperbarui, akun siap dipakai lagi.",
                    n
                ));
                recovered += 1;
            }
            Ok(RefreshOutcome::Healthy) => {}
            Err(e) => {
                skipped += 1;
                log_warn(&format!("Pemulihan \"{}\" gagal: {}", n, e));
            }
        }
    }
    if recovered > 0 || skipped > 0 {
        log_info(&format!(
            "Sapuan pemulihan selesai: {} akun dipulihkan, {} tidak bisa (login ulang manual: menu [2]).",
            recovered, skipped
        ));
    }
}

pub async fn daemon_iteration(dry_run: bool) {
    use crate::taillog;
    let names = store::list_account_names();
    if names.is_empty() {
        log_warn("Belum ada akun tersimpan Ã¢â‚¬â€ jalankan \"zr capture <nama>\" dulu. Daemon tetap hidup.");
        return;
    }
    let lines = taillog::read_log_appends();
    taillog::scan_for_balance(&lines);

    // 0) Kuota akun aktif diambil LANGSUNG dari API billing/balance Ã¢â‚¬â€ endpoint
    //    yang sama dengan aplikasi resmi (temuan REA: aplikasi fetch on-demand
    //    dengan cache 1 detik, bukan push realtime). Polling langsung membuat
    //    pemantauan independen dari kapan aplikasi kebetulan menulis log.
    let active = store::detect_active_account();

    // 1) Reaktif: ada kegagalan model di log?
    let mut fail_reason: Option<String> = None;
    for line in &lines {
        if let Some(why) = taillog::is_fail_line(line) {
            fail_reason = Some(why);
            break;
        }
    }
    // abaikan kegagalan yang muncul sebelum jeda antar-switch terakhir
    let mut st = store::load_state();
    let active_name = match &active {
        Some((n, _)) => Some(n.clone()),
        None => {
            let cur = st.get("currentAccount").and_then(|v| v.as_str()).map(|s| s.to_string());
            match cur {
                Some(c) if names.contains(&c) => Some(c),
                _ => None,
            }
        }
    };

    let now = logging::now_ms();
    let cooldown_over = now - *LAST_SWITCH_AT.lock().unwrap() >= (cfg::cfg().min_switch_interval_sec * 1000.0) as i64;

    // Masa jaga pilihan MANUAL user (menu [1] / "zr switch" / import --switch):
    // sinyal kuota rendah pada akun yang BARU dipilih user tidak boleh langsung
    // memicu penggantian balik oleh daemon.
    let manual_hold_left = st
        .get("manualHoldUntil")
        .and_then(|v| v.as_str())
        .and_then(store::parse_iso_ms)
        .map(|t| t - now)
        .unwrap_or(0);
    if manual_hold_left > 0 {
        let hb_ms = (cfg::cfg().heartbeat_every_min * 60.0 * 1000.0) as i64;
        let hb_due = st
            .get("lastHeartbeatAt")
            .and_then(|v| v.as_str())
            .and_then(store::parse_iso_ms)
            .map_or(true, |t| now - t >= hb_ms);
        if hb_due {
            log_info(&format!(
                "OK pilihan manual dijaga ({} mnt lagi) -- auto-ganti ditunda ...",
                (manual_hold_left + 59_999) / 60_000
            ));
            store::state_obj_mut(&mut st).insert(
                String::from("lastHeartbeatAt"),
                serde_json::Value::String(logging::ts()),
            );
            store::save_state(&st);
        }
        return;
    }

    // polling API kuota aktif (endpoint resmi billing/balance, JWT akun aktif)
    if let Some((active_name, _)) = &active {
        if let Ok(acc) = store::load_account(active_name) {
            let jwt = crate::net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            // deviceMid akun aktif — jangan mid fallback PC: freebie tawaran
            // plan di-provision per deviceMid pada panggilan balance pertama
            let mid = crate::device::ensure_for_account(active_name, &acc.meta).device_mid;
            let (bal_status, bal) = crate::net::fetch_account_balance_with_mid(&jwt, &mid).await;
            if bal_status == 200 {
                if let Some(b) = bal {
                    crate::taillog::set_last_balance(Some(b));
                }
            }
        }
    }

    // simpan kuota terakhir ke meta akun aktif
    if let (Some(active_name), Some(lb)) = (active_name.clone(), taillog::last_balance()) {
        let _ = (|| -> Option<()> {
            let mp = store::account_dir(&active_name).join("meta.json");
            let m: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&std::fs::read_to_string(mp).ok()?).ok()?;
            let same_percent = match (m.get("lastPercent"), lb.percent) {
                (Some(Value::Null), None) => true, // null === null di JS
                (Some(Value::Number(a)), Some(b)) => a.as_f64() == Some(b),
                _ => false,
            };
            let lb_at_iso = chrono::DateTime::from_timestamp_millis(lb.at)
                .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .unwrap_or_default();
            let same_at = m.get("lastBalanceAt").and_then(|v| v.as_str()) == Some(lb_at_iso.as_str());
            if !same_percent || !same_at {
                let patch = taillog::meta_patch_balance(&m, &lb);
                store::save_account_meta(&active_name, &patch);
            }
            Some(())
        })();
    }

    // 1.5) PEMULIHAN SESI OTOMATIS: akun non-aktif yang token-nya ditolak
    // server dipulihkan lewat token sesi chat tersimpan — tanpa browser.
    // Interval 30 menit (cek = 1 request per akun, pemulihan hanya yang mati).
    {
        const SWEEP_INTERVAL_MS: i64 = 30 * 60 * 1000;
        let last = *LAST_RECOVERY_SWEEP_AT.lock().unwrap();
        let cooldown_ok = now - last >= SWEEP_INTERVAL_MS;
        let first_run = last == 0;
        if cooldown_ok && (names.len() > 1 || first_run) {
            *LAST_RECOVERY_SWEEP_AT.lock().unwrap() = now;
            recovery_sweep(false).await;
        }
    }

    // 2) Proaktif: ada model yang kuotanya < ambang (dan data segar)?
    let mut switch_reason: Option<String> = None;
    let balance_fresh = taillog::last_balance()
        .map(|lb| now - lb.at <= (cfg::cfg().balance_max_age_min * 60.0 * 1000.0) as i64)
        .unwrap_or(false);
    if balance_fresh {
        if let Some(lb) = taillog::last_balance() {
            if let Some(low) = lb
                .models
                .iter()
                .find(|m| m.percent.map_or(false, |p| p < cfg::cfg().switch_threshold_percent))
            {
                switch_reason = Some(format!(
                    "kuota model {} tinggal {:.0}% < ambang {}%",
                    low.name,
                    low.percent.unwrap_or(0.0),
                    cfg::cfg().switch_threshold_percent
                ));
            }
        }
    }
    if switch_reason.is_none() {
        if let Some(fr) = &fail_reason {
            switch_reason = Some(format!("terdeteksi kegagalan di log ZCode ({})", fr));
        }
    }

    let heartbeat_due = |st: &serde_json::Value| -> bool {
        let hb_ms = (cfg::cfg().heartbeat_every_min * 60.0 * 1000.0) as i64;
        match st.get("lastHeartbeatAt").and_then(|v| v.as_str()).and_then(store::parse_iso_ms) {
            Some(t) => now - t >= hb_ms,
            None => true,
        }
    };

    let Some(switch_reason) = switch_reason else {
        if heartbeat_due(&st) {
            let b = taillog::balance_summary();
            let mut detail = String::new();
            if let Some(bs) = &b {
                let mut models: Vec<&taillog::ModelPct> =
                    bs.balance.models.iter().filter(|m| m.percent.is_some()).collect();
                models.sort_by(|a, c| a.percent.partial_cmp(&c.percent).unwrap_or(std::cmp::Ordering::Equal));
                if let Some(worst) = models.first() {
                    detail = format!(", terendah: {} {}", worst.name, taillog::fmt_percent(worst.percent));
                }
            }
            log_info(&format!(
                "OK akun=\"{}\" kuota={}{}{} -- menunggu ...",
                active_name.as_deref().unwrap_or("?"),
                b.as_ref().map_or(String::from("?"), |bs| taillog::fmt_percent(bs.balance.percent)),
                b.as_ref().map_or(String::new(), |bs| format!(" (data {} mnt)", bs.age_min)),
                detail
            ));
            store::state_obj_mut(&mut st).insert(
                String::from("lastHeartbeatAt"),
                serde_json::Value::String(logging::ts()),
            );
            store::save_state(&st);
        }
        return;
    };

    if !cooldown_over {
        log_info(&format!("Ada sinyal ganti ({}) tapi masih dalam jeda antar-pergantian.", switch_reason));
        return;
    }

    // pilih akun sehat: kuota tertinggi berdasarkan meta.lastPercent.
    // Kandidat terbaik DIVALIDASI ke server: token yang ditolak membuat
    // ZCode menyala dalam kondisi Connect (turn mati) — skip ke kandidat
    // berikutnya, dan tandai perlunya pemulihan lewat sweep.
    let mut chosen: Option<(String, Option<f64>)> = None;
    let mut ada_yang_ditolak = false;
    let mut scored: Vec<(String, Option<f64>)> = Vec::new();
    for n in &names {
        if Some(n) == active_name.as_ref() {
            continue;
        }
        let pct = store::load_account(n)
            .ok()
            .and_then(|a| a.meta.get("lastPercent").and_then(|v| v.as_f64()));
        scored.push((n.clone(), pct));
    }
    scored.sort_by(|a, b| {
        let ka = a.1.unwrap_or(-1.0);
        let kb = b.1.unwrap_or(-1.0);
        kb.partial_cmp(&ka).unwrap_or(std::cmp::Ordering::Equal)
    });
    // uji kandidat berurutan sampai ketemu yang tokennya diterima server
    for cand in scored {
        let jwt_ok = store::load_account(&cand.0)
            .ok()
            .map(|a| crate::net::decrypt_field(&a.cred_obj, "zcodejwttoken"))
            .filter(|t| !t.is_empty());
        let Some(jwt) = jwt_ok else { continue };
        let (st, _) = crate::net::fetch_account_balance_ex(&jwt).await;
        match st {
            200 => {
                chosen = Some(cand);
                break;
            }
            401 | 403 => {
                log_warn(&format!(
                    "Kandidat \"{}\" token-nya ditolak server (HTTP {}) — dilewati (akan coba dipulihkan otomatis).",
                    cand.0, st
                ));
                ada_yang_ditolak = true;
                continue;
            }
            _ => {
                // gangguan jaringan: jangan salahkan token — pakai kandidat ini
                // (perilaku lama) karena cek tidak konklusif
                chosen = Some(cand);
                break;
            }
        }
    }
    if ada_yang_ditolak {
        // pulihkan yang ditolak sekarang juga (bukan menunggu interval) supaya
        // rotasi berikutnya punya kandidat sehat kembali
        *LAST_RECOVERY_SWEEP_AT.lock().unwrap() = now;
        recovery_sweep(false).await;
    }
    let Some((best_name, best_pct)) = chosen else {
        if heartbeat_due(&st) {
            log_warn(&format!(
                "Sinyal ganti ada ({}) tapi tidak ada akun lain tersimpan. Tambahkan akun: zr capture <nama>",
                switch_reason
            ));
            store::state_obj_mut(&mut st).insert(
                String::from("lastHeartbeatAt"),
                serde_json::Value::String(logging::ts()),
            );
            store::save_state(&st);
        }
        return;
    };

    // bila sinyal hanya proaktif dan kandidat terbaik juga diduga kosong, tetap pindah (round-robin)
    log_warn(&format!(
        "PENGANTIAN: {} -> pindah ke \"{}\"{}",
        switch_reason,
        best_name,
        best_pct.map_or(String::new(), |p| format!(" (token terbanyak {:.0}%)", p))
    ));
    if dry_run {
        log_info("[dry-run] tidak ada perubahan.");
        *LAST_SWITCH_AT.lock().unwrap() = now;
        return;
    }
    let switch_mode = if cfg::cfg().restart_on_switch {
        SwitchMode::Restart
    } else {
        SwitchMode::Hot
    };
    match perform_switch(&best_name, switch_mode, false).await {
        Ok(_) => {
            *LAST_SWITCH_AT.lock().unwrap() = logging::now_ms();
            // reset cache kuota karena akun berubah
            crate::taillog::set_last_balance(None);
            store::state_obj_mut(&mut st).insert(
                String::from("lastHeartbeatAt"),
                serde_json::Value::String(logging::ts()),
            );
            store::save_state(&st);
        }
        Err(e) => {
            log_error(&format!("Gagal ganti akun: {}", e.msg));
        }
    }
}

pub async fn cmd_daemon(args: &[String]) {
    let dry_run = args.iter().any(|a| a == "--dry-run");
    write_pid();
    daemon_registry_tulis();
    daemon_registry_peringatkan();
    start_keep_alive();
    let c = cfg::cfg();
    log_info(&format!(
        "Daemon mulai{} -- interval {}s, ambang {}%, restartZCode={}, penjagaZCodeHidup={}",
        if dry_run { " [DRY-RUN]" } else { "" },
        fmt_num(c.check_interval_sec),
        fmt_num(c.switch_threshold_percent),
        c.restart_on_switch,
        c.keep_zcode_open,
    ));
    crate::taillog::seed_balance_from_logs();
    let interval = c.check_interval_sec;
    loop {
        daemon_iteration(dry_run).await;
        sleep_ms((interval * 1000.0) as u64).await;
    }
}

// JS: `interval ${CFG.checkIntervalSec}s` Ã¢â‚¬â€ angka tampil apa adanya (30 bukan 30.0)
pub fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{}", v)
    }
}

pub async fn cmd_start() {
    logging::ensure_dirs();
    if cfg::pid_path().exists() {
        if let Ok(txt) = std::fs::read_to_string(cfg::pid_path()) {
            if let Ok(old) = txt.trim().parse::<u32>() {
                if old != 0 && pid_alive(old) {
                    logging::outln(&format!("[i] Daemon sudah berjalan (PID {}). Hentikan dengan \"zr stop\".", old));
                    return;
                }
            }
        }
    }
    // jalankan diri sendiri sebagai daemon di background
    let self_exe = cfg::exe_path();
    daemon_registry_peringatkan();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        let _ = Command::new(&self_exe)
            .arg("daemon")
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new(&self_exe);
        c.arg("daemon")
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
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
        let _ = c.spawn();
    }
    // tunggu daemon menulis PID (poll singkat, siap begitu file muncul)
    for _ in 0..24 {
        if cfg::pid_path().exists() {
            break;
        }
        sleep_ms(250).await;
    }
    if cfg::pid_path().exists() {
        let pid = std::fs::read_to_string(cfg::pid_path()).unwrap_or_default().trim().to_string();
        logging::outln(&format!("[OK] Daemon berjalan di background (PID {}).", pid));
        logging::outln(&format!("     Log: {}", cfg::logs_dir().display()));
        logging::outln("     Hentikan dengan: zr stop");
    } else {
        logging::outln("[?] Daemon belum menulis PID Ã¢â‚¬â€ jalankan \"zr daemon\" langsung untuk melihat error.");
    }
}

pub async fn cmd_stop() {
    if !cfg::pid_path().exists() {
        logging::outln("[i] Daemon tidak sedang berjalan.");
        return;
    }
    let pid: u32 = std::fs::read_to_string(cfg::pid_path())
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or(0);
    if pid == 0 || !pid_alive(pid) {
        let _ = std::fs::remove_file(cfg::pid_path());
        logging::outln("[i] Daemon tidak sedang berjalan.");
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string(), "/T"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(unix)]
    {
        unsafe {
            // Daemon dimulai dengan setsid() sehingga ia memimpin process group-nya sendiri
            let _ = libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
            let _ = libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        for _ in 0..10 {
            if !pid_alive(pid) {
                break;
            }
            sleep_ms(50).await;
        }
        if pid_alive(pid) {
            unsafe {
                let _ = libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
    #[cfg(all(not(windows), not(unix)))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
    let _ = std::fs::remove_file(cfg::pid_path());
    daemon_registry_hapus();
    logging::outln(&format!("[OK] Daemon (PID {}) dihentikan.", pid));
    daemon_registry_peringatkan();
}
