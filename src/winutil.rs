// winutil.rs â€” utilitas khusus Windows: ikon console (port set-icon.cs),
// shortcut Desktop ber-logo + flag admin (port make-shortcut.ps1), elevasi UAC
// + relaunch console klasik (port ROTATOR.bat), PID induk, handler Ctrl+C.
#![allow(clippy::too_many_arguments)]

use crate::cfg;
use crate::logging;
use std::path::PathBuf;

#[cfg(windows)]
fn encode_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------- console: VT/ANSI (tampilan realtime menu) ----------

/// Aktifkan pemrosesan ANSI/VT di stdout console (Windows 10+). False bila
/// stdout di-pipe atau console terlalu tua â€” pemanggil wajib punya fallback.
#[cfg(windows)]
pub fn enable_vt_stdout() -> bool {
    use windows::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) else { return false };
        let mut mode = CONSOLE_MODE(0);
        if GetConsoleMode(h, &mut mode).is_err() {
            return false;
        }
        SetConsoleMode(h, CONSOLE_MODE(mode.0 | ENABLE_VIRTUAL_TERMINAL_PROCESSING.0)).is_ok()
    }
}

#[cfg(not(windows))]
pub fn enable_vt_stdout() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal() && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true)
}

/// Tinggi jendela console yang terlihat (baris) â€” untuk menengahkan menu
/// secara vertikal. Gagal / bukan console = 30 (ukuran default menu).
#[cfg(windows)]
pub fn console_rows() -> usize {
    use windows::Win32::System::Console::{
        GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) else { return 30 };
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        if GetConsoleScreenBufferInfo(h, &mut info).is_err() {
            return 30;
        }
        (info.srWindow.Bottom - info.srWindow.Top + 1) as usize
    }
}

#[cfg(unix)]
pub fn console_rows() -> usize {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_row > 0 {
            return ws.ws_row as usize;
        }
    }
    30
}

#[cfg(all(not(windows), not(unix)))]
pub fn console_rows() -> usize {
    30
}

/// Pasukkan jendela console menu ke ukuran nyaman (kolom x baris) â€” dipanggil
/// saat menu dibuka supaya jendela tidak melebar berlebihan. No-op bila
/// stdout bukan console (ter-pipe) atau ukurannya sudah pas. Tinggi buffer
/// dipertahankan agar riwayat gulir tetap ada; lebar buffer dibuat sama
/// dengan lebar jendela supaya tidak ada scroll horizontal.
#[cfg(windows)]
pub fn set_menu_console_size(cols: i16, rows: i16) {
    use windows::Win32::System::Console::{
        GetConsoleScreenBufferInfo, GetStdHandle, SetConsoleScreenBufferSize,
        SetConsoleWindowInfo, CONSOLE_SCREEN_BUFFER_INFO, COORD, SMALL_RECT, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) else { return };
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        if GetConsoleScreenBufferInfo(h, &mut info).is_err() {
            return; // bukan console (dipipe) â€” jangan sentuh apa pun
        }
        let win_w = info.srWindow.Right - info.srWindow.Left + 1;
        let win_h = info.srWindow.Bottom - info.srWindow.Top + 1;
        if win_w == cols && win_h == rows {
            return; // sudah pas
        }
        // jendela target wajib muat di dalam buffer: perluas buffer dulu bila perlu
        let buf_w = info.dwSize.X.max(cols);
        let buf_h = info.dwSize.Y.max(rows);
        if buf_w != info.dwSize.X || buf_h != info.dwSize.Y {
            let _ = SetConsoleScreenBufferSize(h, COORD { X: buf_w, Y: buf_h });
        }
        let rect = SMALL_RECT { Left: 0, Top: 0, Right: cols - 1, Bottom: rows - 1 };
        if SetConsoleWindowInfo(h, true, &rect).is_ok() {
            // lebar buffer = lebar jendela (tanpa scroll horizontal); tinggi
            // buffer lama dipertahankan untuk riwayat gulir
            let _ = SetConsoleScreenBufferSize(h, COORD { X: cols, Y: buf_h });
        }
    }
}

#[cfg(not(windows))]
pub fn set_menu_console_size(_cols: i16, _rows: i16) {}

/// Ada TOMBOL sungguhan menunggu di buffer input? â€” event mouse, fokus
/// jendela, dan resize DIABAIKAN (dulu: klik/menyentuh jendela saja membuat
/// pantauan langsung berhenti sehingga daftar tampak "menghilang").
/// Rekaman non-key dikonsumsi lewat (buffer tidak menumpuk); key-down
/// dikonsumsi juga â€” pemanggil memang berhenti memantau saat ini benar.
#[cfg(windows)]
pub fn console_key_pressed() -> bool {
    use windows::Win32::System::Console::{
        GetStdHandle, INPUT_RECORD, ReadConsoleInputW, STD_INPUT_HANDLE,
    };
    // EventType KEY_EVENT = 0x0010 (dokumentasi console Windows)
    const KEY_EVENT_TYPE: u16 = 0x0010;
    // HANYA tombol sengaja yang menghentikan pantauan: Enter / Esc / q.
    // Shift, Ctrl, Alt, Windows-key, panah, F-key, IME, dan sisa-tik event
    // lain dikonsumsi diam-diam â€” dulu semua key-down menghitung sehingga
    // pantauan berhenti sendiri setelah beberapa detik.
    const VK_RETURN: u16 = 0x0D;
    const VK_ESCAPE: u16 = 0x1B;
    const VK_Q: u16 = 0x51;
    unsafe {
        let Ok(h) = GetStdHandle(STD_INPUT_HANDLE) else { return false };
        let mut buf = [INPUT_RECORD::default(); 32];
        loop {
            let mut read = 0u32;
            if ReadConsoleInputW(h, &mut buf, &mut read).is_err() || read == 0 {
                return false;
            }
            for rec in &buf[..read as usize] {
                if rec.EventType == KEY_EVENT_TYPE {
                    let k = rec.Event.KeyEvent;
                    // hanya key-down (key-up diabaikan â€” satu tekan = 2 event)
                    if k.bKeyDown.as_bool()
                        && (k.wVirtualKeyCode == VK_RETURN
                            || k.wVirtualKeyCode == VK_ESCAPE
                            || k.wVirtualKeyCode == VK_Q)
                    {
                        return true;
                    }
                }
            }
            if (read as usize) < buf.len() {
                return false;
            }
        }
    }
}

#[cfg(unix)]
fn saved_termios() -> &'static std::sync::Mutex<Option<libc::termios>> {
    static T: std::sync::OnceLock<std::sync::Mutex<Option<libc::termios>>> = std::sync::OnceLock::new();
    T.get_or_init(|| std::sync::Mutex::new(None))
}

/// Pulihkan setelan terminal Unix (canonical + echo) bila sebelumnya diubah
/// untuk mode pantau non-blocking. No-op di Windows atau bila belum diubah.
pub fn restore_console_input() {
    #[cfg(unix)]
    {
        if let Ok(mut guard) = saved_termios().lock() {
            if let Some(orig) = guard.take() {
                unsafe {
                    let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &orig);
                }
            }
        }
    }
}

#[cfg(unix)]
pub fn console_key_pressed() -> bool {
    unsafe {
        if libc::isatty(libc::STDIN_FILENO) == 0 {
            return false;
        }
        let mut hit = false;
        let mut buf = [0u8; 32];
        loop {
            let mut pfd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = libc::poll(&mut pfd, 1, 0);
            if ready <= 0 || (pfd.revents & libc::POLLIN) == 0 {
                break;
            }
            let n = libc::read(libc::STDIN_FILENO, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
            if n <= 0 {
                break;
            }
            let slice = &buf[..n as usize];
            // Hanya Enter / Esc tunggal (bukan escape sequence panah/mouse) / q
            if (slice.len() == 1 && slice[0] == 0x1b)
                || slice.iter().any(|&b| b == b'\r' || b == b'\n' || b == b'q' || b == b'Q')
            {
                hit = true;
            }
            if (n as usize) < buf.len() {
                break;
            }
        }
        hit
    }
}

#[cfg(all(not(windows), not(unix)))]
pub fn console_key_pressed() -> bool {
    false
}

/// Saring input console di sumbernya: hanya keyboard yang masuk antrean â€”
/// event mouse (klik/Quick Edit) dan fokus/resize jendela tidak pernah
/// mencemari deteksi tombol. Quick Edit ikut dimatikan secara sengaja:
/// seleksi teks dengan mouse akan MEMBEKUKAN output console (pause) dan
/// mengganggu mode pantau langsung.
#[cfg(windows)]
pub fn console_input_keys_only() -> bool {
    use windows::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE, ENABLE_EXTENDED_FLAGS,
        ENABLE_MOUSE_INPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_WINDOW_INPUT, STD_INPUT_HANDLE,
    };
    unsafe {
        let Ok(h) = GetStdHandle(STD_INPUT_HANDLE) else { return false };
        let mut mode = CONSOLE_MODE(0);
        if GetConsoleMode(h, &mut mode).is_err() {
            return false;
        }
        SetConsoleMode(
            h,
            CONSOLE_MODE(
                (mode.0 | ENABLE_EXTENDED_FLAGS.0)
                    & !ENABLE_MOUSE_INPUT.0
                    & !ENABLE_WINDOW_INPUT.0
                    & !ENABLE_QUICK_EDIT_MODE.0,
            ),
        )
        .is_ok()
    }
}

