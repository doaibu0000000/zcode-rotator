// main.rs — zr (zcode-rotator versi Rust)
//
// Port lengkap zcode-rotator.js + launcher Windows (zr.bat / zr.ps1 /
// ROTATOR.bat / setup.bat / make-shortcut.ps1 / set-icon.cs) menjadi SATU
// aplikasi Rust. Semua perintah, pesan, dan perilaku dipertahankan identik.
//
// zr.exe <perintah> — tanpa Node.js, tanpa script .bat/.ps1/.cs.
//
// GUI-subsystem di Windows: klik-dua-kali TIDAK menciptakan console otomatis
// (tidak ada jendela console tanpa ikon yang muncul lebih dulu, Windows
// Terminal tidak pernah menjadi host). Menu mengalokasikan console klasiknya
// sendiri via winutil::bootstrap_console — ikon Z terpasang sebelum jendela
// terlihat; perintah CLI yang di-pipe tetap jalan normal di proses ini.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
mod browser;
mod cfg;
mod cmds_basic;
mod cmds_buat;
mod cmds_klaim;
mod cmds_login;
mod cmds_proxy;
mod cmds_referral;
mod crypt;
mod custom_mail;
mod device;
mod flows;
mod gui;
mod hosthook;
mod hotsw;
mod integrasi;
mod logging;
mod menu;
mod net;
mod rotasi;
mod store;
mod subagents;
mod sysproxy;
mod taillog;
mod winutil;
mod zproc;

// detik sejak proses mulai (process.uptime() versi JS)
pub fn start_instant_secs() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs()
}

/// Jalur keluar proses: catat EXIT ke log + lepaskan login lock + bunuh
/// browser sisa (process.on('exit') versi JS) lalu berhenti.
pub fn finish(code: i32) -> ! {
    winutil::restore_console_input();
    logging::append_exit_line(code);
    store::release_login_lock();
    browser::kill_live_browsers_on_exit();
    std::process::exit(code);
}

