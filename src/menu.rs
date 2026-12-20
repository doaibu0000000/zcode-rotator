// menu.rs — menu interaktif (dipakai shortcut Desktop / zr menu)
// Satu proses untuk seluruh sesi: semua aksi responsnya instan, realtime.
// Port cmdMenu dari zcode-rotator.js (kini menggantikan menu ROTATOR.bat —
// proses Rust asli bisa membaca keyboard, tidak ada lagi keterbatasan stdin).
use crate::cmds_basic;
use crate::cmds_buat;
use crate::cmds_login;
use crate::cmds_referral;
use crate::logging::{self, outln};
use crate::rotasi;
use crate::store::{self, AppError};
use crate::taillog;
use crate::winutil;
use crate::zproc;
use std::future::Future;

/// Bersihkan layar (cls conhost native). Dipakai loop menu DAN sesi buat-akun
/// — tiap putaran "Buat Akun Lagi" kembali ke tampilan awal yang bersih.
pub fn clear_screen() {
    if logging::is_gui_mode() {
        return;
    }
    // cls native conhost lewat subprocess (~50ms) — SATU-SATUNYA cara membersihkan
    // layar yang bebas artefak. Path ANSI/VT (\x1b[H + 2J [+ 3J]) terbukti
    // meninggalkan baris kosong acak di scrollback conhost saat daftar panjang
    // digulir (baris-baris daftar tertimpa operasi erase). cls native bersih
    // sempurna dan menyerupai perilaku ROTATOR.bat dulu.
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "cls"]).status();
    }
    #[cfg(not(windows))]
    {
        print!("\x1b[2J\x1b[3J\x1b[H");
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
}

/// Jam lokal HH:MM dari epoch ms (status rotasi).
fn rotasi_jam(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_default()
}

/// Margin atas menu — rumus PERSIS milik menu utama (maksimal 2 baris,
/// menyusut otomatis kalau jendela pendek). Dipakai menu utama DAN layar
/// Tambah Akun / layar lain supaya posisi vertikal mulainya sama.
pub fn top_margin() {
    if logging::is_gui_mode() {
        return;
    }
    let kosong = (winutil::console_rows().saturating_sub(12) / 5).min(2);
    if kosong > 0 {
        logging::out_raw(&"\n".repeat(kosong));
    }
}

/// Lebar dalam kotak menu (jumlah karakter di antara │ │). Kotak dibuat lega
/// supaya status rotasi muat dua baris tanpa pernah terpotong di ujung.
const KOTAK_LEBAR: usize = 62;
/// Kolom mulainya isi: 2 spasi + label selebar 12 + ": " → kolom 16.
const KOTAK_ISI: usize = 16;

/// Satu baris isi kotak, dipad-kan ke lebar kotak lalu ditutup │.
fn kotak_baris(isi: &str) {
    logging::out_raw(&format!("│{}│\n", store::pad_end(isi, KOTAK_LEBAR)));
}

/// Baris berlabel "Label : isi" — titik dua & isi rata satu kolom.
fn kotak_label(label: &str, isi: &str) {
    kotak_baris(&format!("  {:<12}: {}", label, isi));
}

/// Potong teks ke `lebar` karakter, diakhiri "…" bila terpotong.
fn potong_ellipsis(s: &str, lebar: usize) -> String {
    if s.chars().count() <= lebar {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(lebar.saturating_sub(1)).collect::<String>()
        )
    }
}

