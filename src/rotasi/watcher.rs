// rotasi/watcher.rs — Siklus hidup watcher & loop pemantauan kuota realtime
use super::*;
use super::policy::*;
use super::standby::*;

// ---------- watcher ----------

pub fn start(model: &str) -> Result<String, String> {
    let model = canonical_model(model);
    if model.is_empty() {
        return Err(String::from("model belum dipilih - pilih GLM-5.4 atau GLM-5.3-Flash."));
    }
    if !MODEL_LIST.contains(&model.as_str()) {
        return Err(format!("model \"{}\" tidak dikenal (pilihan: {}).", model, MODEL_LIST.join(", ")));
    }
    // dua pengganti otomatis jalan bersamaan akan saling menimpa credentials - tolak.
    if let Some(pid) = daemon_pid() {
        return Err(format!(
            "daemon lama masih berjalan (PID {}) - hentikan dulu dengan \"zr stop\", baru rotasi otomatis bisa menyala.",
            pid
        ));
    }
    ubah_setelan(|s| {
        s.enable = true;
        s.model = model.clone();
    });
    bersihkan_manual_hold();
    hentikan_watcher();
    crate::hosthook::pastikan_file();

    let s = setelan_aktif();
    let status = Arc::new(Mutex::new(Status {
        model: model.clone(),
        threshold: s.threshold_percent,
        check_sec: s.check_sec,
        started_at_ms: logging::now_ms(),
        last: ganti_terakhir(),
        ..Default::default()
    }));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let rx_siaga = rx.clone();
    let st2 = status.clone();
    let st_siaga = status.clone();
    tokio::spawn(loop_siaga_latar(rx_siaga, st_siaga));
    tokio::spawn(loop_watcher(rx, st2));
    *WATCHER.lock().unwrap() = Some(WatcherHandle { stop: tx, status });
    Ok(format!(
        "[ROTASI] Aktif - model {} TERKUNCI - pindah akun saat sisa <={:.0}% - cek tiap {:.0} dtk (menu [7] untuk atur).",
        model, s.threshold_percent, s.check_sec
    ))
}

/// Matikan watcher + simpan enable=false (pilihan menu "nonaktifkan").
pub fn matikan() {
    hentikan_watcher();
    ubah_setelan(|s| s.enable = false);
    logging::log_info_quiet("[ROTASI] Dimatikan - kuota tidak lagi dipantau otomatis.");
}

/// Matikan watcher saat proses menu keluar (setelan tidak diubah - sesi
/// berikutnya menyalakan lagi bila masih enable).
pub fn hentikan_watcher() {
    if let Some(h) = WATCHER.lock().unwrap().take() {
        let _ = h.stop.send(true);
    }
}

/// PID daemon lama bila masih hidup (tidak boleh bertabrakan dengan rotasi).
fn daemon_pid() -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(cfg::pid_path()).ok()?.trim().parse().ok()?;
    if pid != 0 && zproc::pid_alive(pid) {
        Some(pid)
    } else {
        None
    }
}


/// Tegakkan model terkunci di ZCode hidup (dipakai pasca-switch & tick):
/// baca label selector model, bila meleset klik item model lewat dropdown
/// (jalur resmi aplikasi). true = label sudah/berhasil sesuai target.
pub(super) async fn tegakkan_model(sekarang: &str) -> Option<bool> {
    if !zproc::is_zcode_running() {
        return None; // ZCode mati - nanti ditegakkan setelah menyala
    }
    let port = hotsw::discover_debug_port().await?;
    // Jangan pernah mengganggu atau menutup dropdown saat pengguna sedang membukanya!
    if hotsw::ui_is_model_menu_open(port).await {
        return None;
    }
    let Some(label) = hotsw::ui_selected_model(port).await else {
        // Tidak ada chat aktif / selector belum muncul — jangan klik sembarangan
        return None;
    };
    let lc = label.trim().to_ascii_lowercase();
    if lc == "select model" || is_custom_provider_label(&label) {
        return None;
    }
    if hotsw::model_of_label(&label).eq_ignore_ascii_case(sekarang) {
        return Some(true);
    }
    let ok = hotsw::ui_switch_model(port, sekarang).await;
    if ok {
        logging::log_info_quiet(&format!("[ROTASI] Model diterapkan ulang: {} (label sebelumnya \"{}\").", sekarang, label));
    }
    Some(ok)
}