#[cfg(unix)]
pub fn console_input_keys_only() -> bool {
    unsafe {
        if libc::isatty(libc::STDIN_FILENO) == 0 {
            return false;
        }
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
            return false;
        }
        if let Ok(mut guard) = saved_termios().lock() {
            if guard.is_none() {
                *guard = Some(t);
            }
        }
        let mut raw = t;
        // Matikan mode kanonikal & echo (ISIG tetap hidup agar Ctrl+C tetap bekerja)
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) == 0
    }
}

#[cfg(all(not(windows), not(unix)))]
pub fn console_input_keys_only() -> bool {
    false
}

/// Buang semua event keyboard yang menunggu di buffer input console
/// (sapu type-ahead sebelum mode pantau, dan setelahnya supaya menu bersih).
#[cfg(windows)]
pub fn flush_console_input() {
    use windows::Win32::System::Console::{FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE};
    unsafe {
        let Ok(h) = GetStdHandle(STD_INPUT_HANDLE) else { return };
        let _ = FlushConsoleInputBuffer(h);
    }
}

#[cfg(unix)]
pub fn flush_console_input() {
    unsafe {
        if libc::isatty(libc::STDIN_FILENO) != 0 {
            let _ = libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
    }
    restore_console_input();
}

#[cfg(all(not(windows), not(unix)))]
pub fn flush_console_input() {}

// ---------- handler Ctrl+C / Ctrl+Break (SIGINT/SIGTERM/SIGBREAK) ----------

pub fn install_ctrl_handler() {
    static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }
    #[cfg(windows)]
    {
        unsafe extern "system" fn handler(ctrl_type: u32) -> windows::Win32::Foundation::BOOL {
            let tag = match ctrl_type {
                0 => "SIGINT",   // CTRL_C_EVENT
                1 => "SIGBREAK", // CTRL_BREAK_EVENT
                _ => return false.into(),
            };
            logging::log_line("STEP", &format!("{} pid={}", tag, std::process::id()), true);
            crate::finish(logging::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst))
        }
        unsafe {
            let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(handler), true);
        }
    }
    #[cfg(unix)]
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigterm = signal(SignalKind::terminate()).ok();
                let tag = tokio::select! {
                    _ = tokio::signal::ctrl_c() => "SIGINT",
                    _ = async {
                        if let Some(ref mut s) = sigterm {
                            s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => "SIGTERM",
                };
                logging::log_line("STEP", &format!("{} pid={}", tag, std::process::id()), true);
                crate::finish(logging::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst));
            });
        }
    }
}

// ---------- console bootstrap (binary GUI-subsystem) ----------
//
// zr.exe ber-subsystem GUI: Windows TIDAK membuat console otomatis saat exe
// dijalankan â€” tidak ada lagi jendela console tanpa ikon yang muncul duluan,
// dan Windows Terminal tidak pernah menjadi host. Menu membuat console
// klasiknya sendiri di sini dengan urutan: alokasikan (tersembunyi) ->
// pasang ikon Z + ukuran -> tampilkan. Bagi perintah CLI yang dijalankan dari
// terminal lama dan ingin piped, tidak ada console baru yang dibuat.
#[cfg(windows)]
/// Matikan "Wrap text output on resize" KHUSUS console berjudul "ZCode Rotator"
/// (HKCU\Console\<judul>\LineWrap=0). Efeknya: mengecilkan jendela TIDAK melipat
/// baris ke bawah â€” lebar buffer dipertahankan dan yang muncul scroll horizontal.
///
/// Catatan: conhost membaca registry SAAT console diciptakan, memakai judul
/// awal console (command line), BUKAN judul yang dipasang belakangan lewat
/// SetConsoleTitleW. Karena itu jalur utama anti-reflow adalah payung global
/// LineWrap=0 selama AllocConsole (lihat bootstrap_console); kunci per-judul
/// ini hanya cadangan.
#[cfg(windows)]
fn disable_wrap_on_resize() {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    if let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Console\ZCode Rotator") {
        let _ = key.set_value("LineWrap", &0u32);
    }
}

/// Nilai global HKCU\Console\LineWrap (None = tidak ada / default).
#[cfg(windows)]
fn global_linenrap_read() -> Option<u32> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let Ok(console) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Console") else {
        return None;
    };
    console.get_value::<u32, _>("LineWrap").ok()
}

#[cfg(windows)]
fn global_linenrap_write(v: Option<u32>) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    if let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey("Console") {
        match v {
            Some(n) => {
                let _ = key.set_value("LineWrap", &n);
            }
            None => {
                let _ = key.delete_value("LineWrap");
            }
        }
    }
}

/// Simpan nilai global LineWrap lalu tulis 0 (tanpa reflow) SEBELUM console
/// baru diciptakan. Kembalikan kode pemulihan untuk env proses anak
/// (ZR_LW_RESTORE) â€” setelan sudah tersalin ke console barunya, jadi nilai
/// global boleh dipulihkan segera setelah proses anak jalan.
#[cfg(windows)]
fn linenrap_prepare_for_new_console() -> String {
    let old = global_linenrap_read();
    global_linenrap_write(Some(0));
    match old {
        Some(n) => n.to_string(),
        None => String::from("none"),
    }
}

#[cfg(windows)]
fn linenrap_apply_restore(code: &str) {
    let v = if code == "none" { None } else { code.trim().parse::<u32>().ok() };
    global_linenrap_write(v);
}

/// Pulihkan nilai global LineWrap dari env yang dititipkan induk.
#[cfg(windows)]
fn linenrap_restore_from_env() {
    if let Ok(code) = std::env::var("ZR_LW_RESTORE") {
        linenrap_apply_restore(&code);
    }
}