fn draw_menu() {
    // margin atas kecil & konsisten: maksimal 2 baris (menyesuaikan otomatis
    // kalau jendela sangat pendek) — cukup napas dari tepi tanpa turun terlalu dalam
    top_margin();
    let names = store::list_account_names();
    let total = names.len();
    let aktif = store::detect_active_account()
        .and_then(|(n, _)| store::load_account(&n).ok())
        .map(|a| store::display_name(store::account_identity(&a.cred_obj).as_ref(), "-"))
        .unwrap_or_else(|| String::from("-"));
    let aktif_pendek = potong_ellipsis(&aktif, KOTAK_LEBAR - KOTAK_ISI - 1);
    // versi di sudut kanan-bawah kotak — DINAMAI MANUAL lewat Cargo.toml
    // (konvensi: disamakan dengan versi aplikasi ZCode yang ditiru)
    let versi = format!(" v{} ", env!("CARGO_PKG_VERSION"));
    // judul mengisi bagian interior atas (di antara ╭ dan ╮); isian ─ dihitung
    // dari panjang judul supaya total interior PASTI = KOTAK_LEBAR dan sudut
    // ╮ selalu bertemu dinding kanan │ di baris-baris isinya
    let judul_atas = "─ ZCODE ROTATOR ";
    logging::out_raw(&format!(
        "╭{}{}╮\n",
        judul_atas,
        "─".repeat(KOTAK_LEBAR - judul_atas.chars().count())
    ));
    kotak_label("Akun aktif", &aktif_pendek);
    kotak_label("Total akun", &total.to_string());
    // Seksi rotasi: baris status SELALU ada agar bentuk kotak konsisten —
    // "○ Nonaktif" bila rotasi mati; bila aktif: status + baris detail
    // (interval cek + ganti terakhir).
    let s = rotasi::setelan_aktif();
    if !s.enable || s.model.is_empty() {
        kotak_label("Rotasi", "○ Nonaktif");
    } else {
        let st = rotasi::status_snapshot();
        let (model, ambang, interval) = match &st {
            Some(x) => (x.model.clone(), x.threshold, x.check_sec),
            None => (s.model.clone(), s.threshold_percent, s.check_sec),
        };
        let nyala = if rotasi::berjalan() { "● Aktif" } else { "○ belum jalan" };
        kotak_label("Rotasi", &format!("{} · {} ≤ {:.0}%", nyala, model, ambang));
        // Baris detail: peringatan sesaat bila ada (peringatan hook failover
        // TIDAK masuk — keadaannya permanen di build ini, cukup di submenu [7]
        // & log), selain itu interval cek + jam ganti akun terakhir.
        let peringatan = st
            .as_ref()
            .map(|x| x.warning.as_str())
            .unwrap_or("");
        let peringatan = if peringatan.contains("hook failover") { "" } else { peringatan.trim() };
        if !peringatan.is_empty() {
            kotak_baris(&format!(
                "  {:<14}[!] {}",
                "",
                potong_ellipsis(peringatan, KOTAK_LEBAR - KOTAK_ISI - 4)
            ));
        } else {
            let terakhir = st
                .as_ref()
                .and_then(|x| x.last.clone())
                .or_else(rotasi::ganti_terakhir)
                .filter(|g| !g.to.is_empty() && g.at_ms > 0)
                .map(|g| rotasi_jam(g.at_ms));
            let detail = match terakhir {
                Some(j) => format!("Jaga adaptif 1,5–{:.0} dtk · Terakhir ganti {}", interval, j),
                None => format!("Jaga adaptif 1,5–{:.0} dtk · belum ada ganti", interval),
            };
            kotak_baris(&format!("  {:<14}{}", "", detail));
        }
    }
    logging::out_raw(&format!(
        "╰{}{}{}╯\n\n",
        "─".repeat(KOTAK_LEBAR - versi.chars().count() - 2),
        versi,
        "─".repeat(2)
    ));
    // grid 2 kolom simetris: [1-3] | [4-5] + [0] Keluar
    outln(&format!("  {:<22}{}", "[1] Ganti akun", "[4] Buat akun baru"));
    outln(&format!("  {:<22}{}", "[2] Tambah akun", "[5] Rotasi"));
    outln(&format!("  {:<22}{}", "[3] Hapus akun", "[0] Keluar"));
    outln("");
}

async fn menu_action(fut: impl Future<Output = Result<(), AppError>>) {
    if let Err(e) = fut.await {
        outln(&format!("[x] {}", e.msg));
    }
    logging::set_exit_code(0); // dalam menu, error aksi tidak boleh "bocor" ke exit code akhir
}

/// Header kotak "TAMBAH AKUN" — gaya sama dengan kotak menu utama.
fn draw_tambah_header() {
    let sub = "  Semi-otomatis · email & password diisi manual";
    logging::out_raw(&format!("╭─ TAMBAH AKUN {}╮\n", "─".repeat(33)));
    logging::out_raw(&format!("│{}│\n", store::pad_end(sub, 47)));
    logging::out_raw(&format!("╰{}╯\n\n", "─".repeat(47)));
}