const HELP_TEMPLATE: &str = r#"
ZCode Rotator — pergantian akun otomatis (ala 9router)

  zr capture [nama]      Simpan akun yang SEDANG LOGIN di ZCode (nama kosong = otomatis dari email)
  zr hapus <nomor|nama>  Hapus akun tersimpan (tidak bisa hapus akun yang sedang aktif)
  zr login <email> [--password pw] [--token <jwt|@file>|--http]
                         LOGIN TERBANTU (bawaan): jendela login terbuka otomatis,
                         form diisi + tombol diklik otomatis — captcha digeser
                         Anda SEKALI; setelah itu pemulihan sesi selalu tanpa
                         browser.
                         --token <jwt|@file> = tanpa jendela sama sekali:
                         adopsi token sesi chat.z.ai yang sudah valid (mis.
                         dari localStorage), seluruhnya via request.
                         --http = tanpa jendela; signin email+password memang
                         wajib captcha di sisi server, jadi mode ini hanya
                         menampilkan alternatif tanpa browser lalu berhenti.
  zr refresh [nomor|nama|--semua]
                         PULIHKAN SESI TANPA BROWSER: akun yang token-nya ditolak
                         server dipulihkan lewat token sesi tersimpan (direkam
                         otomatis saat akun ditambahkan) — via API, tanpa captcha.
                         Akun yang masih sehat otomatis dilewati. Daemon juga
                         memulihkan otomatis tiap 30 menit (autoRecovery di
                         config.json).
  zr buat [--count N]    BUAT AKUN BARU OTOMATIS: email acak dari tmail.pk,
                         form Sign up diisi otomatis (captcha digeser Anda
                         sekali), verifikasi + finalisasi full otomatis.
                         Akun aktif ZCode TIDAK diganti — akun hanya disimpan.
                         Password akun z.ai = alamat emailnya sendiri;
                         password mailbox tmail tetap (accountPassword di
                         config.json, default Subang22*Subang22*).
                         Tanpa flag, tool bertanya dulu: jumlah akun, lalu
                         mode koneksi — [1] proxy Webshare (daftar kurasi
                         sendiri, dikelola di menu [6]) atau [2] manual (tanpa
                         proxy; sebelum tiap akun IP keluar dicek — IP yang
                         sama masih boleh dipakai hingga 10 signup, setelah
                         itu wajib ganti IP via mode pesawat/hotspot sampai
                         benar-benar berbeda).
                         Proxy WEBSHARE SATU-SATUNYA sumber — tambah/hapus
                         lewat menu [6] atau --proxy <url> per jalankan.
                         Device beda per akun: UA/GPU/canvas/resolusi diacak
                         per akun — PC yang sama tetap dianggap device baru,
                         dan device tiap akun disimpan untuk klaim/referral.
                         (--count N banyak akun — lewati tanya jumlah;
                          --mode proxy|manual — lewati tanya mode;
                          N>1 tanpa proxy = hingga 3 pendaftaran PARALEL —
                          geser captcha di tiap jendela; mode manual selalu
                          berurutan karena cek IP antar akun;
                          --switch = langsung aktifkan;
                          --manual tanpa jendela — daftar manual di browser sendiri)
  zr proxy list          Lihat daftar proxy Webshare tersimpan.
  zr proxy cek           Uji hidup/mati proxy Webshare, buang yang mati
                         (yang mati hanya dibuang bila masih ada yang hidup).
  zr proxy tambah <url>  Tambah proxy Webshare (host:port atau
                         http://user:pass@host:port) — sumber satu-satunya,
                         dipakai KHUSUS zr buat / menu [4].
  zr klaim [nomor|nama]  Klaim plan akun via API — TANPA membuka aplikasi ZCode:
                         id plan diambil dari daftar preview akun itu sendiri
                         (billing/preview, cara aplikasi), captcha digeser Anda
                         di jendela kecil, sisanya via request. Memakai
                         deviceMid khusus akun + koneksi langsung.
                         Tawaran Start Plan dibuat server beberapa menit
                         setelah akun jadi — bila belum ada, ulangi nanti.
  zr klaim --semua       Klaim semua akun: yang tawarannya belum dibuat server
                         dilewati tanpa captcha — ulangi beberapa menit lagi.
  zr referral <link> [nomor|nama]
                         PAKAI LINK REFERRAL: link yang dipasang DISIMPAN dan
                         dipakai OTOMATIS di alur undangan (zr referral <link>
                         --daftar + watcher klaimnya): bind kode via API (captcha
                         digeser Anda di jendela kecil) + kirim pesan chat
                         pertama + cek status tugas reward onboarding — reward
                         Global Build (100 juta unit) tergejar tanpa memasang
                         ulang link per akun. Bind juga bisa ke akun pilihan.
                         Satu akun hanya bisa memakai satu kode.
                         zr referral <link> --semua
                         Alur undangan untuk SEMUA akun yang belum ter-bind:
                         bind (captcha digeser per akun) + kirim pesan chat +
                         verifikasi tugas, berurutan — pola seperti zr buat.
                         zr referral <link> --daftar [N] [--mode proxy|manual]
                         DAFTAR N akun BARU DI DALAM alur undangan (persis
                         alur web): signup ber-captcha -> verifikasi email
                         tmail -> OAuth web ZCode -> bind kode -> kirim pesan.
                         Captcha 2 geseran per akun; sisanya otomatis.
                         Tanpa flag, tool bertanya dulu: jumlah akun, lalu
                         metode koneksi - [1] langsung / [2] manual (mode
                         pesawat); proxy Webshare tidak dipakai di alur ini
                         (khusus menu [4] zr buat).
                         zr referral --status [nomor|nama]
                         Cek status tugas reward (bind/login/kirim pesan)
                         per akun langsung dari server — tanpa mengubah apa pun.
                         zr referral --hapus   Lepas link tersimpan (akun baru
                         tidak lagi di-bind otomatis).
  zr addmail <email>     Tambah akun baru via EMAIL — tanpa browser sama sekali
                         (--auto = 100% request: link verifikasi dibaca otomatis
                          dari inbox tmail via API, tanpa paste — butuh password
                          mailbox, default accountPassword di config.json;
                          --password <pw> untuk mailbox password lain;
                          --send <email> kirim ulang verifikasi;
                          --finish <email> --link <link> [--switch] selesaikan
                          dari link verifikasi yang ditempel manual)
  zr add [nama]          Tambah akun lewat browser (eksperimental)
  zr list | status       Lihat semua akun + kuota terakhir
      zr switch [nama|email] Ganti akun — tanpa argumen = pilih dari daftar bernomor
                         (default restart ZCode; --no-restart untuk tanpa restart;
                          pilihan manual dijaga dari auto-ganti daemon)
  zr export [file]       Bungkus SEMUA akun jadi satu file portabel untuk dipindah
                         ke PC/laptop baru (--password pw = proteksi file dengan password)
  zr import [file]       Ambil akun dari file export di PC/laptop BARU ini — token
                         dienkripsi ulang untuk PC ini, lalu akun bisa langsung aktif
                         (--switch [nama] aktifkan, --no-restart tanpa restart ZCode;
                          tanpa file = pakai bundle terbaru di folder tool)
  zr daemon [--dry-run]  Mode jaga: ganti akun otomatis saat kuota < ambang / token gagal
  zr start | stop        Jalankan/hentikan daemon di background
  zr menu                Menu interaktif (klik-dua-kali shortcut "ZCode Rotator")
                         Di dalamnya: menu [7] ROTASI OTOMATIS — pilih model
                         (GLM-5.4 / GLM-5.3-Flash), lalu kuota model itu dijaga:
                         akun diganti sendiri (tanpa tutup-buka ZCode, chat
                         tetap utuh) saat sisa kuota <= ambang (default 10%).
  zr __rotasi-verif [--dry-run] [--paksa] [model]
                         Tersembunyi: verifikasi rotasi otomatis — bukti
                         pemilihan akun, model terkunci, dan chat utuh.
  zr aktifasi [nomor|nama]
                         AKTIVASI ALA PC BARU: tutup ZCode, reset identitas
                         device aplikasinya (deviceMid baru), buka ulang dengan
                         akun ini — grant Start Plan turun otomatis, tanpa
                         captcha, tanpa PC baru (persis cara manual Anda).
  zr restart             Restart aplikasi ZCode
  zr help                Bantuan ini

Alur pakai:
  1. Login akun pertama di ZCode  ->  zr capture akun-1
  2. zr login <email> --password <pw>  ->  tambah akun berikutnya (login terbantu)
  3. zr start                     ->  daemon menjaga 24 jam, ganti akun otomatis

Pindah ke PC/laptop baru (tanpa login ulang, tanpa captcha):
  1. Di PC lama : zr export [--password pw]   ->  file zcode-rotator-akun-*.json
  2. Salin folder tool ini + file itu ke PC baru (ZCode harus sudah ter-install)
  3. Di PC baru : zr import  ->  akun terbaca & langsung diaktifkan, ZCode menyala login

Konfigurasi: {CONFIG_PATH}
Data akun  : {ACCOUNTS_DIR}
Log rotator: {LOGS_DIR}
"#;

fn help_text() -> String {
    HELP_TEMPLATE
        .replace("{CONFIG_PATH}", &cfg::config_path().to_string_lossy())
        .replace("{ACCOUNTS_DIR}", &cfg::accounts_dir().to_string_lossy())
        .replace("{LOGS_DIR}", &cfg::logs_dir().to_string_lossy())
}

async fn run(args: Vec<String>) {
    let argv: Vec<String> = args;
    // klik-dua-kali zr.exe (tanpa argumen) membuka menu — bukan help yang
    // membuat jendela langsung tertutup
    let cmd = argv.first().map(|s| s.to_lowercase()).unwrap_or_else(|| String::from("menu"));
    let rest: Vec<String> = argv.iter().skip(1).cloned().collect();
    logging::ensure_dirs();

    // kompatibilitas menu console klasik: `zr cli` / `zr menu-cli`
    let is_cli_menu = cmd == "cli" || cmd == "menu-cli";

    // alokasi console untuk menu CLI klasik / lampirkan console untuk perintah CLI
    winutil::bootstrap_console(is_cli_menu, &argv);
    // pastikan SIGINT/SIGTERM/Ctrl+C memulihkan terminal, melepas lock & menutup browser
    winutil::install_ctrl_handler();

    let result: Result<(), store::AppError> = match cmd.as_str() {
        _ if is_cli_menu => {
            winutil::elevate_for_menu(&argv);
            menu::cmd_menu().await;
            Ok(())
        }
        "capture" => cmds_basic::cmd_capture(&rest).await,
        "hapus" | "delete" | "remove" => cmds_basic::cmd_hapus(&rest).await,
        "add" => cmds_login::cmd_add(&rest).await,
        "login" | "login-assist" | "loginterbantu" => cmds_login::cmd_login(&rest).await,
        "refresh" | "pulih" | "pulihkan" => cmds_login::cmd_refresh(&rest).await,
        "addmail" | "add-email" | "addemail" => {
            if let Some(si) = rest.iter().position(|a| a == "--send") {
                let email = rest.get(si + 1).cloned().unwrap_or_default();
                cmds_login::add_mail_send(&email).await
            } else if let Some(fi) = rest.iter().position(|a| a == "--finish") {
                let email = rest.get(fi + 1).cloned().unwrap_or_default();
                let mut others: Vec<String> = Vec::new();
                for (i, a) in rest.iter().enumerate() {
                    if i != fi && i != fi + 1 {
                        others.push(a.clone());
                    }
                }
                let li = others.iter().position(|a| a == "--link");
                let link_arg = li.and_then(|l| others.get(l + 1).cloned()).filter(|s| !s.is_empty());
                let rest2: Vec<String> = match li {
                    Some(l) => others
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != l && *i != l + 1)
                        .map(|(_, a)| a.clone())
                        .collect(),
                    None => others,
                };
                let auto_switch = if rest2.iter().any(|a| a == "--switch") {
                    Some(true)
                } else if rest2.iter().any(|a| a == "--no-switch") {
                    Some(false)
                } else {
                    None
                };
                let name_arg = rest2.iter().find(|a| !a.starts_with("--")).cloned();
                cmds_login::add_mail_finish(&email, name_arg.as_deref(), auto_switch, link_arg.as_deref()).await
            } else {
                cmds_login::cmd_add_mail(&rest).await
            }
        }
        "buat" | "create" | "autobuat" => cmds_buat::cmd_buat(&rest).await,
        "domain" | "domains" => {
            custom_mail::cmd_domain(&rest).await;
            Ok(())
        }
        "proxy" => cmds_proxy::cmd_proxy(&rest).await,
        "klaim" | "claim" => cmds_klaim::cmd_klaim(&rest).await,
        "referral" | "referal" | "ref" => cmds_referral::cmd_referral(&rest).await,
        "netcek" | "netcheck" | "ceknet" => {
            crate::menu::top_margin();
            logging::out_raw(&format!("╭─ CEK JARINGAN {}╮\n", "─".repeat(16)));
            logging::out_raw(&format!("│{}│\n", store::pad_end("  Diagnosa DNS/TLS untuk host z.ai", 40)));
            logging::out_raw(&format!("╰{}╯\n\n", "─".repeat(40)));
            net::netcek().await;
            Ok(())
        }
        "list" | "status" => cmds_basic::cmd_list().await,
        "switch" => cmds_basic::cmd_switch(&rest).await,
        "export" | "ekspor" => cmds_basic::cmd_export(&rest),
        "import" => cmds_basic::cmd_import(&rest).await,
        "daemon" => {
            zproc::cmd_daemon(&rest).await;
            Ok(())
        }
        "start" => {
            zproc::cmd_start().await;
            Ok(())
        }
        "stop" => {
            zproc::cmd_stop().await;
            Ok(())
        }
        "setup" => {
            // pasang shortcut Desktop / launcher (.lnk di Windows, .desktop di Linux)
            match winutil::install_desktop_shortcut() {
                Ok((p, created)) => {
                    if created {
                        logging::outln(&format!("OK dibuat: {}", p));
                        #[cfg(windows)]
                        logging::outln(&format!(
                            "Ikon     : {} (tertanam ikut folder ini)",
                            cfg::app_dir().join("zcode.ico").display()
                        ));
                    } else {
                        logging::outln(&format!("Shortcut sudah terpasang dengan benar: {}", p));
                    }
                    Ok(())
                }
                Err(e) => {
                    logging::errln(&format!("[x] {}", e));
                    logging::set_exit_code(1);
                    Ok(())
                }
            }
        }
        "restart" => {
            zproc::restart_zcode().await;
            Ok(())
        }
        "aktifasi" | "aktivasi" => {
            // aktivasi ala PC baru: reset identitas device aplikasi + buka ZCode
            // dengan akun ini — replikasi cara manual yang grant-nya instan
            let target = rest.iter().find(|a| !a.starts_with("--")).cloned();
            let name = match target {
                Some(t) => store::resolve_account_name(&t, &store::list_account_names()),
                None => store::detect_active_account().map(|(n, _)| n),
            };
            match name {
                Some(n) => {
                    store::acquire_login_lock();
                    if let Err(e) = zproc::activate_like_new_pc(&n).await {
                        logging::errln(&format!("[x] {}", e.msg));
                        logging::set_exit_code(1);
                    }
                    Ok(())
                }
                None => {
                    logging::errln("[x] Akun tidak ditemukan. Pakai: zr aktifasi <nomor|nama>");
                    logging::set_exit_code(1);
                    Ok(())
                }
            }
        }
        "__switch-restart" => {
            // tersembunyi: helper detached untuk switch dari terminal di dalam ZCode
            zproc::cmd_switch_restart(&rest).await;
            Ok(())
        }
        "__kuota-diag" => {
            // tersembunyi: diagnostik penyegaran widget kuota di renderer hidup.
            // ZR_DIAG_OUT=<file> menyalin hasilnya ke file (proses GUI-subsystem
            // yang dijalankan tanpa console induk membuang stdout ke NUL).
            let hasil = match hotsw::diag_quota_refresh().await {
                Some(txt) => txt,
                None => String::from("[diag] kanal debugging ZCode tidak ditemukan (ZCode mati / dinyalakan bukan oleh tool).\n"),
            };
            logging::out_raw(&hasil);
            if let Ok(p) = std::env::var("ZR_DIAG_OUT") {
                if !p.trim().is_empty() {
                    let _ = std::fs::write(&p, &hasil);
                }
            }
            Ok(())
        }
        "__kuota-segar" => {
            // tersembunyi: segarkan panel kuota ZCode yang hidup SEKARANG
            // (hook + semaian cache + pengamat pembuka panel) tanpa reload
            zproc::cmd_kuota_segar().await;
            Ok(())
        }
        "__js" => {
            // tersembunyi: jalankan JS arbitrer di renderer UI ZCode (recon)
            let file = rest.first().cloned().unwrap_or_default();
            zproc::cmd_js_eval(&file).await;
            Ok(())
        }
        "__model" => {
            // tersembunyi: uji pindah model via dropdown UI (recon)
            let target = rest.first().cloned().unwrap_or_default();
            zproc::cmd_model_switch(&target).await;
            Ok(())
        }
        "__rotasi-verif" => {
            // tersembunyi: verifikasi end-to-end rotasi otomatis (REA + acceptance)
            rotasi::cmd_verif(&rest).await;
            Ok(())
        }
        "__rotasi-lanjut" => {
            // tersembunyi & MANUAL saja: jalankan/uji resurrection turn yang
            // mati karena kuota (retry UI / tulis ulang pesan terakhir + Enter
            // terpercaya). Rotasi otomatis TIDAK PERNAH memanggil ini -
            // pengguna yang memutuskan kapan pesan dikirim ulang.
            rotasi::cmd_lanjut(&rest).await;
            Ok(())
        }
        "diag" => {
            cmds_basic::cmd_diag(&rest).await;
            Ok(())
        }
        "integrasi" | "katalog" => {
            integrasi::cmd_integrasi(&rest);
            Ok(())
        }
        "subagents" | "subagent" => {
            subagents::cmd_subagents(&rest);
            Ok(())
        }
        _ => {
            logging::outln(&help_text());
            Ok(())
        }
    };

    if let Err(e) = result {
        logging::log_error(&e.msg);
        logging::errln(&format!("[x] {}", e.msg));
        finish(1);
    }
}