/// Pasca-pergantian: pastikan model terkunci benar-benar dipakai ZCode
/// (maksimal 3 percobaan, beri jeda render UI).
pub(super) async fn paksa_model_pasca_switch(model: &str) -> bool {
    for _ in 0..3u32 {
        if let Some(ok) = tegakkan_model(model).await {
            if ok {
                return true;
            }
        }
        zproc::sleep_ms(400).await;
    }
    false
}

/// Poll kuota akun AKTIF untuk model terkunci (API resmi) + tulis meta.
/// Return (nama, persen model terkunci, HTTP status).
pub(super) async fn cek_aktif(s: &Setelan) -> (String, Option<f64>, u16) {
    let Some((nama, _)) = store::detect_active_account() else {
        return (String::new(), None, 0);
    };
    let Ok(acc) = store::load_account(&nama) else {
        return (nama, None, 0);
    };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    // deviceMid milik akun aktif (wajib: tawaran plan di-provision per device)
    let mid = crate::device::ensure_for_account(&nama, &acc.meta).device_mid;
    let (st, bal) = net::fetch_account_balance_with_mid(&jwt, &mid).await;
    if st == 200 {
        if let Some(b) = &bal {
            taillog::set_last_balance(Some(b.clone()));
            patch_meta_dari_balance(&nama, b);
        }
        let pct = bal.as_ref().and_then(|b| persen_model_dari_balance(b, &s.model));
        return (nama, pct, st);
    }
    // Saat sinyal lambat / gagal (st != 200), kembalikan nilai terakhir dari meta
    // sebagai fallback informasi tetapi status HTTP tetap `st` (bukan 200)
    let pct_meta = persen_model_dari_meta(&acc.meta, &s.model);
    (nama, pct_meta, st)
}

pub(super) fn patch_meta_dari_balance(nama: &str, b: &taillog::Balance) {
    let _ = (|| -> Option<()> {
        let mp = store::account_dir(nama).join("meta.json");
        let m: Map<String, Value> = serde_json::from_str(&std::fs::read_to_string(mp).ok()?).ok()?;
        let patch = taillog::meta_patch_balance(&m, b);
        store::save_account_meta(nama, &patch);
        Some(())
    })();
}

/// Segarkan kuota akun LAIN secara BERTAHAP di task latar: hanya yang
/// datanya lebih tua dari TTL (balanceMaxAgeMin).
async fn cicil_kuota_lain(aktif: &str, cursor: &mut usize) -> bool {
    let names = store::list_account_names();
    if names.len() < 2 {
        return false;
    }
    let ttl_ms = (cfg::cfg().balance_max_age_min * 60.0 * 1000.0) as i64;
    let now = logging::now_ms();
    for i in 0..names.len() {
        let idx = (*cursor + i) % names.len();
        let n = &names[idx];
        if n == aktif {
            continue;
        }
        let basi = store::load_account(n)
            .map(|a| {
                a.meta
                    .get("lastBalanceAt")
                    .and_then(|v| v.as_str())
                    .and_then(store::parse_iso_ms)
                    .map_or(true, |t| now - t >= ttl_ms)
            })
            .unwrap_or(true);
        if basi {
            *cursor = (idx + 1) % names.len();
            cmds_basic::fetch_and_patch_balance(n.clone()).await;
            return true;
        }
    }
    false
}

/// Teks alasan pergantian proaktif sesuai ambang (0% = habis sungguhan).
fn alasan_ambang(s: &Setelan) -> String {
    if s.threshold_percent <= 0.0 {
        format!("kuota {} HABIS (0%)", s.model)
    } else {
        format!("sisa kuota {} mencapai ambang <={:.0}%", s.model, s.threshold_percent)
    }
}

