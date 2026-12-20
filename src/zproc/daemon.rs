// zproc/daemon.rs — Daemon latar belakang, recovery sweep & start/stop PID
use super::*;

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