/// Apakah console ini ditampilkan oleh Windows Terminal (tab, atau delegasi
/// default-terminal)? WT selalu me-reflow teks saat jendela dikecilkan dan
/// tidak mematuhi registry conhost â€” menu harus dipindah keluar dari sana.
#[cfg(windows)]
fn menu_console_in_windows_terminal(con_hwnd: windows::Win32::Foundation::HWND) -> bool {
    if std::env::var_os("WT_SESSION").is_some() {
        return true;
    }
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(con_hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR::from_raw(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = windows::Win32::Foundation::CloseHandle(h);
        if ok.is_err() {
            return false;
        }
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        name.rsplit(['\\', '/'])
            .next()
            .is_some_and(|f| f.eq_ignore_ascii_case("WindowsTerminal.exe"))
    }
}

/// Menu dibuka di dalam Windows Terminal: WT SELALU melipat-ulang teks saat
/// jendela dikecilkan (perilaku bawaan, tak bisa dimatikan aplikasi) dan tidak
/// mematuhi registry conhost. Buka ulang menu di console klasik (conhost)
/// eksplisit â€” dengan jaring pengaman global LineWrap=0 selama penciptaan.
/// Anak diberi marker ZR_INCON agar tidak me-loop relaunch.
#[cfg(windows)]
fn relaunch_menu_in_classic_console() {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let restore_code = linenrap_prepare_for_new_console();
    let exe = cfg::exe_path();
    let spawned = std::process::Command::new("conhost.exe")
        .arg(&exe)
        .arg("menu")
        .env("ZR_INCON", "1")
        .env("ZR_LW_RESTORE", &restore_code)
        .env_remove("WT_SESSION")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .is_ok();
    if spawned {
        // tab WT tinggal kembali ke shell-nya; menu lanjut di jendela conhost
        std::process::exit(0);
    }
    // conhost tak tersedia (jarang): pulihkan dan lanjut di jendela sekarang â€”
    // lebih baik daripada menu mati sama sekali
    linenrap_apply_restore(&restore_code);
}

/// Pasang jendela console milik menu sendiri (judul + ikon + ukuran + posisi
/// tengah, tersembunyi sampai konten pertama digambar). Dipakai oleh console
/// buatan AllocConsole DAN console hasil relaunch (ZR_INCON).
#[cfg(windows)]
unsafe fn setup_menu_console_window(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::System::Console::SetConsoleTitleW;
    use windows::Win32::UI::WindowsAndMessaging::ShowWindow;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    // PERSIAPAN TANPA KEDIPAN: jendela disiapkan dalam keadaan tersembunyi
    // (ikon + judul + ukuran + posisi tengah), lalu konten menu digambar
    // lebih dulu oleh cmd_menu â€” baru jendela ditampilkan lewat
    // reveal_console(). Tidak ada fase "jendela kosong" yang terlihat.
    let _ = ShowWindow(hwnd, SW_HIDE);
    let title = encode_wide("ZCode Rotator");
    let _ = SetConsoleTitleW(windows::core::PCWSTR(title.as_ptr()));
    set_console_icon_and_size(hwnd);
    center_window_on_screen(hwnd);
    *pending_reveal().lock().unwrap() = Some(hwnd.0 as isize);
    // jaring pengaman: bila menu gagal menggambar (stdin mati, dsb.),
    // jendela tetap muncul maksimal 3 detik kemudian â€” tidak pernah
    // ada aplikasi "menghilang" tanpa jejak
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(3000));
        reveal_console();
    });
    let _ = windows::Win32::System::Console::SetConsoleOutputCP(65001);
    let _ = windows::Win32::System::Console::SetConsoleCP(65001);
}

#[cfg(windows)]
pub fn bootstrap_console(is_menu: bool, _argv: &[String]) {
    use windows::Win32::System::Console::{
        AllocConsole, AttachConsole, GetConsoleWindow, ATTACH_PARENT_PROCESS,
    };
    unsafe {
        let con_hwnd = GetConsoleWindow();
        let has_console = !con_hwnd.is_invalid();
        if is_menu {
            // berlaku untuk SEMUA jendela menu milik tool, apa pun asalnya
            disable_wrap_on_resize();
            if has_console {
                let incon = std::env::var_os("ZR_INCON").is_some();
                let in_wt = !incon && menu_console_in_windows_terminal(con_hwnd);
                if in_wt {
                    relaunch_menu_in_classic_console();
                }
                if incon {
                    // console klasik segar buatan relaunch WT: setelan
                    // LineWrap=0 sudah tersalin saat penciptaan â€” pulihkan
                    // nilai global lalu pasang jendela seperti biasa.
                    linenrap_restore_from_env();
                    setup_menu_console_window(con_hwnd);
                }
                // dibuka dari terminal milik user (cmd/PowerShell klasik):
                // jendela itu dipakai apa adanya
                            return;
            }
            // Klik-dua-kali (proses GUI-subsystem belum punya console):
            // AllocConsole DI BAWAH payung global LineWrap=0 â€” conhost membaca
            // setelan global saat console diciptakan, jadi console ini lahir
            // tanpa reflow. Nilai global dipulihkan segera setelah AllocConsole
            // kembali (setelan sudah tersalin ke console ini; console lain yang
            // tercipta belakangan tidak terpengaruh). Kunci per-judul
            // "ZCode Rotator" tetap ditulis sebagai cadangan untuk judul yang
            // kebetulan cocok, tapi jalur ini tidak bergantung padanya.
            let restore_code = linenrap_prepare_for_new_console();
            // ANTI-KEDIPAN-PUTIH: AllocConsole menciptakan jendela conhost yang
            // LANGSUNG tampil dengan tema default conhost (latar PUTIH) sebelum
            // baris SW_HIDE kita sempat jalan â€” itulah kedipan putih. Triknya:
            // sebelum AllocConsole, tulis sementara HKCU\Console\WindowPosition
            // ke koordinat off-screen â€” jendela pun tercipta DI LUAR LAYAR
            // (mustahil terlihat); nilainya dihapus tepat setelah console jadi,
            // lalu jendela dipindah ke tengah saat masih tersembunyi.
            set_default_console_window_position(Some((-20000, -20000)));
            if AllocConsole().is_err() {
                linenrap_apply_restore(&restore_code);
                set_default_console_window_position(None);
                return;
            }
            linenrap_apply_restore(&restore_code);
            // registry off-screen hanya dibutuhkan SAAT penciptaan console â€”
            // langsung dihapus supaya console aplikasi lain tidak terpengaruh
            set_default_console_window_position(None);
            let hwnd = GetConsoleWindow();
            if hwnd.is_invalid() {
                return;
            }
            // Delegasi ke Windows Terminal (default-terminal = WT)? WT tidak
            // mematuhi registry conhost dan selalu reflow saat jendela
            // dikecilkan â€” pindahkan menu ke conhost klasik eksplisit
            // (fungsi ini mengakhiri proses ini saat sukses; anak melanjutkan
            // di console klasik dengan payung LineWrap yang sama).
            if menu_console_in_windows_terminal(hwnd) {
                relaunch_menu_in_classic_console();
            }
            setup_menu_console_window(hwnd);
        } else if !has_console {
            // perintah CLI tanpa terminal: lampirkan ke console induk bila ada
            // (dijalankan dari cmd/PowerShell). Bila tidak (helper detached),
            // alihkan std ke NUL â€” println! ke handle kosong akan panic.
            if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
                redirect_std_to_nul();
            }
        }
    }
}

/// Alihkan handle stdout/stderr proses ke file NUL (proses tanpa console â€”
/// helper detached): output dibuang diam-diam, tidak panic, tanpa jendela.
#[cfg(windows)]
fn redirect_std_to_nul() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::SetStdHandle;
    use windows::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    if let Ok(nul) = std::fs::OpenOptions::new().write(true).open("NUL") {
        unsafe {
            let h = HANDLE(nul.as_raw_handle() as *mut _);
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
            let _ = SetStdHandle(STD_ERROR_HANDLE, h);
            std::mem::forget(nul); // handle kini dimiliki std-proses
        }
    }
}

#[cfg(not(windows))]
pub fn bootstrap_console(_is_menu: bool, _argv: &[String]) {}

/// Tulis/hapus sementara nilai HKCU\Console\WindowPosition â€” dibaca conhost
/// SAAT console diciptakan (menentukan posisi awal jendela console). Some(x,y):
/// jendela console baru lahir di luar layar â€” tak mungkin terlihat (anti
/// kedipan putih). None: hapus nilai agar console aplikasi lain kembali ke
/// perilaku baku. Gagal diam-diam: tanpa ini hanya kedipan lama yang kembali.
#[cfg(windows)]
fn set_default_console_window_position(pos: Option<(i32, i32)>) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let Ok(console) = RegKey::predef(HKEY_CURRENT_USER).create_subkey("Console").map(|(k, _)| k) else {
        return;
    };
    match pos {
        Some((x, y)) => {
            // DWORD: LOWORD = X, HIWORD = Y (i16 dua-komplemen)
            let packed = ((y as u16 as u32) << 16) | (x as u16 as u32);
            let _ = console.set_value("WindowPosition", &packed);
        }
        None => {
            let _ = console.delete_value("WindowPosition");
        }
    }
}

/// HWND console yang sudah disiapkan (tersembunyi) menunggu ditampilkan.
#[cfg(windows)]
fn pending_reveal() -> &'static std::sync::Mutex<Option<isize>> {
    static P: std::sync::OnceLock<std::sync::Mutex<Option<isize>>> = std::sync::OnceLock::new();
    P.get_or_init(|| std::sync::Mutex::new(None))
}