/// Task latar belakang khusus untuk menyiapkan kolam akun siaga (`spare-pool.json`),
/// memasang hook failover, dan mencicil kuota akun lain — terpisah penuh dari
/// `loop_watcher` agar pengamat realtime tidak pernah tertahan oleh panggilan HTTP lambat.
async fn loop_siaga_latar(mut rx: tokio::sync::watch::Receiver<bool>, status: Arc<Mutex<Status>>) {
    let mut cursor_cicil: usize = 0;
    let mut failover_terakhir = String::new();
    loop {
        if !*logging::RESTARTING.lock().unwrap() {
            let s = setelan_aktif();
            if s.enable && !s.model.is_empty() {
                crate::hosthook::pastikan_file();
                let spare = segarkan_kolam_siaga(&s).await;
                let laporan = hotsw::pasang_failover_host(spare.clone()).await;
                {
                    let mut st = status.lock().unwrap();
                    st.failover = laporan.clone();
                }
                let jml_siaga = kolam_siaga().lock().unwrap().len();
                let baris = if spare.as_deref().map_or(false, |t| !t.is_empty()) {
                    format!("[FAILOVER] {} (kolam siaga: {} akun)", laporan, jml_siaga)
                } else {
                    format!("[FAILOVER] {} (tanpa token cadangan)", laporan)
                };
                if baris != failover_terakhir {
                    failover_terakhir = baris.clone();
                    logging::log_info_quiet(&baris);
                }

                let aktif = store::detect_active_account().map(|(n, _)| n).unwrap_or_default();
                if cicil_kuota_lain(&aktif, &mut cursor_cicil).await {
                    status.lock().unwrap().cicil += 1;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(6000)) => {}
            _ = rx.changed() => {
                if *rx.borrow() { break; }
            }
        }
    }
}

/// Proses kegagalan model di log:
/// Ketika baris kegagalan adalah bukti eksplisit kuota habis / blokir akun
/// (`kuota == true`), SEGERA ganti akun dalam 0ms TANPA menunggu `cek_aktif`
/// ke server (karena saat sinyal lambat `cek_aktif` bisa timeout dan membuat
/// sesi terhenti). Untuk kegagalan jenis lain, baru cek apakah token ditolak
/// server (401/403).
async fn proses_kegagalan_log(
    lines: &[String],
    s: &Setelan,
    status: &Arc<Mutex<Status>>,
    fail_terakhir: &mut (u64, i64),
    now: i64,
) -> Option<String> {
    let Some(line) = lines
        .iter()
        .rev()
        .find(|l| gagal_karena_kuota(l) || taillog::is_fail_line(l).is_some())
    else {
        return None;
    };
    let h = hash_line(line);
    if fail_terakhir.0 == h && now - fail_terakhir.1 < HABIS_KESEPAKAT_MS {
        return None;
    }
    *fail_terakhir = (h, now);
    let kuota = gagal_karena_kuota(line);
    let pola = taillog::is_fail_line(line).unwrap_or_else(|| String::from("quota-error"));

    if kuota {
        // Kegagalan kuota eksplisit di log -> pindah SEKETIKA (0ms) tanpa
        // bergantung pada cek_aktif ke server!
        let nama_aktif = store::detect_active_account().map(|(n, _)| n).unwrap_or_default();
        if !nama_aktif.is_empty() {
            tandai_meta_habis(&nama_aktif, &s.model);
        }
        {
            let mut st = status.lock().unwrap();
            if !nama_aktif.is_empty() {
                st.aktif = nama_aktif;
            }
            st.aktif_percent = Some(0.0);
            st.warning = String::from("kuota habis terdeteksi di log - langsung ganti akun");
        }
        let alasan = format!("server menolak request (kuota {} habis / diblokir di log)", s.model);
        let hasil = coba_rotasi(
            status,
            s,
            &CobaOpsi {
                alasan: alasan.clone(),
                reaktif: true,
                paksa: false,
                kering: false,
                mid_stream: false,
            },
        )
        .await;
        if let Err(e) = hasil {
            if e.contains("rotasi lain sedang berjalan") {
                return Some(alasan);
            }
        }
        return None;
    }

    // Bukan error kuota eksplisit -> cek apakah token akun aktif mati (401/403)
    let (nama_aktif, pct, http) = cek_aktif(s).await;
    {
        let mut st = status.lock().unwrap();
        if !nama_aktif.is_empty() {
            st.aktif = nama_aktif.clone();
        }
        if http == 200 && pct.is_some() {
            st.aktif_percent = pct;
        }
    }
    if http == 401 || http == 403 {
        let alasan = format!("token akun aktif ditolak server (HTTP {})", http);
        let hasil = coba_rotasi(
            status,
            s,
            &CobaOpsi {
                alasan: alasan.clone(),
                reaktif: true,
                paksa: false,
                kering: false,
                mid_stream: false,
            },
        )
        .await;
        if let Err(e) = hasil {
            if e.contains("rotasi lain sedang berjalan") {
                return Some(alasan);
            }
        }
    } else {
        // Turn mati karena 401 "Provider authentication failed" padahal token
        // akun aktif SEHAT (HTTP 200) -> 401 bersifat sesaat (mis. header dari
        // hook lama / token belum tersinkron). Jangan biarkan sesi berhenti:
        // lanjutkan turn otomatis di akun yang sama.
        let turn_mati_auth = lines
            .iter()
            .any(|l| l.contains("\"event\":\"turn.failed\"") && gagal_auth(l));
        if turn_mati_auth && http == 200 {
            if klaim_jatah_resume(now) {
                let nama_log = nama_aktif.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    if let Some(port) = hotsw::discover_debug_port().await {
                        let hasil = hotsw::lanjutkan_turn_ex(port, true).await;
                        logging::log_info_quiet(&format!(
                            "[ROTASI] Turn mati karena 401 (auth_failed) tapi token \"{}\" sehat -> auto-continue: {}",
                            nama_log, hasil
                        ));
                    }
                });
            }
            return None;
        }
        let tetap = String::from(
            "bukan kegagalan kuota (pembatalan pengguna / batas konkurensi / gangguan sesaat) - ditangani retry internal",
        );
        status.lock().unwrap().warning = format!("kegagalan model terdeteksi - akun TIDAK diganti: {}", tetap);
        logging::log_info_quiet(&format!(
            "[ROTASI] Kegagalan model di log ({}) - akun \"{}\" TETAP dipakai: {}.",
            pola,
            if nama_aktif.is_empty() { "?" } else { &nama_aktif },
            tetap
        ));
    }
    None
}

