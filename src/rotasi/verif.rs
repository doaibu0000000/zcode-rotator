// rotasi/verif.rs — Perintah verifikasi & diagnosa rotasi (zr __rotasi-verif / __lanjut)
use super::*;
use super::policy::*;
use super::standby::*;
use super::watcher::*;

// ---------- tampilan menu ----------
// (dipindah ke menu.rs — kotak menu menggambar status rotasi sendiri dari
// setelan_aktif()/status_snapshot()/ganti_terakhir() yang publik di sini)

// ---------- perintah verifikasi tersembunyi: zr __rotasi-verif ----------

/// Verifikasi end-to-end rotasi otomatis (REA + penguji penerimaan):
///   zr __rotasi-verif [--dry-run] [--paksa] [model]
/// --dry-run : tampilkan KEPUTUSAN pemilihan saja (tanpa mengubah apa pun)
/// --paksa   : jalankan satu siklus rotasi lengkap sekarang walau kuota
///             aktif masih sehat (simulasi "akun aktif turun di bawah ambang")
/// Bukti yang dicetak: akun aktif & kuota model sebelum, keputusan, akun
/// sesudah, label model sebelum/sesudah (model terkunci), dan daftar pane
/// percakapan sebelum/sesudah (chat utuh).
/// Hasil juga ditulis ke file ZR_DIAG_OUT bila diisi (binary GUI-subsystem
/// yang dijalankan tanpa console induk membuang stdout ke NUL).
pub async fn cmd_verif(args: &[String]) {
    let kering = args.iter().any(|a| a == "--dry-run");
    let paksa = args.iter().any(|a| a == "--paksa");
    let model = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| setelan_aktif().model)
        .trim()
        .to_string();
    let model = if model.is_empty() { String::from("GLM-5.3-Flash") } else { model };
    let mut keluaran: Vec<String> = Vec::new();
    let vout = |keluaran: &mut Vec<String>, s: String| {
        outln(&s);
        keluaran.push(s);
    };

    let s = Setelan { enable: true, model: model.clone(), threshold_percent: setelan_aktif().threshold_percent, check_sec: setelan_aktif().check_sec };
    crate::hosthook::pastikan_file();
    let spare_tok = segarkan_kolam_siaga(&s).await;
    let info_failover = hotsw::pasang_failover_host(spare_tok).await;
    let jml_siaga = kolam_siaga().lock().unwrap().len();

    let status = Arc::new(Mutex::new(Status {
        model: model.clone(),
        threshold: s.threshold_percent,
        started_at_ms: logging::now_ms(),
        ..Default::default()
    }));

    let port = hotsw::discover_debug_port().await;
    let label_sebelum = match port {
        Some(p) => hotsw::ui_selected_model(p).await,
        None => None,
    };
    let sesi_sebelum = match port {
        Some(p) => hotsw::ui_open_session_ids(p).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let (aktif_sebelum, pct_sebelum, http) = cek_aktif(&s).await;
    status.lock().unwrap().aktif_percent = pct_sebelum;

    vout(&mut keluaran, String::from("================== VERIFIKASI ROTASI OTOMATIS =================="));
    vout(&mut keluaran, format!("  Model terkunci : {}", model));
    vout(&mut keluaran, format!("  Akun aktif     : {} (kuota {} = {})",
        if aktif_sebelum.is_empty() { "?" } else { &aktif_sebelum },
        model,
        pct_sebelum.map_or("?".into(), |p| format!("{:.0}%", p))));
    vout(&mut keluaran, format!("  HTTP cek       : {}", http));
    vout(&mut keluaran, format!("  Failover host  : {} (kolam siaga 0ms: {} akun)", info_failover, jml_siaga));
    vout(&mut keluaran, format!("  Label model UI : {}", label_sebelum.as_deref().unwrap_or("-")));
    vout(&mut keluaran, format!("  Pane percakapan terbuka: {} sesi", sesi_sebelum.len()));

    if kering {
        vout(&mut keluaran, String::from("  [dry-run] keputusan pemilihan (dari cache meta):"));
        let names = store::list_account_names();
        let left = daftar_ditinggal();
        let persen_fn = |n: &str| -> Option<f64> {
            store::load_account(n).ok().and_then(|a| persen_model_dari_meta(&a.meta, &model))
        };
        let kand = urutan_kandidat(&aktif_sebelum, s.threshold_percent, &names, &persen_fn, &left, logging::now_ms());
        for (i, k) in kand.iter().enumerate().take(5) {
            vout(&mut keluaran, format!(
                "    {}. {} ({} {} {})",
                i + 1,
                k.nama,
                model,
                k.persen.map_or("?".into(), |p| format!("{:.0}%", p)),
                if k.persen.map_or(false, |p| p <= s.threshold_percent) { "- di bawah ambang" } else { "" }
            ));
        }
        if kand.is_empty() {
            vout(&mut keluaran, String::from("    (tidak ada kandidat - semua dijaga histeresis / akun aktif satu-satunya)"));
        }
    vout(&mut keluaran, String::from("============================================================="));
        tulis_keluaran_verif(&keluaran);
        return;
    }

    let o = CobaOpsi {
        alasan: if paksa { String::from("verifikasi (paksa satu siklus)") } else { String::from("verifikasi (kuota di bawah ambang)") },
        reaktif: false,
        paksa,
        kering: false,
        mid_stream: false,
    };
    match coba_rotasi(&status, &s, &o).await {
        Ok(Some(r)) => {
            vout(&mut keluaran, format!(
                "  [OK] Pergantian: {} -> {} (kuota {} {}{})",
                r.from,
                r.to,
                model,
                r.persen.map_or("?".into(), |p| format!("{:.0}%", p)),
                if r.di_bawah_ambang { ", DI BAWAH AMBANG" } else { "" }
            ));
        }
        Ok(None) => vout(&mut keluaran, String::from("  [OK] Tidak perlu pindah - kuota akun aktif masih di atas ambang.")),
        Err(e) => {
            vout(&mut keluaran, format!("  [i] Tidak ada pergantian: {}", e));
            if !paksa {
                vout(&mut keluaran, String::from("      (pakai --paksa untuk mensimulasikan kuota habis & memaksa satu siklus)"));
            }
        }
    }

    // bukti sesudah
    let port2 = hotsw::discover_debug_port().await;
    let label_sesudah = match port2 {
        Some(p) => hotsw::ui_selected_model(p).await,
        None => None,
    };
    let sesi_sesudah = match port2 {
        Some(p) => hotsw::ui_open_session_ids(p).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let (aktif_sesudah, pct_sesudah, _) = cek_aktif(&s).await;
    let berubah = !aktif_sesudah.is_empty() && aktif_sesudah != aktif_sebelum;
    vout(&mut keluaran, String::from("  -- bukti pasca-pergantian --"));
    vout(&mut keluaran, format!("  Akun aktif     : {} (kuota {} = {})",
        if aktif_sesudah.is_empty() { "?" } else { &aktif_sesudah },
        model,
        pct_sesudah.map_or("?".into(), |p| format!("{:.0}%", p))));
    vout(&mut keluaran, format!("  Label model UI : {} (sebelum: {})",
        label_sesudah.as_deref().unwrap_or("-"),
        label_sebelum.as_deref().unwrap_or("-")));
    vout(&mut keluaran, format!("  Pane percakapan: {} sesi (sebelum: {})", sesi_sesudah.len(), sesi_sebelum.len()));
    // verdict: model terkunci harus DIPAKAI ZCode SESUDAH pergantian
    // (ditegakkan otomatis); bila label sebelumnya juga sudah sesuai, itu
    // bukti tambahan "sama persis sebelum-sesudah" (steady-state)
    let model_ok = match &label_sesudah {
        Some(b) => hotsw::model_of_label(b).eq_ignore_ascii_case(&model),
        None => false,
    };
    let stabil = match (&label_sebelum, &label_sesudah) {
        (Some(a), Some(b)) => hotsw::model_of_label(a) == hotsw::model_of_label(b),
        _ => false,
    };
    let chat_utuh = sesi_sebelum.is_empty() || sesi_sesudah.len() >= sesi_sebelum.len();
    vout(&mut keluaran, String::from("  -- verdict --"));
    vout(&mut keluaran, format!("  [{}] Model terkunci DIPAKAI ZCode sesudah pergantian: {}", if model_ok { "PASS" } else { "FAIL" }, model_ok));
    vout(&mut keluaran, format!(
        "  [{}] Label model sama sebelum-sesudah (steady-state): {}{}",
        if stabil { "PASS" } else { "INFO" },
        stabil,
        if stabil { String::new() } else { String::from(" - label sebelumnya pilihan user lain; ditegakkan otomatis oleh rotasi") }
    ));
    vout(&mut keluaran, format!(
        "  [{}] Chat tidak terputus (pane utuh): {}",
        if chat_utuh { "PASS" } else { "FAIL" },
        chat_utuh
    ));
    vout(&mut keluaran, format!(
        "  [INFO] Akun berganti: {} - terpilih sesuai prioritas (penuh dulu -> terbanyak di atas 0%)",
        if berubah { "ya" } else { "tidak" }
    ));
    vout(&mut keluaran, String::from("============================================================="));
    tulis_keluaran_verif(&keluaran);
}

fn tulis_keluaran_verif(lines: &[String]) {
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, format!("{}\n", lines.join("\n")));
        }
    }
}