/// Tampilkan jendela console yang disiapkan bootstrap_console â€” dipanggil
/// SETELAH konten menu pertama selesai digambar. Anti-kedipan-putih final:
/// jendela di-reveal dalam keadaan TRANSPARAN PENUH (layered, alpha 0) lalu
/// di-fade-in ke opaq â€” conhost mendapat waktu untuk cat pertamanya saat
/// jendela masih tak terlihat, sehingga frame putih kosong mustahil muncul
/// (terutama pada eksekusi PERTAMA yang cold-start: Defender scan + DLL dingin
/// membuat cat pertama conhost datang belakangan). No-op bila console dipakai
/// dari terminal yang sudah terlihat.
pub fn reveal_console() {
    #[cfg(windows)]
    {
        let hwnd_val = pending_reveal().lock().unwrap().take();
        if let Some(v) = hwnd_val {
            use windows::Win32::Foundation::{HWND, COLORREF};
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowLongPtrW, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW,
                ShowWindow, GWL_EXSTYLE, LWA_ALPHA, SW_SHOW, WS_EX_LAYERED,
            };
            let hwnd = HWND(v as *mut _);
            unsafe {
                // 1) jadikan layered + alpha 0: saat di-show, jendela 100%
                //    tak terlihat (apapun yang belum sempat dicat conhost)
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
                // 2) tampilkan + bawa ke depan â€” masih transparan
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                // 3) beri conhost waktu menyelesaikan cat pertamanya tanpa
                //    terlihat, lalu fade-in halus seperti aplikasi desktop
                std::thread::sleep(std::time::Duration::from_millis(90));
                for alpha in [96u8, 176, 232, 255] {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                    std::thread::sleep(std::time::Duration::from_millis(35));
                }
            }
        }
    }
}

/// Pusatkan jendela di layar (dipanggil saat masih tersembunyi â€” posisi final
/// sudah benar sebelum jendela terlihat, tidak ada lompatan).
#[cfg(windows)]
fn center_window_on_screen(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, GetWindowRect, MoveWindow, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return;
        }
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        if w <= 0 || h <= 0 || sw <= 0 || sh <= 0 {
            return;
        }
        let x = (sw - w) / 2;
        let y = ((sh - h) / 2).max(0);
        let _ = MoveWindow(hwnd, x, y, w, h, true);
    }
}

/// Pasang ikon Z + ukuran nyaman pada jendela console (dipakai bootstrap).
#[cfg(windows)]
fn set_console_icon_and_size(hwnd: windows::Win32::Foundation::HWND) {
    // sumber ikon sama seperti thread ikon: exe tertanam -> zcode.ico
    let mut src: Option<String> = None;
    let exe = cfg::exe_path().to_string_lossy().to_string();
    if extract_icon(&exe).is_some() {
        src = Some(exe);
    }
    if src.is_none() {
        let ico = cfg::app_dir().join("zcode.ico");
        if ico.exists() && extract_icon(&ico.to_string_lossy()).is_some() {
            src = Some(ico.to_string_lossy().to_string());
        }
    }
    if let Some(src) = src {
        if let Some((big, small)) = extract_icon(&src) {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::*;
                let _ = SendMessageW(hwnd, WM_SETICON, windows::Win32::Foundation::WPARAM(1), windows::Win32::Foundation::LPARAM(big));
                let _ = SendMessageW(hwnd, WM_SETICON, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(small));
                let _ = SetClassLongPtrW(hwnd, GCLP_HICON, big);
                let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
                match windows::Win32::UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow::<
                    _,
                    windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
                >(hwnd)
                {
                    Ok(store) => {
                        let _ = set_prop(&store, 5, "ZCode.Rotator"); // System.AppUserModel.ID
                        let _ = set_prop(&store, 3, &format!("{},0", src)); // ...RelaunchIconResource
                        let _ = set_prop(&store, 4, "ZCode Rotator"); // ...RelaunchDisplayNameResource
                        let _ = store.Commit();
                    }
                    Err(_) => {}
                }
            }
        }
    }
    set_menu_console_size(95, 30);
}

// ---------- elevasi otomatis DIHAPUS (pembasmi "popup pertama") ----------
//
// Dulu: menu me-launch ulang dirinya sebagai admin (UAC + jendela kedua),
// dan di dalam Windows Terminal dibuka ulang lagi lewat conhost â€” akibatnya
// dua jendela/tab berurutan: jendela pertama terlanjur tampil sebelum kode
// jalan, lalu menutup, lalu jendela kedua muncul. Itulah "popup pertama" yang
// dikeluhkan, dan tidak mungkin disembunyikan di Windows Terminal (console-nya
// ConPTY â€” ShowWindow tidak menyentuh tab yang terlihat).
//
// Sekarang: menu langsung jalan di jendela tempat exe diluncurkan. Tool
// memang sepenuhnya mendukung mode tanpa admin (jalur "UAC ditolak" lama),
// dan shortcut Desktop tetap membawa flag Run as administrator bagi yang
// menghendaki admin. Argumen --elev dari launcher lama tetap diterima â€”
// hanya tidak menimpa apa pun lagi.
pub fn elevate_for_menu(_args: &[String]) {}

// ---------- nyalakan proses dengan token NON-elevated ----------

/// Apakah proses tool sendiri berjalan elevated (Run as administrator)?
#[cfg(windows)]
pub fn tool_is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok()
            && elev.TokenIsElevated != 0;
        let _ = CloseHandle(token);
        ok
    }
}

/// Nyalakan `exe` dengan status NON-admin walaupun tool sendiri berjalan
/// elevated. Dipakai untuk ZCode: bila ZCode mewarisi token admin dari tool,
/// sesi tool non-admin berikutnya tidak bisa menutup prosesnya lagi
/// (taskkill /F -> "Access is denied") â€” itulah WARN yang berulang di menu.
///
/// Cara: pinjam token explorer.exe (shell selalu berjalan non-elevated),
/// duplikat jadi primary token, lalu CreateProcessWithTokenW. Bila tool
/// sendiri non-admin, anak otomatis non-admin â€” spawn biasa saja.
#[cfg(windows)]
pub fn spawn_non_elevated(
    exe: &str,
    args: &[String],
    cwd: &str,
    env_remove: &[&str],
    env_set: &[(&str, &str)],
) -> std::io::Result<()> {
    if !tool_is_elevated() {
        return spawn_normal(exe, args, cwd, env_remove, env_set);
    }
    spawn_with_explorer_token(exe, args, cwd, env_remove, env_set).or_else(|e| {
        crate::logging::log_warn(&format!(
            "Gagal menyalakan ZCode dengan token non-admin ({}), dicoba cara biasa â€” ZCode bisa ikut admin, sesi non-admin nanti tak bisa menutupnya.",
            e
        ));
        spawn_normal(exe, args, cwd, env_remove, env_set)
    })
}

#[cfg(windows)]
fn spawn_normal(
    exe: &str,
    args: &[String],
    cwd: &str,
    env_remove: &[&str],
    env_set: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut c = std::process::Command::new(exe);
    c.args(args).current_dir(cwd);
    for k in env_remove {
        c.env_remove(k);
    }
    for (k, v) in env_set {
        c.env(k, v);
    }
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    c.spawn().map(|_| ())
}