fn main() {
    // Fast-path <5ms untuk hook ZCode (`zr.exe subagents hook-prompt`): tanpa Tokio, tanpa GUI, tanpa console.
    {
        let mut it = std::env::args().skip(1);
        if let (Some(a0), Some(a1)) = (it.next(), it.next()) {
            if (a0.eq_ignore_ascii_case("subagents") || a0.eq_ignore_ascii_case("subagent"))
                && a1.eq_ignore_ascii_case("hook-prompt")
            {
                subagents::run_hook_prompt();
                std::process::exit(0);
            }
        }
    }

    // penangkap jalur kematian proses yang tadinya DIAM: panic tercatat di file log
    std::panic::set_hook(Box::new(|info| {
        let msg = info.to_string();
        logging::log_line(
            "ERROR",
            &format!("uncaughtException pid={}: {}", std::process::id(), msg),
            true,
        );
    }));

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            logging::errln(&format!("[x] gagal memulai runtime: {}", e));
            finish(1);
        }
    };
    // migrasi sekali: data global lama (~\.zcode-rotator) -> data\ milik
    // salinan ini, supaya tiap folder punya akun/state/log sendiri
    cfg::migrate_store_once();
    hosthook::pastikan_file();
    // pulihkan sisa setelan "proxy sistem" versi lama bila tertinggal aktif
    // (fitur dihapus — proxy Webshare kini khusus menu [4] Buat akun baru)
    sysproxy::cleanup_stale();
    // migrasi pool proxy: teks lama -> JSON, lalu satukan ke proxy.json
    // era-Webshare (satu-satunya sumber proxy, tanpa panenan gratis)
    cmds_proxy::migrate_legacy();
    // buang sisa file .tmp-* dari proses yang sudah mati
    store::sweep_stale_tmp(&cfg::app_dir());
    store::sweep_stale_tmp(&cfg::store_dir());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first_cmd = args.first().map(|s| s.to_lowercase()).unwrap_or_default();
    let is_desktop_gui = args.is_empty() || matches!(first_cmd.as_str(), "gui" | "menu" | "--elev");

    if is_desktop_gui {
        // Mode aplikasi desktop Slint: jalankan tanpa alokasi console (GUI-subsystem murni)
        // dengan event loop Slint di main thread dan seluruh I/O asinkron di Tokio runtime.
        logging::ensure_dirs();
        winutil::bootstrap_console(false, &args);
        gui::run_desktop(rt.handle().clone());
    } else {
        rt.block_on(run(args));
    }
    // keluar dengan process.exitCode versi JS
    let code = logging::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
    finish(code);
}