/// Gambar satu halaman tabel akun bergaya profesional — dipakai bersama oleh
/// menu [1] (DAFTAR AKUN) dan menu [3] (HAPUS AKUN) supaya keduanya selalu
/// tampil identik: kotak judul, kepala kolom kuota, 15 baris per halaman,
/// kontrol "N Berikutnya / 0 Kembali". `hal` dinormalisasi bila melewati
/// jumlah halaman. Return jumlah total halaman.
fn draw_account_page(judul: &str, rows: &[cmds_basic::ListRow], hal: &mut usize) -> usize {
    let per_hal = 15usize;
    let total_hal = (rows.len() + per_hal - 1) / per_hal;
    if *hal >= total_hal {
        *hal = 0;
    }
    let hal = *hal;

    // ---------- lebar kolom (dari SEMUA baris agar stabil antar halaman) ----------
    let iw = rows.len().to_string().len();
    let w_email = rows.iter().map(|r| r.email.chars().count()).max().unwrap_or(10).max(10) + 2;
    let mut header: Vec<String> = Vec::new();
    for r in rows {
        if let Some(b) = &r.buckets {
            for x in b {
                if !header.contains(&x.name) {
                    header.push(x.name.clone());
                }
            }
        }
    }
    let col_w: Vec<usize> = header.iter().map(|h| h.chars().count().max(5)).collect();

    // ---------- kotak judul ----------
    clear_screen();
    top_margin();
    let box_w = 57usize;
    let judul_baris = format!("╭─ {} ", judul);
    outln(&format!(
        "{}{}╮",
        judul_baris,
        "─".repeat(box_w - judul_baris.chars().count() - 1)
    ));
    let (aktif_email, aktif_no) = rows
        .iter()
        .find(|r| r.aktif)
        .map(|r| (r.email.clone(), r.idx))
        .unwrap_or_else(|| (String::from("(tidak ada)"), 0));
    let l1 = format!("  Aktif    {}  (No. {})", aktif_email, aktif_no);
    let l2_kiri = format!("  Total    {} akun", rows.len());
    let l2_kanan = format!("Halaman {}/{}", hal + 1, total_hal);
    let l2 = format!(
        "{}{}",
        store::pad_end(&l2_kiri, box_w - 2 - l2_kanan.chars().count()),
        l2_kanan
    );
    outln(&format!("│{}│", store::pad_end(&l1, box_w - 2)));
    outln(&format!("│{}│", store::pad_end(&l2, box_w - 2)));
    outln(&format!("╰{}╯", "─".repeat(box_w - 2)));
    outln("");

    // ---------- kepala tabel ----------
    let mut kepala = format!("    {:<iw$}  {:<ew$}", "No", "Email", iw = iw, ew = w_email);
    for (h, cwid) in header.iter().zip(col_w.iter()) {
        kepala.push_str(&format!("{:>cw$}  ", h, cw = cwid));
    }
    outln(&kepala);
    let garis = format!("  {}", "─".repeat(box_w.saturating_sub(2)));
    outln(&garis);

    // ---------- baris akun halaman ini ----------
    let mulai = hal * per_hal;
    let akhir = (mulai + per_hal).min(rows.len());
    for r in &rows[mulai..akhir] {
        let marker = if r.aktif { "●" } else { " " };
        let mut baris = format!(
            "  {} {:>iw$}  {}",
            marker,
            r.idx,
            store::pad_end(&r.email, w_email),
            iw = iw
        );
        if r.note.is_empty() {
            for (ci, cwid) in col_w.iter().enumerate() {
                let sel = r
                    .buckets
                    .as_ref()
                    .and_then(|b| b.iter().find(|x| header.get(ci) == Some(&x.name)));
                let sel = match sel {
                    Some(x) => taillog::fmt_bucket_pct(x.percent),
                    None => String::from("--"),
                };
                baris.push_str(&format!("{:>cw$}  ", sel, cw = cwid));
            }
        } else {
            // akun tanpa plan / bermasalah: keterangan MENGGANTIKAN kolom
            // kuota supaya baris tidak pernah melewati lebar console
            baris.push_str(&r.note);
        }
        if r.aktif {
            baris.push_str(" AKTIF");
        }
        outln(&baris);
    }
    outln("");

    // ---------- kontrol bawah ----------
    if hal + 1 < total_hal {
        outln("   N  Berikutnya       R  Segarkan Kuota       0  Kembali ke Menu");
    } else {
        outln("   R  Segarkan Kuota   0  Kembali ke Menu");
    }
    outln("");
    total_hal
}