#[cfg(windows)]
fn spawn_with_explorer_token(
    exe: &str,
    args: &[String],
    cwd: &str,
    env_remove: &[&str],
    env_set: &[(&str, &str)],
) -> std::io::Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ACCESS_MASK,
        TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithTokenW, OpenProcess, OpenProcessToken, LOGON_WITH_PROFILE,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        STARTUPINFOW, CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    unsafe {
        // 1) token explorer (shell â€” pasti non-elevated)
        let hwnd = GetShellWindow();
        if hwnd.is_invalid() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "GetShellWindow",
            ));
        }
        let mut shell_pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut shell_pid));
        if shell_pid == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "PID explorer tidak terbaca",
            ));
        }
        let hshell: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, shell_pid)
            .map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("OpenProcess(explorer): {e}"))
            })?;
        let mut tok = HANDLE::default();
        let opened = OpenProcessToken(hshell, TOKEN_DUPLICATE | TOKEN_QUERY, &mut tok);
        let _ = CloseHandle(hshell);
        opened.map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("OpenProcessToken(explorer): {e}"))
        })?;

        // 2) duplikat jadi PRIMARY token untuk CreateProcessWithTokenW
        let mut primary = HANDLE::default();
        let dup = DuplicateTokenEx(
            tok,
            TOKEN_ACCESS_MASK(TOKEN_DUPLICATE.0 | TOKEN_QUERY.0 | TOKEN_ASSIGN_PRIMARY.0),
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        );
        let _ = CloseHandle(tok);
        dup.map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("DuplicateTokenEx: {e}"))
        })?;

        // 3) environment UTF-16 (env proses ini minus yang dihapus, plus yang
        // disuntikkan — menimpa nilai lama) + dua NUL
        let mut envs: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| !env_remove.iter().any(|r| r.eq_ignore_ascii_case(k)))
            .collect();
        for (k, v) in env_set {
            envs.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
            envs.push((k.to_string(), v.to_string()));
        }
        envs.sort();
        let mut block: Vec<u16> = Vec::new();
        for (k, v) in envs {
            block.extend(format!("{k}={v}").encode_utf16());
            block.push(0);
        }
        block.push(0);

        // 4) command line + STARTUPINFO
        let mut cmdline = if exe.contains(' ') { format!("\"{exe}\"") } else { exe.to_string() };
        for a in args {
            cmdline.push(' ');
            if a.contains(' ') && !a.starts_with('"') {
                cmdline.push_str(&format!("\"{a}\""));
            } else {
                cmdline.push_str(a);
            }
        }
        let mut cl: Vec<u16> = cmdline.encode_utf16().collect();
        cl.push(0);        let exe_w: Vec<u16> = exe.encode_utf16().chain([0]).collect();
        let cwd_w: Vec<u16> = cwd.encode_utf16().chain([0]).collect();
        let desktop_w: Vec<u16> = "winsta0\\default".encode_utf16().chain([0]).collect();

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: windows::core::PWSTR::from_raw(desktop_w.as_ptr() as *mut u16),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let flags = PROCESS_CREATION_FLAGS(
            DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0 | CREATE_UNICODE_ENVIRONMENT.0,
        );
        let ok = CreateProcessWithTokenW(
            primary,
            LOGON_WITH_PROFILE,
            PCWSTR::from_raw(exe_w.as_ptr()),
            windows::core::PWSTR::from_raw(cl.as_mut_ptr()),
            flags,
            Some(block.as_ptr() as *const core::ffi::c_void),
            PCWSTR::from_raw(cwd_w.as_ptr()),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(primary);
        if ok.is_err() {
            return Err(std::io::Error::last_os_error());
        }
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
        Ok(())
    }
}

// ---------- ikon console (port set-icon.cs) ----------

#[cfg(windows)]
fn extract_icon(src: &str) -> Option<(isize, isize)> {
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::UI::WindowsAndMessaging::HICON;
    use windows::core::PCWSTR;
    let path_w = encode_wide(src);
    let mut big = HICON::default();
    let mut small = HICON::default();
    let n = unsafe { ExtractIconExW(PCWSTR::from_raw(path_w.as_ptr()), 0, Some(&mut big), Some(&mut small), 1) };
    if n == 0 {
        return None;
    }
    Some((big.0 as isize, small.0 as isize))
}

#[cfg(windows)]
fn resolved_app_icon_handles() -> Option<&'static (String, isize, isize)> {
    static CACHED: std::sync::OnceLock<Option<(String, isize, isize)>> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            let exe = cfg::exe_path().to_string_lossy().to_string();
            if let Some((big, small)) = extract_icon(&exe) {
                return Some((exe, big, small));
            }
            let ico = cfg::app_dir().join("zcode.ico");
            if ico.exists() {
                let s = ico.to_string_lossy().to_string();
                if let Some((big, small)) = extract_icon(&s) {
                    return Some((s, big, small));
                }
            }
            None
        })
        .as_ref()
}

/// Pasang ikon aplikasi (`zr.exe` tertanam / `zcode.ico`) ke jendela Win32
/// mana pun (termasuk jendela desktop Slint) agar tombol taskbar dan Alt+Tab
/// selalu menampilkan logo terbaru, bukan ikon cache lama.
///
/// Penting: JANGAN menimpa `System.AppUserModel.ID` pada jendela GUI.
/// `zr.exe` sudah berjalan sebagai proses GUI mandiri (`windows_subsystem =
/// "windows"`) dengan ikon tertanam; shortcut Desktop & Taskbar yang di-pin
/// pengguna memakai AppID default bawaan jalur exe. Menimpa AUMID jendela ke
/// string khusus (`"ZCode.Rotator"`) justru memisahkan jendela aktif dari ikon
/// yang di-pin di taskbar sehingga muncul ikon taskbar ganda.
#[cfg(windows)]
pub fn apply_window_icon(hwnd: windows::Win32::Foundation::HWND) {
    let Some((_src, big, small)) = resolved_app_icon_handles() else {
        return;
    };
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            windows::Win32::Foundation::WPARAM(1),
            windows::Win32::Foundation::LPARAM(*big),
        );
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(*small),
        );
        let _ = SetClassLongPtrW(hwnd, GCLP_HICON, *big);
        let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, *small);
    }
}

/// Pasang logo ZCode pada jendela console tool (WM_SETICON + property store
/// System.AppUserModel.* â€” Commit() memicu shell membangun ulang tombol
/// taskbar dengan ICON_BIG jendela). Diulang tiap 500ms hingga 15 detik,
/// persis set-icon.cs. Ikon diambil dari exe (tertanam) atau zcode.ico.
pub fn start_console_icon_thread() {
    #[cfg(windows)]
    {
        // sumber ikon: ikon tertanam di exe sendiri -> zcode.ico di folder tool
        let mut src: Option<String> = None;
        let exe = cfg::exe_path().to_string_lossy().to_string();
        if extract_icon(&exe).is_some() {
            src = Some(exe);
        }
        if src.is_none() {
            let ico = cfg::app_dir().join("zcode.ico");
            if ico.exists() && extract_icon(&ico.to_string_lossy()).is_some() {
                src = Some(ico.to_string_lossy().to_string());
            }
        }
        let Some(src) = src else { return };
        let Some((big, small)) = extract_icon(&src) else { return };
        std::thread::spawn(move || {
            for round in 0..30 {
                if round > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                unsafe {
                    let hwnd = windows::Win32::System::Console::GetConsoleWindow();
                    if hwnd.is_invalid() {
                        return; // console sudah ditutup, batal
                    }
                    use windows::Win32::UI::WindowsAndMessaging::*;
                    let _ = SendMessageW(hwnd, WM_SETICON, windows::Win32::Foundation::WPARAM(1), windows::Win32::Foundation::LPARAM(big));
                    let _ = SendMessageW(hwnd, WM_SETICON, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(small));
                    let _ = SetClassLongPtrW(hwnd, GCLP_HICON, big);
                    let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, small);

                    // Commit() di property store jendela dengan System.AppUserModel.ID dsb.
                    match windows::Win32::UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow::<
                        _,
                        windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
                    >(hwnd)
                    {
                        Ok(store) => {
                            let _ = set_prop(&store, 5, "ZCode.Rotator"); // System.AppUserModel.ID
                            let _ = set_prop(&store, 3, &format!("{},0", src)); // ...RelaunchIconResource
                            let _ = set_prop(&store, 4, "ZCode Rotator"); // ...RelaunchDisplayNameResource
                            let _ = store.Commit();
                        }
                        Err(_) => { /* dicoba lagi di ronde berikutnya */ }
                    }
                }
            }
        });
    }
}

#[cfg(windows)]
unsafe fn set_prop(
    store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
    pid: u32,
    val: &str,
) -> windows::core::Result<()> {
    use windows::core::PROPVARIANT;
    use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
    // System.AppUserModel.* â€” fmtid sama, pid membedakan propertinya
    let key = PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
        pid,
    };
    let pv = PROPVARIANT::from(val); // VT_LPWSTR
    store.SetValue(&key, &pv)
}

// ---------- shortcut Desktop (port make-shortcut.ps1) ----------

#[cfg(windows)]
fn clear_run_as_admin_flag(path: &std::path::Path) -> bool {
    // HAPUS flag "Run as administrator" (byte 21, bit 0x20 di file .lnk).
    // Tool kini sepenuhnya non-admin: shortcut ber-flag admin membuat menu dan
    // daemon berjalan elevated, dan setiap ZCode yang diluncurkannya ikut
    // elevated â€” sesi non-admin berikutnya tidak bisa menutupnya lagi
    // (taskkill /F "Access is denied"). Shortcut lama ber-flag admin juga
    // dibersihkan lewat sini supaya perilaku itu hilang sendiri.
    let Ok(mut b) = std::fs::read(path) else { return false };
    if b.len() <= 21 {
        return false;
    }
    if (b[21] & 0x20) != 0 {
        b[21] &= !0x20;
        if std::fs::write(path, &b).is_err() {
            return false;
        }
        let _ = std::process::Command::new("ie4uinit.exe")
            .arg("-show")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        return true;
    }
    false
}

