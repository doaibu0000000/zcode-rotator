// gui/window.rs — Konfigurasi ukuran jendela adaptif, DPI & Win32 chrome/taskbar icon
use super::*;

#[cfg(windows)]
pub(super) fn enable_windows_dark_titlebar() {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};

    #[link(name = "dwmapi", kind = "raw-dylib")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: HWND,
            dw_attribute: u32,
            pv_attribute: *const core::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let my_pid = lparam.0 as u32;
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == my_pid && IsWindowVisible(hwnd).as_bool() {
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(hwnd, 20, &dark as *const i32 as *const core::ffi::c_void, 4);
            let _ = DwmSetWindowAttribute(hwnd, 19, &dark as *const i32 as *const core::ffi::c_void, 4);
            // Windows 11 rounded corners + subtle border for frameless window
            let round_pref: i32 = 2; // DWMWCP_ROUND
            let _ = DwmSetWindowAttribute(hwnd, 33, &round_pref as *const i32 as *const core::ffi::c_void, 4);
            let border_bgr: u32 = 0x0032_2E2E; // #2E2E32
            let _ = DwmSetWindowAttribute(hwnd, 34, &border_bgr as *const u32 as *const core::ffi::c_void, 4);
            winutil::apply_window_icon(hwnd);
        }
        BOOL(1)
    }

    std::thread::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(80));
            unsafe {
                let pid = GetCurrentProcessId();
                let _ = EnumWindows(Some(enum_proc), LPARAM(pid as isize));
            }
        }
    });
}

#[cfg(not(windows))]
pub(super) fn enable_windows_dark_titlebar() {}

/// Hitung ukuran awal jendela paling ringkas namun nyaman & proporsional
/// sesuai area kerja monitor (sudah dikurangi taskbar & disesuaikan DPI):
/// - Laptop 13–14" (1366x768 @100% atau 1080p @150% -> ~1280x672): ~760 x 500
/// - Laptop 15–16" (1080p @125% -> ~1536x816): ~795 x 535
/// - Monitor 1080p @100% (1920x1032): ~825 x 555
/// - Monitor 2K/4K (>2000px): ~860–900 x 560–600
/// Selalu di-clamp aman agar titlebar & bagian bawah tidak pernah terpotong taskbar.
pub(crate) fn compute_smart_window_size(work_w: f32, work_h: f32) -> (f32, f32) {
    let (target_w, target_h) = if work_w <= 1300.0 || work_h <= 700.0 {
        ((work_w * 0.62).clamp(720.0, 780.0), (work_h * 0.76).clamp(480.0, 520.0))
    } else if work_w <= 1650.0 || work_h <= 900.0 {
        ((work_w * 0.52).clamp(740.0, 820.0), (work_h * 0.66).clamp(490.0, 540.0))
    } else if work_w <= 2000.0 {
        ((work_w * 0.43).clamp(780.0, 840.0), (work_h * 0.54).clamp(510.0, 560.0))
    } else {
        ((work_w * 0.36).clamp(820.0, 900.0), (work_h * 0.48).clamp(530.0, 600.0))
    };
    let max_w = (work_w - 28.0).max(720.0);
    let max_h = (work_h - 46.0).max(480.0);
    (target_w.min(max_w).round(), target_h.min(max_h).round())
}