pub async fn cmd_menu() {
    // sisa binary lama dari menu-swap sebelumnya (zr.exe.lama) dibersihkan di
    // sini — saat menu dibuka, proses yang menguncinya sudah pasti keluar
    winutil::bersihkan_build_lama();
    // pemasangan otomatis (sekali per PC; senyap & async supaya menu instan):
    // 1) shortcut Desktop "ZCode Rotator" + logo — dibuat hanya bila belum ada
    //    atau belum benar; di-skip diam-diam bila sudah pas.
    // 2) logo ZCode di title bar + taskbar (port set-icon.cs).
    winutil::auto_install_shortcut_quiet();
    winutil::start_console_icon_thread();
    winutil::install_ctrl_handler();
    // jendela console menu tidak terlalu lebar (kolom x baris) — ukuran nyaman
    winutil::set_menu_console_size(95, 30);

    // ROTASI OTOMATIS: setelan enable dari sesi sebelumnya dinyalakan lagi
    // (kontinuitas — kuota tetap dijaga walau menu ditutup-buka). Gagal senyap
    // ke log bila daemon lama hidup / model belum pernah dipilih; status tetap
    // terlihat di kotak menu & submenu [7].
    let s0 = rotasi::setelan_aktif();
    if s0.enable && !s0.model.is_empty() && !rotasi::berjalan() {
        // nyala SENYAP: status rotasi sudah terlihat di kotak menu — tidak ada
        // pengumuman yang tercetak tiap kali menu dibuka
        if let Err(e) = rotasi::start(&s0.model) {
            logging::log_info_quiet(&format!("[ROTASI] Auto-nyala gagal: {}", e));
        }
    }

    // Penjaga ZCode hidup: bila pengguna menutup ZCode (wajib untuk aktivasi
    // failover di dalam host), tool menyalakannya kembali SEKETIKA dengan
    // NODE_OPTIONS --require zr-hook.cjs - hook failover ikut terpasang di
    // app-server yang baru tanpa langkah tambahan.
    zproc::start_keep_alive();

    // PRE-WARM KUOTA di latar begitu menu terbuka: pengguna hampir selalu
    // membuka daftar akun ([1]) beberapa detik kemudian — burst segarkan sudah
    // selesai/jalan saat itu, hasilnya dipakai ulang sehingga daftar muncul
    // instan (data tetap segar dari server; lihat cmds_basic::prewarm_balances).
    tokio::spawn(cmds_basic::prewarm_balances());

    // frame pertama digambar SAAT jendela masih tersembunyi (bootstrap) lalu
    // jendela ditampilkan langsung berisi — tanpa kedipan frame kosong. Clear
    // screen juga dilewati pada frame pertama (console segar, tidak ada yang
    // perlu dibersihkan — hemat subprocess cls).
    let mut first_frame = true;
    loop {
        if first_frame {
            first_frame = false;
        } else {
            clear_screen();
        }
        draw_menu();
        winutil::reveal_console(); // no-op pada iterasi berikutnya
        let pilih = logging::prompt("  Pilih nomor: ").trim().to_string();
        if logging::STDIN_EOF.load(std::sync::atomic::Ordering::SeqCst) && pilih.is_empty() {
            outln("[i] Keyboard tidak bisa dibaca oleh runtime ini (bukan terminal interaktif).");
            #[cfg(windows)]
            outln("    Jalankan zr.exe langsung atau lewat shortcut Desktop.");
            #[cfg(not(windows))]
            outln("    Jalankan ./zr di terminal interaktif (TTY).");
            return;
        }
        match pilih.as_str() {
            "2" => {
                clear_screen();
                top_margin();
                draw_tambah_header();
                outln("  Berapa akun yang ingin ditambahkan?");
                outln("  Isi angka 1-50. Kosongkan untuk 1 akun.");
                outln("");
                // tanya dulu jumlah akun yang mau ditambahkan; kosong = 1 akun.
                // (Pembatalan tetap bisa lewat prompt Email: kosongkan email.)
                let jumlah = loop {
                    let raw = logging::prompt("  Jumlah  › ").trim().to_string();
                    if raw.is_empty() {
                        break 1u32;
                    }
                    match raw.parse::<u32>() {
                        Ok(n) if (1..=50).contains(&n) => break n,
                        _ => outln("  [!] Isi angka 1-50, contoh: 1 atau 5."),
                    }
                };
                // layar digambar ulang untuk tiap akun: posisi prompt
                // Email/Password selalu sama (tidak turun ke bawah) — yang
                // berganti hanya nomor akun, device barunya, dan progres.
                let mut sukses = 0u32;
                let mut gagal = 0u32;
                for i in 1..=jumlah {
                    clear_screen();
                    top_margin();
                    draw_tambah_header();
                    outln(&format!(
                        "  Jumlah: {}  ·  Berhasil: {}  ·  Gagal: {}",
                        jumlah, sukses, gagal
                    ));
                    outln("");
                    outln(&format!("  ── Akun {} dari {} ──", i, jumlah));
                    // device baru tiap akun — dibuat & ditampilkan di atas
                    // (sebelum prompt email), lalu diteruskan ke cmd_login
                    // supaya yang tampil = yang benar-benar dipakai browser
                    let dev = crate::device::DeviceProfile::generate();
                    outln(&format!(
                        "  [DEV] Device baru: Chrome {} · {} · {}x{} · {}",
                        dev.major,
                        dev.gpu_name,
                        dev.screen_w,
                        dev.screen_h,
                        dev.langs.first().map(|s| s.as_str()).unwrap_or("en-US")
                    ));
                    outln("");
                    // email yang sudah tersimpan BUKAN kegagalan — dilewati,
                    // slot yang sama lanjut meminta akun lain dari pengguna
                    let em = loop {
                        let e = logging::prompt("  Email   › ").trim().to_string();
                        if e.is_empty() {
                            break e;
                        }
                        match store::find_saved_by_email(&e) {
                            Some(_nama) => outln("  [i] Email sudah tersimpan gunakan akun lain"),
                            None => break e,
                        }
                    };
                    if em.is_empty() {
                        break; // kosong = batalkan sisa akun, kembali ke menu utama
                    }
                    let pw = logging::prompt("  Password › ");
                    if pw.is_empty() {
                        break;
                    }
                    let sebelum = store::list_account_names().len();
                    menu_action(cmds_login::cmd_login(&[
                        em,
                        String::from("--password"),
                        pw,
                        String::from("--device"),
                        dev.to_json().to_string(),
                    ]))
                    .await;
                    let tambah_ok = store::list_account_names().len() > sebelum;
                    if tambah_ok {
                        sukses += 1;
                    } else {
                        gagal += 1;
                    }
                    if i == jumlah || !tambah_ok {
                        outln("");
                        outln(&format!(
                            "  Berhasil Ditambahkan: {} · Gagal: {}  ({}/{})",
                            sukses, gagal, i, jumlah
                        ));
                    }
                    if !tambah_ok {
                        // alasan kegagalan baru saja tercetak di atas (mis.
                        // email sudah tersimpan) — beri waktu membaca dulu,
                        // jangan langsung menghapus layar
                        logging::prompt("  [Enter] untuk melanjutkan ... ");
                    }
                    if i == jumlah && sukses + gagal > 0 {
                        // hasil akhir terlihat sejenak sebelum otomatis
                        // kembali ke menu utama
                        zproc::sleep_ms(1500).await;
                    }
                    if logging::STDIN_EOF.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                }
                // selesai semua akun (atau dibatalkan): otomatis kembali ke menu utama
            }
            "4" => {
                clear_screen();
                let sebelum = store::list_account_names().len();
                crate::cmds_buat::METODE_BATAL.store(false, std::sync::atomic::Ordering::SeqCst);
                menu_action(cmds_buat::cmd_buat(&[])).await;
                // batal bersih lewat Enter di "Pilih Metode": menu langsung
                // digambar ulang tanpa jeda maupun teks tambahan
                if crate::cmds_buat::METODE_BATAL.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    // (menu loop di bawah yang menggambar ulang)
                } else if store::list_account_names().len() == sebelum {
                    // sukses: menu langsung digambar ulang (watcher klaim tetap
                    // jalan di latar). Berhenti dini tanpa akun baru (mis. semua
                    // proxy masih jeda 24 jam / IP belum berubah): alasan baru
                    // saja tercetak — beri waktu membaca, jangan langsung
                    // menghapus layar
                    logging::prompt("  [Enter] kembali ke menu ... ");
                }
            }
            "3" => {
                // HAPUS AKUN — tabel profesional per halaman, PERSIS tampilan
                // menu [1] (dulu: daftar bracket yang memanjang ke bawah dan
                // dicetak ulang untuk tiap akun yang mau dihapus). Kuota segar
                // ditarik SEKALI saat masuk (hasil <30 dtk dipakai ulang);
                // pilih nomor akun -> konfirmasi -> hapus; beberapa akun
                // sekaligus dipisah koma ("2,5,7"); setelah hapus tabel
                // digambar ulang dari cache (instan) dengan penomoran baru.
                let mut rows = cmds_basic::list_struct_rows().await.unwrap_or_default();
                if rows.is_empty() {
                    outln("    Belum ada akun tersimpan.");
                    logging::prompt("    [Enter] kembali ke menu ... ");
                    continue;
                }
                let mut hal = 0usize;
                loop {
                    let total_hal = draw_account_page("HAPUS AKUN", &rows, &mut hal);
                    outln("   Beberapa sekaligus: 2,5,7 (koma)");
                    let num = logging::prompt("  Nomor Akun › ").trim().to_string();
                    if num.is_empty() || num.eq_ignore_ascii_case("n") {
                        // Enter / N: halaman berikut; melewati halaman terakhir
                        // berarti kembali ke menu utama
                        hal += 1;
                        if hal >= total_hal {
                            break;
                        }
                        continue;
                    }
                    if num.eq_ignore_ascii_case("r") {
                        if let Ok(fresh_rows) = cmds_basic::list_struct_rows_force_refresh().await {
                            if !fresh_rows.is_empty() {
                                rows = fresh_rows;
                            }
                        }
                        continue;
                    }
                    if num == "0" {
                        break;
                    }
                    // pilihan bisa BEBERAPA akun sekaligus dengan pemisah koma
                    // ("2,5,7", boleh campur nama/email). Semua diselesaikan
                    // jadi NAMA akun DULU — penomoran bergeser setelah tiap
                    // hapus, jadi nomor tidak boleh dipakai satu per satu.
                    let parts: Vec<String> = num
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let names = store::list_account_names();
                    let mut targets: Vec<String> = Vec::new();
                    let mut errors: Vec<String> = Vec::new();
                    for p in &parts {
                        let t = if p.chars().all(|c| c.is_ascii_digit()) {
                            match p.parse::<usize>() {
                                Ok(n) if n >= 1 && n <= names.len() => Some(names[n - 1].clone()),
                                Ok(n) => {
                                    errors.push(format!("Nomor {} tidak ada di daftar.", n));
                                    None
                                }
                                Err(_) => {
                                    errors.push(format!("Pilihan \"{}\" tidak dikenal.", p));
                                    None
                                }
                            }
                        } else {
                            match store::resolve_account_name(p, &names) {
                                Some(t) => Some(t),
                                None => {
                                    errors.push(format!("Akun \"{}\" tidak ditemukan.", p));
                                    None
                                }
                            }
                        };
                        if let Some(t) = t {
                            if !targets.contains(&t) {
                                targets.push(t);
                            }
                        }
                    }
                    if !errors.is_empty() {
                        outln("");
                        for e in &errors {
                            outln(&format!("  [x] {}", e));
                        }
                        outln("  Tidak ada yang dihapus — perbaiki pilihannya.");
                        zproc::sleep_ms(1500).await;
                        continue;
                    }
                    if targets.is_empty() {
                        continue;
                    }
                    outln("");
                    if targets.len() == 1 {
                        let yakin = logging::prompt("    Yakin menghapus akun ini? [y/N]: ");
                        if !yakin.trim().to_lowercase().starts_with('y') {
                            outln("    Dibatalkan.");
                            zproc::sleep_ms(600).await;
                            continue;
                        }
                        menu_action(cmds_basic::cmd_hapus(&[targets[0].clone(), String::from("--yes")])).await;
                        // beri jeda sejenak supaya hasil [OK] sempat terbaca
                        zproc::sleep_ms(1500).await;
                    } else {
                        // daftar dulu akun-akun yang akan dihapus, satu
                        // konfirmasi untuk semuanya
                        outln(&format!("  {} akun akan dihapus:", targets.len()));
                        for (i, t) in targets.iter().enumerate() {
                            let email = store::load_account(t)
                                .ok()
                                .map(|a| store::display_name(store::account_identity(&a.cred_obj).as_ref(), t))
                                .unwrap_or_else(|| t.clone());
                            outln(&format!("    {}. {}", i + 1, email));
                        }
                        let yakin = logging::prompt(&format!("  Yakin menghapus {} akun ini? [y/N]: ", targets.len()));
                        if !yakin.trim().to_lowercase().starts_with('y') {
                            outln("  Dibatalkan.");
                            zproc::sleep_ms(600).await;
                            continue;
                        }
                        let mut sukses = 0usize;
                        let mut gagal = 0usize;
                        for t in &targets {
                            let sebelum = store::list_account_names().len();
                            menu_action(cmds_basic::cmd_hapus(&[t.clone(), String::from("--yes")])).await;
                            if store::list_account_names().len() < sebelum {
                                sukses += 1;
                            } else {
                                gagal += 1;
                            }
                        }
                        outln("");
                        outln(&format!("  Terhapus: {} · Gagal: {}", sukses, gagal));
                        if gagal > 0 {
                            // ada yang ditolak (mis. akun sedang dipakai ZCode)
                            // — beri waktu membaca alasannya sebelum tabel
                            // digambar ulang
                            logging::prompt("  [Enter] untuk melanjutkan ... ");
                        } else {
                            zproc::sleep_ms(1500).await;
                        }
                    }
                    // tabel digambar ulang dari CACHE meta (instan, tanpa API)
                    // supaya penomoran terurut ulang
                    let names = store::list_account_names();
                    if names.is_empty() {
                        outln("    Semua akun sudah terhapus.");
                        logging::prompt("    [Enter] kembali ke menu ... ");
                        break;
                    }
                    rows = match cmds_basic::build_list_struct(&names, &std::collections::HashMap::new()) {
                        Ok(v) if !v.is_empty() => v,
                        _ => {
                            break;
                        }
                    };
                    hal = 0;
                }
            }
            "1" => {
                // DAFTAR AKUN — tabel profesional per halaman: jendela console
                // 30 baris tidak muat 74 akun, dan me-scroll jendela cepat
                // memicu bug render conhost. Kuota ditarik PENUH dari server
                // SEKALI saat masuk; pindah halaman instan, dan setelah switch
                // baris dibangun ulang dari cache (tanpa panggilan API lagi).
                let mut rows = cmds_basic::list_struct_rows().await.unwrap_or_default();
                if rows.is_empty() {
                    outln("    Belum ada akun tersimpan.");
                    logging::prompt("    [Enter] kembali ke menu ... ");
                    continue;
                }
                let mut hal = 0usize;
                loop {
                    let total_hal = draw_account_page("DAFTAR AKUN", &rows, &mut hal);
                    let num = logging::prompt("  Nomor Akun › ").trim().to_string();
                    if num.is_empty() || num.eq_ignore_ascii_case("n") {
                        // Enter / N: halaman berikut; melewati halaman terakhir
                        // berarti kembali ke menu utama
                        hal += 1;
                        if hal >= total_hal {
                            break;
                        }
                        continue;
                    }
                    if num.eq_ignore_ascii_case("r") {
                        if let Ok(fresh_rows) = cmds_basic::list_struct_rows_force_refresh().await {
                            if !fresh_rows.is_empty() {
                                rows = fresh_rows;
                            }
                        }
                        continue;
                    }
                    if num == "0" {
                        break;
                    }
                    // nomor di luar daftar: pesan singkat lalu gambar ulang
                    if num.chars().all(|c| c.is_ascii_digit()) {
                        let n: usize = num.parse().unwrap_or(0);
                        if !(n >= 1 && n <= rows.len()) {
                            outln(&format!("  [x] Nomor {} tidak ada di daftar.", n));
                            zproc::sleep_ms(900).await;
                            continue;
                        }
                    }
                    outln("");
                    outln("    [1] Ganti Akun + Restart ZCode Otomatis");
                    outln("    [2] Ganti Akun Tanpa Restart ZCode");
                    outln("");
                    let m = logging::prompt("    Pilih No > ").trim().to_string();
                    let args: Vec<String> = match m.as_str() {
                        "1" => vec![num.clone()],
                        "2" => vec![num.clone(), String::from("--no-restart")],
                        _ => continue, // Enter / pilihan lain: kembali ke halaman
                    };
                    menu_action(cmds_basic::cmd_switch(&args)).await;
                    if m == "2" {
                        // Pilihan model setelah ganti akun: diterapkan ke ZCode
                        // yang sedang hidup lewat dropdown model (jalur UI
                        // resmi aplikasi — session/setModel dijalankan sendiri
                        // oleh ZCode). Enter = biarkan model seperti sekarang.
                        outln("");
                        outln("    [1] GLM-5.4");
                        outln("    [2] GLM-5.3-Flash");
                        let mm = logging::prompt("    Pilih Model › ").trim().to_string();
                        let target = match mm.as_str() {
                            "1" => Some(String::from("GLM-5.4")),
                            "2" => Some(String::from("GLM-5.3-Flash")),
                            _ => None,
                        };
                        if let Some(t) = target {
                            zproc::switch_model_manual(&t).await;
                            // MODEL TERKUNCI: pilihan model langsung menyalakan
                            // rotasi otomatis di latar belakang (kuota model ini
                            // dipantau; akun diganti tanpa tutup-buka ZCode).
                            match rotasi::start(&t) {
                                Ok(_) => {} // nyala senyap — status rotasi terlihat di kotak menu
                                Err(e) => {
                                    outln(&format!("    [!] Rotasi otomatis belum menyala: {}", e));
                                }
                            }
                        }
                    }
                    // beri jeda sejenak supaya hasil [OK] sempat terbaca, lalu
                    // kembali OTOMATIS ke daftar (halaman 1) tanpa menuntut
                    // Enter lagi; keluar lewat 0 / Enter di halaman terakhir.
                    zproc::sleep_ms(80).await;
                    // Bangun ulang baris dari CACHE meta (instan, tanpa 74
                    // panggilan API) supaya penanda akun aktif ikut pindah.
                    let names = store::list_account_names();
                    if names.is_empty() {
                        break;
                    }
                    rows = match cmds_basic::build_list_struct(&names, &std::collections::HashMap::new()) {
                        Ok(v) if !v.is_empty() => v,
                        _ => {
                            break;
                        }
                    };
                    hal = 0;
                }
            }
            "5" | "6" | "7" => {
                // ROTASI AKUN OTOMATIS — model terkunci + ambang batas + log.
                // Layar digambar ulang setiap aksi supaya status selalu segar.
                loop {
                    clear_screen();
                    top_margin();
                    let sub = "  Ganti akun otomatis saat kuota model habis";
                    logging::out_raw(&format!("╭─ ROTASI OTOMATIS {}╮\n", "─".repeat(29)));
                    logging::out_raw(&format!("│{}│\n", store::pad_end(sub, 47)));
                    logging::out_raw(&format!("╰{}╯\n\n", "─".repeat(47)));
                    // ---- baris status ----
                    let s = rotasi::setelan_aktif();
                    let nyala = rotasi::berjalan();
                    let st = rotasi::status_snapshot();
                    // nilai efektif: yang dipakai watcher saat ini (bisa beda
                    // sesaat dari setelan setelah diubah)
                    let (model, ambang, interval) = match &st {
                        Some(x) => (x.model.clone(), x.threshold, x.check_sec),
                        None => (s.model.clone(), s.threshold_percent, s.check_sec),
                    };
                    outln(&format!("  Status    : {}", if nyala { "● AKTIF (dipantau)" } else if s.enable { "● setelan aktif, watcher belum jalan" } else { "○ mati" }));
                    outln(&format!("  Model     : {}", if model.is_empty() { "- (pilih lewat menu [1] mode 2, atau tombol di bawah)" } else { &model }));
                    outln(&format!("  Ambang    : pindah saat sisa kuota model ≤ {:.0}%", ambang));
                    outln(&format!("  Interval  : cek kuota tiap {:.0} detik", interval));
                    if let Some(st) = &st {
                        if nyala && st.started_at_ms > 0 {
                            outln(&format!("  Jalan sejak: {}", rotasi_jam(st.started_at_ms)));
                        }
                        if !st.aktif.is_empty() {
                            outln(&format!(
                                "  Akun aktif: {} — sisa {} = {}",
                                st.aktif,
                                model,
                                st.aktif_percent.map_or("?".to_string(), |p| format!("{:.0}%", p))
                            ));
                        }
                        if !model.is_empty() {
                            outln(&format!("  Model di ZCode: {}", if st.model_ok { "sesuai terkunci ●" } else { "belum terverifikasi" }));
                        }
                        if !st.warning.is_empty() {
                            outln(&format!("  [!] {}", st.warning));
                        }
                    }
                    outln("");
                    outln("  1  Nyalakan           3  Lihat Log");
                    outln("  2  Matikan            0  Kembali");
                    outln("");
                    let p = logging::prompt("  Pilih  › ").trim().to_string();
                    match p.as_str() {
                        "1" => {
                            outln("");
                            outln("  Model yang mau dikunci untuk rotasi:");
                            outln("  [1] GLM-5.4");
                            outln("  [2] GLM-5.3-Flash");
                            let mm = logging::prompt("  Model › ").trim().to_string();
                            let t = match mm.as_str() {
                                "1" => Some("GLM-5.4"),
                                "2" => Some("GLM-5.3-Flash"),
                                _ => None,
                            };
                            if let Some(t) = t {
                                // terapkan juga ke ZCode yang hidup sekarang
                                zproc::switch_model_manual(t).await;
                                match rotasi::start(t) {
                                    Ok(_) => {
                                        clear_screen();
                                        top_margin();
                                        outln("  Chat yang sedang berjalan TIDAK terganggu — pergantian");
                                        outln("  akun memakai jalur ganti-langsung (tanpa tutup-buka).");
                                        outln("  Riwayat percakapan tetap utuh.");
                                    }
                                    Err(e) => {
                                        outln(&format!("  [!] {}", e));
                                    }
                                }
                                logging::prompt("  [Enter] kembali ... ");
                            }
                        }
                        "2" => {
                            rotasi::matikan();
                            outln("  [OK] Rotasi otomatis dimatikan — akun aktif tidak diganti lagi.");
                            zproc::sleep_ms(900).await;
                        }
                        "3" => {
                            let lines = rotasi::baca_log_rotasi(15);
                            outln("");
                            outln("  ── 15 pergantian terakhir (logs/rotasi.jsonl) ──");
                            if lines.is_empty() {
                                outln("  (belum ada pergantian tercatat)");
                            }
                            for l in &lines {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(l) {
                                    let at = v.get("at").and_then(|x| x.as_str()).unwrap_or("");
                                    let jam = at.get(11..16).unwrap_or("");
                                    outln(&format!(
                                        "  {} {} -> {} ({}) [{}] {}",
                                        jam,
                                        v.get("from").and_then(|x| x.as_str()).unwrap_or("?"),
                                        v.get("to").and_then(|x| x.as_str()).unwrap_or("?"),
                                        v.get("reason").and_then(|x| x.as_str()).unwrap_or("?"),
                                        v.get("model").and_then(|x| x.as_str()).unwrap_or("?"),
                                        v.get("result").and_then(|x| x.as_str()).unwrap_or(""),
                                    ));
                                }
                            }
                            logging::prompt("  [Enter] kembali ... ");
                        }
                        "0" | "" => break,
                        _ => {}
                    }
                    if logging::STDIN_EOF.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                }
            }
            "0" | "q" => {
                // watcher rotasi hidup di proses menu — matikan saat keluar
                rotasi::hentikan_watcher();
                // menu-swap: pasang build ter-stage (zr.exe.new) bila ada —
                // pada titik ini tidak ada lagi proses yang memakai file
                winutil::pasang_build_baru_jika_ada();
                return;
            }
            _ => {} // pilihan lain/kosong: gambar menu ulang
        }
    }
}