#[cfg(windows)]
fn desktop_dir() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = windows::core::PWSTR::from_raw(p.0).to_string().ok()?;
        Some(PathBuf::from(s))
    }
}

#[cfg(windows)]
fn refresh_windows_icon_cache() {
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
    let _ = std::process::Command::new("ie4uinit.exe")
        .arg("-show")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Buat/perbaiki shortcut "ZCode Rotator" di Desktop (menunjuk zr.exe dengan
/// logo zcode.ico, TANPA admin â€” lihat catatan di clear_run_as_admin_flag).
/// Ok((path, created_fresh)) â€” created_fresh=false berarti sudah pas sebelumnya.
pub fn install_desktop_shortcut() -> Result<(String, bool), String> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
        use windows::Win32::System::Com::IPersistFile;
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::{Interface, PCWSTR};

        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
            let folder = cfg::app_dir();
            let exe_path = cfg::exe_path();
            let ico_path = folder.join("zcode.ico");
            let icon_target = if extract_icon(&exe_path.to_string_lossy()).is_some() {
                exe_path.clone()
            } else if ico_path.exists() {
                ico_path.clone()
            } else {
                exe_path.clone()
            };
            let desktop = desktop_dir().ok_or_else(|| String::from("folder Desktop tidak ditemukan"))?;
            let lnk_path = desktop.join("ZCode Rotator.lnk");

            let file_newer_than = |src: &std::path::Path, dst: &std::path::Path| -> bool {
                let Ok(sm) = std::fs::metadata(src).and_then(|m| m.modified()) else {
                    return false;
                };
                let Ok(dm) = std::fs::metadata(dst).and_then(|m| m.modified()) else {
                    return true;
                };
                sm > dm
            };

            let mut refreshed_pinned = false;
            if let Ok(appdata) = std::env::var("APPDATA") {
                let pinned = PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Internet Explorer")
                    .join("Quick Launch")
                    .join("User Pinned")
                    .join("TaskBar")
                    .join("ZCode Rotator.lnk");
                if pinned.exists() {
                    let needs_pinned_refresh = match read_shortcut(&pinned) {
                        Ok((tp, il)) if tp.eq_ignore_ascii_case(&exe_path.to_string_lossy()) => {
                            !il.eq_ignore_ascii_case(&icon_target.to_string_lossy())
                                || file_newer_than(&icon_target, &pinned)
                                || file_newer_than(&exe_path, &pinned)
                        }
                        _ => false,
                    };
                    if needs_pinned_refresh {
                        if let Ok(sl) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) {
                            if let Ok(pf) = sl.cast::<IPersistFile>() {
                                let pw = encode_wide(&pinned.to_string_lossy());
                                if pf
                                    .Load(PCWSTR::from_raw(pw.as_ptr()), windows::Win32::System::Com::STGM_READWRITE)
                                    .is_ok()
                                {
                                    let _ = sl.SetIconLocation(&windows::core::HSTRING::from(icon_target.to_string_lossy().as_ref()), 0);
                                    if pf.Save(PCWSTR::from_raw(pw.as_ptr()), windows::Win32::Foundation::FALSE).is_ok() {
                                        refreshed_pinned = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // sudah ada & menunjuk dengan benar & lebih baru dari ikon/exe? lewati pembuatan ulang.
            // Pemeriksaan ikon PERSIS: shortcut lama buatan tool pernah menyimpan
            // path "zcode.ico,0" (file tanda kutip palsu) yang membuat ikon shortcut
            // selalu blank — varian itu harus dianggap salah dan dibuat ulang.
            if lnk_path.exists() {
                if let Ok((tp, il)) = read_shortcut(&lnk_path) {
                    let same_target = tp == exe_path.to_string_lossy()
                        && il == icon_target.to_string_lossy().to_string();
                    let stale_icon = file_newer_than(&icon_target, &lnk_path)
                        || file_newer_than(&exe_path, &lnk_path);
                    if same_target && !stale_icon {
                        clear_run_as_admin_flag(&lnk_path); // pastikan flag admin TIDAK terpasang
                        if refreshed_pinned {
                            refresh_windows_icon_cache();
                        }
                        return Ok((lnk_path.to_string_lossy().to_string(), refreshed_pinned));
                    }
                }
            }

            if !exe_path.exists() {
                return Err(format!("zr.exe tidak ditemukan: {}", exe_path.display()));
            }

            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let h = |s: &str| windows::core::HSTRING::from(s);
            shell_link.SetPath(&h(&exe_path.to_string_lossy())).map_err(|e| e.to_string())?;
            shell_link.SetArguments(&h("menu")).map_err(|e| e.to_string())?;
            shell_link
                .SetWorkingDirectory(&h(&folder.to_string_lossy()))
                .map_err(|e| e.to_string())?;
            shell_link
                // SetIconLocation menerima path file SAJA; indeks ikon adalah
                // argumen kedua. Menambahkan ",0" ke path membuat shell mencari
                // file "zcode.ico,0" yang tidak ada -> ikon shortcut blank.
                .SetIconLocation(&h(&icon_target.to_string_lossy()), 0)
                .map_err(|e| e.to_string())?;
            shell_link
                .SetDescription(&h("ZCode Rotator - Ganti Akun Otomatis"))
                .map_err(|e| e.to_string())?;
            let persist: IPersistFile = shell_link.cast().map_err(|e| e.to_string())?;
            let lnk_w = encode_wide(&lnk_path.to_string_lossy());
            persist
                .Save(PCWSTR::from_raw(lnk_w.as_ptr()), windows::Win32::Foundation::FALSE)
                .map_err(|e| e.to_string())?;
            clear_run_as_admin_flag(&lnk_path);

            // segarkan cache ikon Windows supaya logo langsung tampil tanpa log off
            refresh_windows_icon_cache();

            Ok((lnk_path.to_string_lossy().to_string(), true))
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;

        let folder = cfg::app_dir();
        let exe_path = cfg::exe_path();
        if !exe_path.exists() {
            return Err(format!("binary zr tidak ditemukan: {}", exe_path.display()));
        }
        let icon_line = ["zcode.png", "zcode.ico"]
            .iter()
            .map(|f| folder.join(f))
            .find(|p| p.exists())
            .map(|p| format!("Icon={}\n", p.display()))
            .unwrap_or_default();
        let exe_escaped = exe_path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=ZCode Rotator\nComment=ZCode Rotator - Ganti Akun Otomatis\nExec=\"{}\" menu\nPath={}\n{}Terminal=true\nCategories=Development;Utility;\n",
            exe_escaped,
            folder.display(),
            icon_line,
        );
        let apps_dir = std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(cfg::home()).join(".local").join("share"))
            .join("applications");
        std::fs::create_dir_all(&apps_dir).map_err(|e| e.to_string())?;
        let app_entry = apps_dir.join("zcode-rotator.desktop");
        let already_same = std::fs::read_to_string(&app_entry)
            .map(|old| old == content)
            .unwrap_or(false);
        if !already_same {
            std::fs::write(&app_entry, &content).map_err(|e| e.to_string())?;
            let _ = std::fs::set_permissions(&app_entry, std::fs::Permissions::from_mode(0o755));
        }
        // Pasang juga di folder Desktop bila tersedia (best-effort)
        let desktop_dir = std::process::Command::new("xdg-user-dir")
            .arg("DESKTOP")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
            .filter(|p| p.is_dir())
            .or_else(|| {
                let d = PathBuf::from(cfg::home()).join("Desktop");
                d.is_dir().then_some(d)
            });
        if let Some(desktop) = desktop_dir {
            let desk_entry = desktop.join("ZCode Rotator.desktop");
            let desk_same = std::fs::read_to_string(&desk_entry)
                .map(|old| old == content)
                .unwrap_or(false);
            if !desk_same && std::fs::write(&desk_entry, &content).is_ok() {
                let _ = std::fs::set_permissions(&desk_entry, std::fs::Permissions::from_mode(0o755));
            }
        }
        Ok((app_entry.to_string_lossy().to_string(), !already_same))
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        Err(String::from("shortcut otomatis belum didukung di OS ini"))
    }
}

// ---------------------------------------------------------------------------
// MENU-SWAP OTOMATIS — pembaruan binary tanpa langkah copy manual.
// Pola: hasil `cargo build --release` distagekan sebagai `<exe>.new` di
// folder tool. Saat user memilih [0] Keluar, binary yang sedang jalan menamai
// ulang dirinya menjadi `<exe>.lama`, menyalin `<exe>.new` ke nama asli, dan
// menghapus `<exe>.new`. Buka-ulang berikutnya memuat build terbaru. Sisa
// `<exe>.lama` dibersihkan saat menu dibuka.
// ---------------------------------------------------------------------------

fn staged_bin_names(exe: &std::path::Path) -> (String, String) {
    let base = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| if cfg!(windows) { String::from("zr.exe") } else { String::from("zr") });
    (format!("{}.new", base), format!("{}.lama", base))
}

/// Hapus sisa binary lama dari menu-swap sebelumnya (best-effort).
pub fn bersihkan_build_lama() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let (_, lama_name) = staged_bin_names(&exe);
            let _ = std::fs::remove_file(dir.join(lama_name));
        }
    }
}