#[cfg(windows)]
pub(super) fn active_monitor_work_area_and_scale() -> Option<(i32, i32, i32, i32, f32)> {
    use windows::core::PCSTR;
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SystemParametersInfoW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: RECT,
        rc_work: RECT,
        dw_flags: u32,
    }

    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let user32 = GetModuleHandleA(PCSTR(b"user32.dll\0".as_ptr())).ok();
        let mut hmon: isize = 0;
        let mut work = RECT::default();
        let mut got_work = false;
        if let Some(u32_mod) = user32 {
            if let (Some(p_mfp), Some(p_gmi)) = (
                GetProcAddress(u32_mod, PCSTR(b"MonitorFromPoint\0".as_ptr())),
                GetProcAddress(u32_mod, PCSTR(b"GetMonitorInfoW\0".as_ptr())),
            ) {
                type FnMonitorFromPoint = unsafe extern "system" fn(POINT, u32) -> isize;
                type FnGetMonitorInfoW = unsafe extern "system" fn(isize, *mut MonitorInfo) -> i32;
                let monitor_from_point: FnMonitorFromPoint = std::mem::transmute(p_mfp);
                let get_monitor_info_w: FnGetMonitorInfoW = std::mem::transmute(p_gmi);
                hmon = monitor_from_point(pt, 2 /* MONITOR_DEFAULTTONEAREST */);
                if hmon != 0 {
                    let mut mi = MonitorInfo {
                        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                        rc_monitor: RECT::default(),
                        rc_work: RECT::default(),
                        dw_flags: 0,
                    };
                    if get_monitor_info_w(hmon, &mut mi) != 0 {
                        work = mi.rc_work;
                        got_work = true;
                    }
                }
            }
        }
        if !got_work {
            if SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut core::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
            {
                got_work = true;
            }
        }
        if !got_work {
            return None;
        }

        // Baca DPI monitor aktif (per-monitor DPI lewat shcore.dll, fallback GetDpiForSystem)
        let mut dpi: u32 = 0;
        if hmon != 0 {
            if let Ok(shcore) = LoadLibraryA(PCSTR(b"shcore.dll\0".as_ptr())) {
                if let Some(proc) = GetProcAddress(shcore, PCSTR(b"GetDpiForMonitor\0".as_ptr())) {
                    type FnGetDpiForMonitor = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32) -> i32;
                    let f: FnGetDpiForMonitor = std::mem::transmute(proc);
                    let mut dx = 0u32;
                    let mut dy = 0u32;
                    if f(hmon, 0 /* MDT_EFFECTIVE_DPI */, &mut dx, &mut dy) == 0 && dx >= 72 {
                        dpi = dx;
                    }
                }
            }
        }
        if dpi == 0 {
            if let Some(u32_mod) = user32 {
                if let Some(proc) = GetProcAddress(u32_mod, PCSTR(b"GetDpiForSystem\0".as_ptr())) {
                    type FnGetDpiForSystem = unsafe extern "system" fn() -> u32;
                    let f: FnGetDpiForSystem = std::mem::transmute(proc);
                    let d = f();
                    if d >= 72 {
                        dpi = d;
                    }
                }
            }
        }
        let scale = if dpi >= 72 { (dpi as f32) / 96.0 } else { 1.0 };
        Some((work.left, work.top, work.right, work.bottom, scale))
    }
}

#[cfg(not(windows))]
pub(super) fn active_monitor_work_area_and_scale() -> Option<(i32, i32, i32, i32, f32)> {
    None
}

/// Terapkan ukuran jendela paling ringkas yang adaptif terhadap monitor/laptop
/// aktif, lalu posisikan tepat di tengah area kerja (bukan menempel di kiri).
pub(super) fn configure_smart_window(app: &AppWindow) {
    let env_override: Option<(f32, f32)> = std::env::var("ZR_WINDOW_SIZE").ok().and_then(|s| {
        let mut parts = s.trim().split(['x', 'X']);
        let w = parts.next()?.trim().parse::<f32>().ok()?;
        let h = parts.next()?.trim().parse::<f32>().ok()?;
        Some((w.max(720.0), h.max(480.0)))
    });

    if let Some((left, top, right, bottom, scale)) = active_monitor_work_area_and_scale() {
        let work_phys_w = (right - left).max(640) as f32;
        let work_phys_h = (bottom - top).max(480) as f32;
        let work_log_w = work_phys_w / scale;
        let work_log_h = work_phys_h / scale;

        let (w_log, base_h_log) = env_override.unwrap_or_else(|| compute_smart_window_size(work_log_w, work_log_h));
        // Header bar 34px berada di dalam jendela tanpa frame OS; tambah 28px (tetap aman di batas layar)
        let h_log = if env_override.is_some() {
            base_h_log
        } else {
            (base_h_log + 28.0).min((work_log_h - 14.0).max(508.0)).round()
        };
        app.window().set_size(slint::LogicalSize::new(w_log, h_log));

        // Hitung posisi tengah presisi (seluruh jendela sudah termasuk header custom)
        let win_phys_w = (w_log * scale).round() as i32;
        let win_phys_h = (h_log * scale).round() as i32;
        let x = left + ((right - left) - win_phys_w).max(0) / 2;
        let y = top + ((bottom - top) - win_phys_h).max(0) / 2;
        app.window().set_position(slint::PhysicalPosition::new(x, y));
    } else if let Some((w_log, h_log)) = env_override {
        app.window().set_size(slint::LogicalSize::new(w_log, h_log));
    }
}

pub(super) fn format_zcode_version_label() -> String {
    match net::installed_zcode_version() {
        Some(v) => format!("version {}", v),
        None => String::from("version —"),
    }
}