/// Perintah tersembunyi `zr __rotasi-lanjut [--uji]`: jalankan RESURRECTION
/// turn yang mati karena kuota sekarang, terhadap pane yang terbuka.
/// --uji = mode aman: hanya laporkan APA YANG AKAN dilakukan (guard + teks
/// pesan terakhir), tanpa menulis composer / menekan Enter.
pub async fn cmd_lanjut(args: &[String]) {
    let uji = args.iter().any(|a| a == "--uji");
    let mut keluaran: Vec<String> = Vec::new();
    let Some(port) = hotsw::discover_debug_port().await else {
        outln("[lanjut] kanal debugging ZCode tidak ditemukan.");
        return;
    };
    if uji {
        outln("[lanjut] MODE UJI - tidak ada yang dikirim.");
        let hasil = hotsw::lanjutkan_turn_uji(port).await;
        outln(&format!("[lanjut] {}", hasil));
        if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
            if !p.trim().is_empty() {
                let _ = std::fs::write(&p, hasil);
            }
        }
        return;
    }
    keluaran.push(String::from("[lanjut] menjalankan resurrection ..."));
    let hasil = hotsw::lanjutkan_turn(port).await;
    keluaran.push(format!("[lanjut] {}", hasil));
    for k in &keluaran {
        outln(k);
    }
    if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
        if !p.trim().is_empty() {
            let _ = std::fs::write(&p, keluaran.join("\n"));
        }
    }
}