/// Pasang build ter-stage (`zr.exe.new` / `zr.new`) dengan menu-swap. Dipanggil pada
/// [0] Keluar — saat itu tidak ada lagi proses yang akan memakai file.
/// Ambang 1 MB mencegah file sampah ikut tertukar dengan binary asli.
pub fn pasang_build_baru_jika_ada() {
    bersihkan_build_lama();
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let dir = match exe.parent() {
        Some(d) => d.to_path_buf(),
        None => return,
    };
    let (baru_name, lama_name) = staged_bin_names(&exe);
    let baru = dir.join(baru_name);
    let layak = std::fs::metadata(&baru)
        .map(|m| m.len() >= 1_000_000)
        .unwrap_or(false);
    if !layak {
        return;
    }
    let lama = dir.join(lama_name);
    if std::fs::rename(&exe, &lama).is_err() {
        return;
    }
    if std::fs::copy(&baru, &exe).is_err() {
        // keadaan aneh — kembalikan nama lama supaya tool tetap utuh
        let _ = std::fs::rename(&lama, &exe);
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755));
    }
    let _ = std::fs::remove_file(&baru);
}

#[cfg(windows)]
fn read_shortcut(lnk_path: &std::path::Path) -> Result<(String, String), String> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};
    unsafe {
        let shell_link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let persist: IPersistFile = shell_link.cast().map_err(|e| e.to_string())?;
        let w = encode_wide(&lnk_path.to_string_lossy());
        persist.Load(PCWSTR::from_raw(w.as_ptr()), windows::Win32::System::Com::STGM_READ)
            .map_err(|e| e.to_string())?;
        let mut buf = [0u16; 1024];
        let mut find_data = windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW::default();
        shell_link.GetPath(&mut buf, &mut find_data, 0).map_err(|e| e.to_string())?;
        let target = pwstr_buf_to_string(&buf);
        let mut ibuf = [0u16; 1024];
        let mut idx = 0i32;
        shell_link.GetIconLocation(&mut ibuf, &mut idx).map_err(|e| e.to_string())?;
        let icon = pwstr_buf_to_string(&ibuf);
        Ok((target, icon))
    }
}

#[cfg(windows)]
fn pwstr_buf_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn append_debug_port_arg(existing: &str) -> Option<String> {
    let trimmed = existing.trim();
    if trimmed.to_ascii_lowercase().contains("--remote-debugging-port") {
        return None;
    }
    if trimmed.is_empty() {
        Some(String::from("--remote-debugging-port=0"))
    } else {
        Some(format!("{} --remote-debugging-port=0", trimmed))
    }
}

/// Pastikan shortcut Windows milik ZCode (Desktop / Start Menu / Taskbar) yang
/// sudah ada membawa flag `--remote-debugging-port=0` agar saat pengguna
/// membuka ZCode secara manual, ZCode Rotator tetap bisa memilih model
/// otomatis, hot-switch UI, dan auto-continue penuh tanpa membuka ZCode sendiri.
#[cfg(windows)]
pub fn ensure_zcode_shortcut_debug_flag() {
    if cfg!(test) || !cfg::cfg().hot_switch {
        return;
    }
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM_READWRITE,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(desk) = desktop_dir() {
        candidates.push(desk.join("ZCode.lnk"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let ad = PathBuf::from(appdata);
        candidates.push(
            ad.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("ZCode.lnk"),
        );
        candidates.push(
            ad.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("ZCode")
                .join("ZCode.lnk"),
        );
        candidates.push(
            ad.join("Microsoft")
                .join("Internet Explorer")
                .join("Quick Launch")
                .join("User Pinned")
                .join("TaskBar")
                .join("ZCode.lnk"),
        );
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        for lnk_path in candidates {
            if !lnk_path.exists() {
                continue;
            }
            let Ok(shell_link) =
                CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER)
            else {
                continue;
            };
            let Ok(persist) = shell_link.cast::<IPersistFile>() else {
                continue;
            };
            let w = encode_wide(&lnk_path.to_string_lossy());
            if persist.Load(PCWSTR::from_raw(w.as_ptr()), STGM_READWRITE).is_err() {
                continue;
            }
            let mut pbuf = [0u16; 1024];
            let mut find_data = windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW::default();
            if shell_link.GetPath(&mut pbuf, &mut find_data, 0).is_err() {
                continue;
            }
            let target = pwstr_buf_to_string(&pbuf);
            let is_zcode_exe = target
                .rsplit(['\\', '/'])
                .next()
                .is_some_and(|f| f.eq_ignore_ascii_case("ZCode.exe"));
            if !is_zcode_exe {
                continue;
            }
            let mut abuf = [0u16; 1024];
            if shell_link.GetArguments(&mut abuf).is_err() {
                continue;
            }
            let cur_args = pwstr_buf_to_string(&abuf);
            let Some(new_args) = append_debug_port_arg(&cur_args) else {
                continue;
            };
            let h_args = windows::core::HSTRING::from(&new_args);
            if shell_link.SetArguments(&h_args).is_ok()
                && persist
                    .Save(PCWSTR::from_raw(w.as_ptr()), windows::Win32::Foundation::TRUE)
                    .is_ok()
            {
                logging::log_info_quiet(&format!(
                    "shortcut ZCode dilengkapi --remote-debugging-port=0: {}",
                    lnk_path.display()
                ));
            }
        }
    }
}

#[cfg(not(windows))]
pub fn ensure_zcode_shortcut_debug_flag() {}

/// Pemasangan otomatis saat menu dibuka (mode senyap, di latar).
pub fn auto_install_shortcut_quiet() {
    std::thread::spawn(|| {
        if install_desktop_shortcut().is_err() {
            // di-skip diam-diam bila gagal (persis mode -Quiet make-shortcut.ps1)
        }
        ensure_zcode_shortcut_debug_flag();
    });
}

/// Buka dialog native Windows Explorer untuk memilih folder penyimpanan.
/// Dijalankan di thread STA terpisah agar tidak memblokir/bentrok dengan event loop UI.
#[cfg(windows)]
pub fn pick_folder_dialog(title: &str) -> Option<PathBuf> {
    let title_s = title.to_string();
    std::thread::spawn(move || {
        use windows::core::PCWSTR;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
            FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        };
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let need_uninit = hr.is_ok();
            let res = (|| -> Option<PathBuf> {
                let dlg: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
                let opts = dlg.GetOptions().ok()?;
                let _ = dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
                let title_w = encode_wide(&title_s);
                let _ = dlg.SetTitle(PCWSTR::from_raw(title_w.as_ptr()));
                if dlg.Show(None).is_err() {
                    return None;
                }
                let item = dlg.GetResult().ok()?;
                let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
                s.filter(|p| !p.trim().is_empty()).map(PathBuf::from)
            })();
            if need_uninit {
                CoUninitialize();
            }
            res
        }
    })
    .join()
    .ok()
    .flatten()
}

#[cfg(not(windows))]
pub fn pick_folder_dialog(_title: &str) -> Option<PathBuf> {
    None
}

