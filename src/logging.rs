// logging.rs — port bagian Logging dari zcode-rotator.js
//
// Semua keluaran tool diberi margin kiri 2 spasi supaya tidak dempet ke tepi
// jendela console; baris yang sudah menjorok sendiri dibiarkan apa adanya
// (replika persis wrapper console.log/console.error versi Node).
use crate::cfg;
use chrono::{SecondsFormat, Utc};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub static GUI_MODE: AtomicBool = AtomicBool::new(false);

pub fn is_gui_mode() -> bool {
    GUI_MODE.load(Ordering::Relaxed)
}

pub fn set_gui_mode(on: bool) {
    GUI_MODE.store(on, Ordering::SeqCst);
}

type UiOutHook = Arc<dyn Fn(&str) + Send + Sync>;
type UiPromptHook = Arc<dyn Fn(&str) -> String + Send + Sync>;

fn ui_out_slot() -> &'static Mutex<Option<UiOutHook>> {
    static S: OnceLock<Mutex<Option<UiOutHook>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn ui_prompt_slot() -> &'static Mutex<Option<UiPromptHook>> {
    static S: OnceLock<Mutex<Option<UiPromptHook>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

pub fn set_ui_output_hook(hook: Option<UiOutHook>) {
    *ui_out_slot().lock().unwrap() = hook;
}

pub fn set_ui_prompt_hook(hook: Option<UiPromptHook>) {
    *ui_prompt_slot().lock().unwrap() = hook;
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                while let Some(nc) = chars.next() {
                    if nc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn emit_ui_output(s: &str) {
    let hook = ui_out_slot().lock().unwrap().clone();
    if let Some(h) = hook {
        let clean = strip_ansi(s);
        for line in clean.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                h(trimmed);
            }
        }
    }
}

pub fn ts() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn today_utc() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn indent_lines(s: &str) -> String {
    s.split('\n')
        .map(|l| {
            let starts_nonws = l.chars().next().map_or(false, |c| !c.is_whitespace());
            if starts_nonws {
                format!("  {}", l)
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn outln(s: &str) {
    if is_gui_mode() {
        emit_ui_output(s);
    } else {
        println!("{}", indent_lines(s));
    }
}

pub fn errln(s: &str) {
    if is_gui_mode() {
        emit_ui_output(s);
    } else {
        eprintln!("{}", indent_lines(s));
    }
}

pub fn out_raw(s: &str) {
    if is_gui_mode() {
        emit_ui_output(s);
        return;
    }
    use std::io::Write;
    let so = std::io::stdout();
    let mut l = so.lock();
    let _ = l.write_all(s.as_bytes());
    let _ = l.flush();
}

// kode keluar akhir proses (process.exitCode versi JS)
pub static EXIT_CODE: AtomicI32 = AtomicI32::new(0);
pub fn set_exit_code(c: i32) {
    EXIT_CODE.store(c, Ordering::SeqCst);
}

// EOF stdin sudah terjadi (stdinEnded versi JS)
pub static STDIN_EOF: AtomicBool = AtomicBool::new(false);

pub fn ensure_dirs() {
    for d in [cfg::store_dir(), cfg::accounts_dir(), cfg::backups_dir(), cfg::logs_dir()] {
        let _ = std::fs::create_dir_all(d);
    }
}

fn log_file_path() -> std::path::PathBuf {
    cfg::logs_dir().join(format!("rotator-{}.log", today_utc()))
}

pub fn log_line(level: &str, msg: &str, silent: bool) {
    let line = format!("[{}] [{}] {}", ts(), level, msg);
    if !silent {
        outln(&line);
    }
    ensure_dirs();
    let p = log_file_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write;
        let _ = f.write_all(format!("{}\n", line).as_bytes());
    }
}

pub fn log_info(m: &str) {
    log_line("INFO", m, false);
}
// WARN/ERROR sunyi: hanya tercatat ke file log harian, layar tetap bersih.
// Lihat isi catatannya di data\logs\rotator-<tanggal>.log (di samping zr.exe).
pub fn log_warn(m: &str) {
    log_line("WARN", m, true);
}
pub fn log_error(m: &str) {
    log_line("ERROR", m, true);
}
// INFO sunyi: tetap tercatat ke file log, tidak tampil di layar
pub fn log_info_quiet(m: &str) {
    log_line("INFO", m, true);
}

static STEP_SEQ: AtomicUsize = AtomicUsize::new(0);

// Breadcrumb diagnostik: jejak tiap langkah alur login ke file log (tanpa layar).
pub fn log_step(tag: &str, detail: &str) {
    let seq = STEP_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let uptime = crate::start_instant_secs();
    log_line(
        "STEP",
        &format!("#{} [{}]{} (pid={} uptime={}s)", seq, tag, if detail.is_empty() { String::new() } else { format!(" {}", detail) }, std::process::id(), uptime),
        true,
    );
}

pub fn append_exit_line(code: i32) {
    let seq = STEP_SEQ.load(Ordering::SeqCst);
    let p = log_file_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write;
        let _ = f.write_all(format!("[{}] [STEP] EXIT pid={} code={} seq={}\n", ts(), std::process::id(), code, seq).as_bytes());
    }
}

// prompt interaktif (readline versi JS): pertanyaan dicetak mentah (tanpa
// margin), EOF/koneksi stdin habis -> jawaban kosong & flag EOF terpasang.
// Dalam mode GUI desktop, dialihkan ke dialog Slint via UI_PROMPT_HOOK.
pub fn prompt(q: &str) -> String {
    if is_gui_mode() {
        let hook = ui_prompt_slot().lock().unwrap().clone();
        if let Some(h) = hook {
            return h(q);
        }
        return String::new();
    }
    use std::io::BufRead;
    if STDIN_EOF.load(Ordering::SeqCst) {
        return String::new();
    }
    print!("{}", q);
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let mut buf = String::new();
    let res = std::io::stdin().lock().read_line(&mut buf);
    match res {
        Ok(0) => {
            STDIN_EOF.store(true, Ordering::SeqCst);
            String::new()
        }
        Ok(_) => buf.trim_end_matches(['\r', '\n']).to_string(),
        Err(_) => {
            STDIN_EOF.store(true, Ordering::SeqCst);
            String::new()
        }
    }
}

// Jawaban y/n; EOF/jawaban kosong hanya dianggap "ya" bila stdin interaktif (TTY)
// atau mode GUI aktif.
pub fn yes_no(ans: &str, default_yes: bool) -> bool {
    use std::io::IsTerminal;
    let a = ans.trim().to_lowercase();
    if a.is_empty() {
        return (is_gui_mode() || std::io::stdin().is_terminal()) && default_yes;
    }
    a.starts_with('y')
}

// ---------- globals lintas modul ----------

// lastBalance: Mutex<Option<Balance>> — didefinisikan di taillog
// status restart (flag _restarting versi JS)
pub static RESTARTING: Mutex<bool> = Mutex::new(false);
// proxy aktif untuk pembuatan akun
pub static ACTIVE_PROXY: Mutex<String> = Mutex::new(String::new());

pub fn set_active_proxy(p: &str) {
    let mut g = ACTIVE_PROXY.lock().unwrap();
    // proxy ber-auth dijembatani relay lokal (Chrome tidak mendukung user:pass)
    *g = crate::net::proxy_for_use(p);
}
pub fn get_active_proxy() -> String {
    ACTIVE_PROXY.lock().unwrap().clone()
}

// path untuk file lokal sementara (dipakai profile browser login/klaim)
pub fn tmp_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}