async fn loop_watcher(mut rx: tokio::sync::watch::Receiver<bool>, status: Arc<Mutex<Status>>) {
    let mut last_slow = 0i64;
    let mut last_ui_banner_cek = 0i64;
    let mut last_auto_resume_ms = 0i64;
    let mut last_banner_verif = 0i64;
    let mut last_zcode_probe_ms = 0i64;
    let mut zcode_was_running = false;
    let mut boot_model_enforce_until = 0i64;
    let mut last_boot_model_cek = 0i64;
    let mut fail_terakhir: (u64, i64) = (0, 0);
    let mut aktivitas_model: i64 = 0;
    let mut model_gagal: u32 = 0;
    let mut bal_log_terakhir: i64 = 0;
    let mut pct_sumber_ms: i64 = 0;
    let mut fetch_terakhir: i64 = 0;
    let mut butuh_cek = true; // langsung cek kuota saat pertama kali hidup
    let mut antrian_reaktif: Option<(String, i64)> = None;
    // Plafon estimasi kuota lokal (mengatasi API /billing/balance ZCode yang telat update 10-25 dtk)
    // Bentuk: (nama_akun, persen_estimasi_lokal, last_burn_ms)
    let mut plafon_lokal: Option<(String, f64, i64)> = None;

    // Saat watcher mulai, pastikan active-token.json terisi token akun aktif saat ini
    if let Some((nama_awal, _)) = store::detect_active_account() {
        if let Ok(acc) = store::load_account(&nama_awal) {
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            if !jwt.is_empty() {
                crate::hosthook::tulis_active_token(&nama_awal, &jwt);
            }
        }
    }

    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(GRANULE_MS)) => {}
            _ = rx.changed() => {
                if *rx.borrow() { break; }
            }
        }
        if *logging::RESTARTING.lock().unwrap() {
            continue;
        }
        let s = setelan_aktif();
        if !s.enable || s.model.is_empty() {
            continue;
        }
        let now = logging::now_ms();

        // ---- 0) SINKRONISASI INSTAN DARI ZR-HOOK.CJS (IN-FLIGHT SWAP) ----
        if sinkron_hook_swap(&status, &s).await {
            plafon_lokal = None;
            pct_sumber_ms = now;
            fetch_terakhir = now;
            butuh_cek = true;
            continue;
        }

        // ---- 1) DETAK CEPAT (150ms): ekor log - event-driven, murah, lokal ----
        let lines = taillog::read_log_appends();
        taillog::scan_for_balance(&lines);
        let mut ada_event_model = false;
        let mut ada_start_request = false;
        let mut jml_stream_selesai = 0u32;
        let mut total_burn_lokal = 0.0f64;
        for line in &lines {
            if line_aktivitas_model(line) {
                aktivitas_model = now;
                ada_event_model = true;
            }
            if line_mulai_request(line) {
                ada_start_request = true;
            }
            if line_selesai_stream(line) {
                jml_stream_selesai += 1;
            }
            total_burn_lokal += estimasi_burn_baris(line);
        }

        // Estimasi pengurangan kuota REALTIME di lokal: karena API billing/balance
        // ZCode sering terlambat 10-25 detik saat sesi panjang, setiap request yang
        // mulai/selesai langsung mengurangi plafon kuota lokal agar ambang 10%
        // terdeteksi SEKETIKA tanpa menunggu API ZCode yang telat!
        if total_burn_lokal > 0.0 {
            let mut st = status.lock().unwrap();
            let nama_kini = st.aktif.clone();
            if let Some(p) = st.aktif_percent {
                let est = (p - total_burn_lokal).max(0.0);
                st.aktif_percent = Some(est);
                if !nama_kini.is_empty() {
                    plafon_lokal = Some((nama_kini, est, now));
                }
            }
        }

        // ---- 2) PALING URGENT: kegagalan kuota/blokir di log -> 0ms switch ----
        if let Some(antre) =
            proses_kegagalan_log(&lines, &s, &status, &mut fail_terakhir, now).await
        {
            antrian_reaktif = Some((antre, now));
        }
        if let Some((alasan_antri, saat_antri)) = antrian_reaktif.clone() {
            if now - saat_antri < 15_000 {
                let hasil_antri = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: alasan_antri.clone(),
                        reaktif: true,
                        paksa: false,
                        kering: false,
                        mid_stream: false,
                    },
                )
                .await;
                if hasil_antri.is_ok() {
                    antrian_reaktif = None;
                    plafon_lokal = None;
                } else if let Err(e) = &hasil_antri {
                    if !e.contains("rotasi lain sedang berjalan") {
                        antrian_reaktif = None;
                    }
                }
            } else {
                antrian_reaktif = None;
            }
        }

        // ---- 3) MID-STREAM / PROACTIVE SWITCH SAAT REQUEST DIMULAI ATAU SELESAI ----
        if ada_start_request || jml_stream_selesai > 0 || total_burn_lokal > 0.0 {
            let pct_kini = status.lock().unwrap().aktif_percent;
            let gate_mid = s.threshold_percent.max(MID_STREAM_PCT);
            if pct_kini.map_or(false, |p| p <= gate_mid) {
                logging::log_info_quiet(&format!(
                    "[ROTASI] Aktivitas model saat sisa {} tinggal {:.1}% (<= {:.0}%) - pindah SEKARANG tanpa memutus sesi.",
                    s.model,
                    pct_kini.unwrap_or(0.0),
                    gate_mid
                ));
                if let Ok(Some(_)) = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: format!(
                            "sisa {} tinggal <={:.0}% saat turn berjalan",
                            s.model, gate_mid
                        ),
                        reaktif: false,
                        paksa: false,
                        kering: false,
                        mid_stream: true,
                    },
                )
                .await
                {
                    plafon_lokal = None;
                }
            }
        }

        // ---- 4) REALTIME DARI LOG BALANCE APLIKASI SENDIRI ----
        if let Some(b) = taillog::last_balance() {
            if b.at > bal_log_terakhir {
                let baru = b.clone();
                bal_log_terakhir = b.at;
                if b.at > pct_sumber_ms {
                    if let Some(p_srv) = persen_model_dari_balance(&baru, &s.model) {
                        let nama_kini = status.lock().unwrap().aktif.clone();
                        let p_eff = match &plafon_lokal {
                            Some((n, p_lok, t_burn))
                                if n == &nama_kini && now - *t_burn < 25_000 && p_srv > *p_lok =>
                            {
                                *p_lok
                            }
                            _ => {
                                if !nama_kini.is_empty() {
                                    plafon_lokal = Some((nama_kini, p_srv, now));
                                }
                                p_srv
                            }
                        };
                        status.lock().unwrap().aktif_percent = Some(p_eff);
                        pct_sumber_ms = b.at;
                        if p_eff <= s.threshold_percent {
                            if let Ok(Some(_)) = coba_rotasi(
                                &status,
                                &s,
                                &CobaOpsi {
                                    alasan: alasan_ambang(&s),
                                    reaktif: false,
                                    paksa: false,
                                    kering: false,
                                    mid_stream: false,
                                },
                            )
                            .await
                            {
                                plafon_lokal = None;
                            }
                        }
                    }
                }
            }
        }

        // ---- 5) VERIFIKASI KUOTA SECEPATNYA PASCA EVENT MODEL ----
        if ada_event_model {
            butuh_cek = true;
        }
        if butuh_cek
            && now - fetch_terakhir >= FETCH_DEBOUNCE_MS
            && now - pct_sumber_ms >= LOG_BAL_SEGAR_MS
        {
            fetch_terakhir = now;
            let (nama_aktif, pct, http) = cek_aktif(&s).await;
            if http == 200 {
                butuh_cek = false;
                pct_sumber_ms = now;
                let pct_eff = pct.map(|p_srv| match &plafon_lokal {
                    Some((n, p_lok, t_burn))
                        if n == &nama_aktif && now - *t_burn < 25_000 && p_srv > *p_lok =>
                    {
                        *p_lok
                    }
                    _ => {
                        if !nama_aktif.is_empty() {
                            plafon_lokal = Some((nama_aktif.clone(), p_srv, now));
                        }
                        p_srv
                    }
                });
                {
                    let mut st = status.lock().unwrap();
                    if !nama_aktif.is_empty() {
                        st.aktif = nama_aktif.clone();
                    }
                    if pct_eff.is_some() {
                        st.aktif_percent = pct_eff;
                    }
                }
                if pct_eff.map_or(false, |p| p <= s.threshold_percent) {
                    if let Ok(Some(_)) = coba_rotasi(
                        &status,
                        &s,
                        &CobaOpsi {
                            alasan: alasan_ambang(&s),
                            reaktif: false,
                            paksa: false,
                            kering: false,
                            mid_stream: false,
                        },
                    )
                    .await
                    {
                        plafon_lokal = None;
                    }
                }
            } else if http == 401 || http == 403 {
                butuh_cek = false;
                if let Ok(Some(_)) = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: format!("token akun aktif ditolak server (HTTP {})", http),
                        reaktif: true,
                        paksa: false,
                        kering: false,
                        mid_stream: false,
                    },
                )
                .await
                {
                    plafon_lokal = None;
                }
            } else {
                // Sinyal lambat / gagal (http == 0): JANGAN hapus st.aktif_percent
                // menjadi None dan JANGAN matikan butuh_cek agar dicoba ulang 1.5 dtk lagi!
                let perlu_rotasi = {
                    let mut st = status.lock().unwrap();
                    if !nama_aktif.is_empty() {
                        st.aktif = nama_aktif;
                    }
                    if st.aktif_percent.is_none() {
                        st.aktif_percent = pct;
                    }
                    st.aktif_percent.map_or(false, |p| p <= s.threshold_percent)
                };
                if perlu_rotasi {
                    if let Ok(Some(_)) = coba_rotasi(
                        &status,
                        &s,
                        &CobaOpsi {
                            alasan: alasan_ambang(&s),
                            reaktif: false,
                            paksa: false,
                            kering: false,
                            mid_stream: false,
                        },
                    )
                    .await
                    {
                        plafon_lokal = None;
                    }
                }
            }
        }

        // ---- 6) SAFETY NET DOM: deteksi banner kuota habis / 401 langsung di UI ----
        if now - last_ui_banner_cek >= 1500 && zproc::is_zcode_running() {
            last_ui_banner_cek = now;
            if let Some(port) = hotsw::discover_debug_port().await {
                let jenis = hotsw::jenis_banner_ui(port).await;
                if jenis == "auth" {
                    // "Provider authentication failed" (401): token akun aktif dicek
                    // dulu. Sehat -> 401 hanya sesaat (mis. header hook lama) -> cukup
                    // lanjutkan turn; ditolak -> ganti akun (auto-continue ikut jalan).
                    if now - last_auto_resume_ms >= 12_000 {
                        last_auto_resume_ms = now;
                        let (nama_a, pct_a, http_a) = cek_aktif(&s).await;
                        if http_a == 401 || http_a == 403 {
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Banner 401 di UI & token \"{}\" ditolak server (HTTP {}) - ganti akun & lanjutkan turn.",
                                nama_a, http_a
                            ));
                            if let Ok(Some(_)) = coba_rotasi(
                                &status,
                                &s,
                                &CobaOpsi {
                                    alasan: format!("token akun aktif ditolak server (HTTP {})", http_a),
                                    reaktif: true,
                                    paksa: false,
                                    kering: false,
                                    mid_stream: false,
                                },
                            )
                            .await
                            {
                                plafon_lokal = None;
                            }
                        } else if pct_a.map_or(true, |p| p > s.threshold_percent) {
                            let hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Banner 401 di UI, token \"{}\" sehat (HTTP {}) -> auto-continue: {}",
                                nama_a, http_a, hasil_lanjut
                            ));
                        } else {
                            let _ = coba_rotasi(
                                &status,
                                &s,
                                &CobaOpsi {
                                    alasan: format!("banner 401 + sisa {} di bawah ambang", s.model),
                                    reaktif: true,
                                    paksa: false,
                                    kering: false,
                                    mid_stream: false,
                                },
                            )
                            .await;
                            plafon_lokal = None;
                        }
                    }
                } else if jenis == "quota" {
                    let (baru_ganti, akun_sehat, nama_kini, pct_kini) = {
                        let st = status.lock().unwrap();
                        let bg = st.last.as_ref().map_or(false, |l| now - l.at_ms < 20_000);
                        let sehat = st.aktif_percent.map_or(false, |p| p > s.threshold_percent + 5.0);
                        (bg, sehat, st.aktif.clone(), st.aktif_percent.unwrap_or(100.0))
                    };
                    if baru_ganti && akun_sehat {
                        // Akun baru (100%) sudah aktif, namun banner kuota dari akun
                        // sebelumnya masih tampil di layar -> langsung lanjutkan turn!
                        if now - last_auto_resume_ms >= 6000 {
                            last_auto_resume_ms = now;
                            let hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Banner kuota masih tampil pasca-switch ke {} ({:.0}%) -> auto-continue: {}",
                                nama_kini, pct_kini, hasil_lanjut
                            ));
                        }
                    } else {
                        // Banner kuota di UI bisa BASI: itu sisa kegagalan akun LAMA
                        // yang panelnya masih terbuka, bukan keadaan akun aktif
                        // sekarang. Percaya buta membuat rotator mencleng ke akun
                        // berikutnya tiap ~20 dtk (churn). Konfirmasi dulu kuota akun
                        // aktif ke server (maks tiap 6 dtk selama banner bertahan);
                        // ganti hanya bila server juga bilang di bawah ambang.
                        if now - last_banner_verif >= 6_000 {
                            last_banner_verif = now;
                            let (nama_a, pct_a, http_a) = cek_aktif(&s).await;
                            let sehat = http_a == 200
                                && pct_a.map_or(false, |p| p > s.threshold_percent);
                            if sehat {
                                logging::log_info_quiet(&format!(
                                    "[ROTASI] Banner kuota di UI basi -- akun \"{}\" masih {:.0}% terkonfirmasi server; banner diabaikan.",
                                    nama_a,
                                    pct_a.unwrap_or(0.0)
                                ));
                            } else {
                                logging::log_info_quiet(
                                    "[ROTASI] Banner kuota habis di UI (terkonfirmasi server) - langsung ganti akun.",
                                );
                                last_auto_resume_ms = now;
                                if let Ok(Some(_)) = coba_rotasi(
                                    &status,
                                    &s,
                                    &CobaOpsi {
                                        alasan: format!("banner kuota {} habis tampil di UI", s.model),
                                        reaktif: true,
                                        paksa: false,
                                        kering: false,
                                        mid_stream: false,
                                    },
                                )
                                .await
                                {
                                    plafon_lokal = None;
                                }
                            }
                        }
                    }
                }
            }
        }

        // ---- 6b) SAAT ZCODE BARU DIBUKA (MANUAL ATAU VIA TOMBOL): SEGERA PILIH MODEL TERKUNCI ----
        // Tanpa ini, saat ZCode baru dibuka (menampilkan "Choose model"), watcher
        // sebelumnya harus menunggu hingga interval `check_sec` (40+ dtk) sebelum
        // memanggil `tegakkan_model`. Begitu transisi mati -> menyala terdeteksi,
        // langsung tegakkan model terkunci tiap 1.2 dtk selama fase boot (maks 25 dtk).
        if now - last_zcode_probe_ms >= 1000 {
            last_zcode_probe_ms = now;
            let running_now = zproc::is_zcode_running();
            if running_now && !zcode_was_running {
                hotsw::clear_cached_debug_port();
                boot_model_enforce_until = now + 25_000;
                last_boot_model_cek = 0;
                status.lock().unwrap().model_ok = false;
            } else if !running_now && zcode_was_running {
                hotsw::clear_cached_debug_port();
                boot_model_enforce_until = 0;
                status.lock().unwrap().model_ok = false;
            }
            zcode_was_running = running_now;
        }
        if boot_model_enforce_until > 0 {
            if now >= boot_model_enforce_until || !zcode_was_running {
                boot_model_enforce_until = 0;
            } else if now - last_boot_model_cek >= 1200 {
                last_boot_model_cek = now;
                if let Some(true) = tegakkan_model(&s.model).await {
                    model_gagal = 0;
                    status.lock().unwrap().model_ok = true;
                    boot_model_enforce_until = 0;
                }
            }
        }

        // ---- 7) DETAK PEMANTAUAN BERKALA (ADAPTIF) ----
        let busy = aktivitas_model > 0 && now - aktivitas_model < BUSY_WINDOW_MS;
        let sisa_kini = status.lock().unwrap().aktif_percent;
        let interval_eff_ms = if sisa_kini.map_or(false, |p| p < 15.0) {
            KRITIS_POLL_MS
        } else if sisa_kini.map_or(false, |p| p < 30.0) {
            MENIPIS_POLL_MS
        } else if busy {
            BUSY_POLL_MS
        } else {
            (s.check_sec * 1000.0) as i64
        };
        if now - last_slow >= interval_eff_ms {
            last_slow = now;
            status.lock().unwrap().dicek += 1;

            // 1) kuota akun aktif (model terkunci)
            let (nama_aktif, pct, http) = cek_aktif(&s).await;
            let pct_eff = pct.map(|p_srv| match &plafon_lokal {
                Some((n, p_lok, t_burn))
                    if n == &nama_aktif && now - *t_burn < 25_000 && p_srv > *p_lok =>
                {
                    *p_lok
                }
                _ => {
                    if http == 200 && !nama_aktif.is_empty() {
                        plafon_lokal = Some((nama_aktif.clone(), p_srv, now));
                    }
                    p_srv
                }
            });
            {
                let mut st = status.lock().unwrap();
                if !nama_aktif.is_empty() {
                    st.aktif = nama_aktif.clone();
                }
                if http == 200 && pct_eff.is_some() {
                    st.aktif_percent = pct_eff;
                    st.warning = String::new();
                } else if st.aktif_percent.is_none() {
                    st.aktif_percent = pct_eff;
                }
                if http == 401 || http == 403 {
                    st.warning = format!("token akun aktif ditolak server (HTTP {})", http);
                }
            }
            // cek_aktif tak bisa menanyakan kuota akun yang tidak tersimpan;
            // sisa kuotanya tetap dipantau dari log aplikasi (langkah 4).
            if matches!(store::deteksi_aktif(), store::DeteksiAktif::TakTersimpan) {
                status.lock().unwrap().warning = format!(
                    "ZCode login dengan akun yang tidak ada di daftar tersimpan. Rotasi tetap pindah ke akun tersimpan saat sisa kuota {} <={:.0}%.",
                    s.model, s.threshold_percent
                );
            }
            if http == 401 || http == 403 {
                let _ = coba_rotasi(
                    &status,
                    &s,
                    &CobaOpsi {
                        alasan: format!("token akun aktif ditolak server (HTTP {})", http),
                        reaktif: true,
                        paksa: false,
                        kering: false,
                        mid_stream: false,
                    },
                )
                .await;
                continue;
            }

            // 2) model terkunci masih dipakai ZCode?
            match tegakkan_model(&s.model).await {
                Some(true) => {
                    model_gagal = 0;
                    status.lock().unwrap().model_ok = true;
                }
                Some(false) => {
                    model_gagal += 1;
                    status.lock().unwrap().model_ok = false;
                    if model_gagal >= 2 {
                        model_gagal = 0;
                        let _ = coba_rotasi(
                            &status,
                            &s,
                            &CobaOpsi {
                                alasan: format!("model {} tidak bisa dipakai di akun aktif", s.model),
                                reaktif: true,
                                paksa: false,
                                kering: false,
                                mid_stream: false,
                            },
                        )
                        .await;
                        continue;
                    }
                }
                None => {}
            }

            // 3) ambang batas (BACKSTOP): kuota <= ambang -> pindah
            let _ = coba_rotasi(
                &status,
                &s,
                &CobaOpsi {
                    alasan: alasan_ambang(&s),
                    reaktif: false,
                    paksa: false,
                    kering: false,
                    mid_stream: false,
                },
            )
            .await;
        }
    }
}