/// Buka dialog native Windows Explorer untuk memilih file akun (`akun.txt` / `.json`) untuk di-import.
#[cfg(windows)]
pub fn pick_import_file_dialog(title: &str) -> Option<PathBuf> {
    let title_s = title.to_string();
    std::thread::spawn(move || {
        use windows::core::PCWSTR;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
            SIGDN_FILESYSPATH,
        };
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let need_uninit = hr.is_ok();
            let res = (|| -> Option<PathBuf> {
                let dlg: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
                let opts = dlg.GetOptions().ok()?;
                let _ = dlg.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
                let title_w = encode_wide(&title_s);
                let _ = dlg.SetTitle(PCWSTR::from_raw(title_w.as_ptr()));
                let lbl1 = encode_wide("File Akun ZCode (*.txt;*.json)");
                let pat1 = encode_wide("*.txt;*.json");
                let lbl2 = encode_wide("Semua File (*.*)");
                let pat2 = encode_wide("*.*");
                let specs = [
                    COMDLG_FILTERSPEC {
                        pszName: PCWSTR::from_raw(lbl1.as_ptr()),
                        pszSpec: PCWSTR::from_raw(pat1.as_ptr()),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: PCWSTR::from_raw(lbl2.as_ptr()),
                        pszSpec: PCWSTR::from_raw(pat2.as_ptr()),
                    },
                ];
                let _ = dlg.SetFileTypes(&specs);
                if dlg.Show(None).is_err() {
                    return None;
                }
                let item = dlg.GetResult().ok()?;
                let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
                s.filter(|p| !p.trim().is_empty()).map(PathBuf::from)
            })();
            if need_uninit {
                CoUninitialize();
            }
            res
        }
    })
    .join()
    .ok()
    .flatten()
}

#[cfg(not(windows))]
pub fn pick_import_file_dialog(_title: &str) -> Option<PathBuf> {
    None
}

/// Salin teks UTF-8 ke clipboard Windows tanpa memunculkan jendela console (`clip.exe`).
#[cfg(windows)]
#[allow(dead_code)]
pub fn copy_to_clipboard(text: &str) -> bool {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(mut child) = Command::new("clip")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn copy_to_clipboard(_text: &str) -> bool {
    false
}

/// Buka folder di Windows File Explorer.
#[cfg(windows)]
#[allow(dead_code)]
pub fn open_folder_in_explorer(path: &std::path::Path) -> bool {
    use std::process::Command;
    Command::new("explorer.exe").arg(path).spawn().is_ok()
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn open_folder_in_explorer(_path: &std::path::Path) -> bool {
    false
}

/// Buka URL HTTP/HTTPS di browser default sistem.
#[cfg(windows)]
#[allow(dead_code)]
pub fn open_url_in_browser(url: &str) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let u = url.trim();
    if !(u.starts_with("https://") || u.starts_with("http://")) {
        return false;
    }
    Command::new("cmd")
        .args(["/C", "start", "", u])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn open_url_in_browser(_url: &str) -> bool {
    false
}

// ---------- single-instance GUI (fokus jendela lama, jangan buka jendela ganda) ----------

fn normalize_path_key(p: &std::path::Path) -> String {
    let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let trimmed = stripped.trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

pub(crate) fn gui_instance_mutex_name(app_dir: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    let key = normalize_path_key(app_dir);
    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    format!("Local\\ZCodeRotator_GUI_{}", hex)
}

pub struct GuiSingleInstanceGuard {
    #[cfg(windows)]
    handle: Option<windows::Win32::Foundation::HANDLE>,
}

#[cfg(windows)]
impl Drop for GuiSingleInstanceGuard {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
}

#[cfg(windows)]
fn process_image_key(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_h,
            PROCESS_NAME_FORMAT(0),
            PWSTR::from_raw(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_h);
        if !ok || len == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..len as usize]);
        Some(normalize_path_key(std::path::Path::new(&s)))
    }
}

#[cfg(windows)]
fn focus_existing_gui_window() -> bool {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetWindow, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow,
        GW_OWNER, SW_RESTORE, SW_SHOW,
    };

    struct SearchCtx {
        self_pid: u32,
        expected_exe_key: String,
        found_hwnd: HWND,
        found_pid: u32,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.self_pid {
            return BOOL(1);
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if !owner.is_invalid() {
                return BOOL(1);
            }
        }
        let mut title_buf = [0u16; 128];
        let n = GetWindowTextW(hwnd, &mut title_buf);
        if n <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&title_buf[..n as usize]);
        if !title.starts_with("ZCode Rotator") {
            return BOOL(1);
        }
        if let Some(exe_key) = process_image_key(pid) {
            if exe_key == ctx.expected_exe_key {
                ctx.found_hwnd = hwnd;
                ctx.found_pid = pid;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let expected_exe_key = normalize_path_key(&cfg::exe_path());
    let self_pid = unsafe { GetCurrentProcessId() };
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let mut ctx = SearchCtx {
            self_pid,
            expected_exe_key: expected_exe_key.clone(),
            found_hwnd: HWND::default(),
            found_pid: 0,
        };
        unsafe {
            let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut SearchCtx as isize));
            if !ctx.found_hwnd.is_invalid() {
                let _ = AllowSetForegroundWindow(ctx.found_pid);
                if IsIconic(ctx.found_hwnd).as_bool() {
                    let _ = ShowWindow(ctx.found_hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(ctx.found_hwnd, SW_SHOW);
                }
                let _ = BringWindowToTop(ctx.found_hwnd);
                let _ = SetForegroundWindow(ctx.found_hwnd);
                return true;
            }
        }
    }
    false
}

/// Pastikan hanya ada satu jendela GUI ZCode Rotator per folder instalasi.
/// Bila jendela lama sudah terbuka, angkat ke depan dan kembalikan `None`
/// agar proses kedua langsung berhenti tanpa membuka tab/jendela taskbar baru.
#[cfg(windows)]
pub fn acquire_gui_single_instance_or_focus() -> Option<GuiSingleInstanceGuard> {
    if std::env::var_os("ZR_ALLOW_MULTI_INSTANCE").is_some() {
        return Some(GuiSingleInstanceGuard { handle: None });
    }
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name = gui_instance_mutex_name(&cfg::app_dir());
    let wide = encode_wide(&name);
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, PCWSTR::from_raw(wide.as_ptr())) else {
            return Some(GuiSingleInstanceGuard { handle: None });
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = focus_existing_gui_window();
            let _ = CloseHandle(handle);
            return None;
        }
        Some(GuiSingleInstanceGuard {
            handle: Some(handle),
        })
    }
}

#[cfg(not(windows))]
pub fn acquire_gui_single_instance_or_focus() -> Option<GuiSingleInstanceGuard> {
    Some(GuiSingleInstanceGuard {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_instance_mutex_name_stabil_dan_unik_per_folder() {
        let a1 = gui_instance_mutex_name(std::path::Path::new(r"C:\Users\agung\Desktop\ZCode Rotator"));
        let a2 = gui_instance_mutex_name(std::path::Path::new(r"c:\users\agung\desktop\zcode rotator\"));
        let b = gui_instance_mutex_name(std::path::Path::new(r"C:\Users\agung\Desktop\Other Folder"));
        assert!(a1.starts_with("Local\\ZCodeRotator_GUI_"));
        assert_eq!(a1.len(), "Local\\ZCodeRotator_GUI_".len() + 16);
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
    }

    #[test]
    fn staged_bin_names_mengikuti_nama_binary() {
        assert_eq!(
            staged_bin_names(std::path::Path::new("/opt/zr/zr")),
            (String::from("zr.new"), String::from("zr.lama"))
        );
        assert_eq!(
            staged_bin_names(std::path::Path::new("C:\\app\\zr.exe")),
            (String::from("zr.exe.new"), String::from("zr.exe.lama"))
        );
    }

    #[test]
    fn append_debug_port_arg_idempoten() {
        assert_eq!(
            append_debug_port_arg(""),
            Some(String::from("--remote-debugging-port=0"))
        );
        assert_eq!(
            append_debug_port_arg("--foo=bar"),
            Some(String::from("--foo=bar --remote-debugging-port=0"))
        );
        assert_eq!(append_debug_port_arg("--remote-debugging-port=0"), None);
        assert_eq!(
            append_debug_port_arg("--foo --REMOTE-DEBUGGING-PORT=9222"),
            None
        );
    }
}

