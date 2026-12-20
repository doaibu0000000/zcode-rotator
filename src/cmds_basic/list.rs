// cmds_basic/list.rs — Daftar akun, penyegaran kuota paralel & tampilan realtime
use super::*;

/// Ambil + susun baris daftar akun (tarik kuota segar dari API, ±satu menit
/// untuk banyak akun). Baris TANPA '\n' di ujung — dipakai cmd_list untuk
/// cetak penuh dan menu [1] untuk tampilan per halaman (tanpa scroll).
pub async fn list_rows() -> AResult<Vec<String>> {
    let (names, fresh) = refresh_balances(false).await?;
    build_list_lines(&names, &fresh)
}

/// Baris TERSTRUKTUR untuk menu [1] Ganti akun dan menu [3] Hapus akun —
/// SELALU menarik kuota terbaru langsung dari server (bukan dari cache).
pub async fn list_struct_rows() -> AResult<Vec<ListRow>> {
    list_struct_rows_force_refresh().await
}

/// Paksa penyegaran kuota dari server dengan baris progres (dipakai saat masuk
/// menu [1]/[3] maupun tombol R).
pub async fn list_struct_rows_force_refresh() -> AResult<Vec<ListRow>> {
    *segarkan_cache().lock().unwrap() = None;
    let t0 = std::time::Instant::now();
    let (names, fresh) = refresh_balances(false).await?;
    let t_burst = t0.elapsed();
    let rows = build_list_struct(&names, &fresh)?;
    logging::log_info_quiet(&format!(
        "[segarkan] total {}ms (refresh {}ms + susun baris {}ms)",
        t0.elapsed().as_millis(),
        t_burst.as_millis(),
        (t0.elapsed() - t_burst).as_millis()
    ));
    Ok(rows)
}

// ---------- cache hasil segarkan + penguncian burst ----------
//
// Masuk-ulang daftar akun (zr list / tes otomatis) dalam waktu singkat
// TIDAK menembakkan burst request lagi: hasil segarkan terakhir dipakai
// ulang selama masih segar (SEGARKAN_REUSE_MS) dan isi akun di disk tidak
// berubah. Menu [1] dan [3] selalu memanggil list_struct_rows_force_refresh()
// agar pengguna selalu mendapat data terbaru langsung dari server.
pub(super) const SEGARKAN_REUSE_MS: u128 = 30_000;

pub(super) struct SegarkanCache {
    at: std::time::Instant,
    names: Vec<String>,
    fresh: std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
}

pub(super) fn segarkan_cache() -> &'static std::sync::Mutex<Option<SegarkanCache>> {
    static C: std::sync::OnceLock<std::sync::Mutex<Option<SegarkanCache>>> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(None))
}

pub(super) fn segarkan_lock() -> &'static tokio::sync::Mutex<()> {
    static L: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Segarkan kuota SEMUA akun dari server sekali jalan (endpoint yang sama
/// dengan aplikasi resmi); kembalikan nama terurut + hasil per akun.
/// `quiet` = jalan di latar (pre-warm menu): tanpa baris progres.
pub(super) async fn refresh_balances(
    quiet: bool,
) -> AResult<(Vec<String>, std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>)> {
    let _seri = segarkan_lock().lock().await;
    // hasil < 30 dtk yang lalu masih segar — pakai ulang bila daftar akun di
    // disk tidak berubah (tambah/hapus akun memaksa burst baru)
    {
        let cache = segarkan_cache().lock().unwrap();
        if let Some(c) = cache.as_ref() {
            if c.at.elapsed().as_millis() < SEGARKAN_REUSE_MS && store::list_account_names() == c.names {
                let names = c.names.clone();
                let fresh = c.fresh.clone();
                drop(cache);
                logging::log_info_quiet("[segarkan] pakai ulang hasil <30 dtk (instan, tanpa burst)");
                return Ok((names, fresh));
            }
        }
    }
    let t_start = std::time::Instant::now();
    // coba isi lastBalance dari log yang sudah ada (baca ekor file log hari ini sekali)
    if taillog::last_balance().is_none() {
        taillog::seed_balance_from_logs();
    }
    let names = store::list_account_names();
    if names.is_empty() {
        return Ok((Vec::new(), std::collections::HashMap::new()));
    }
    let active = store::detect_active_account();
    logging::log_info_quiet(&format!(
        "[segarkan] pre-work {}ms",
        t_start.elapsed().as_millis()
    ));
    let b = taillog::balance_summary();
    // panen data kuota akun AKTIF dari log ke meta-nya. Log aplikasi TIDAK
    // membawa identitas akun: tepat setelah pergantian, baris balance
    // terbaru di log masih milik akun LAMA — jangan ditanam ke meta akun baru.
    if let (Some(bs), Some((active_name, _))) = (&b, &active) {
        let dari_sebelum_switch = store::last_switch_ms().map_or(false, |sw| bs.balance.at <= sw);
        if !dari_sebelum_switch && bs.age_min <= cfg::cfg().balance_max_age_min as i64 {
            let patch = (|| -> Option<Map<String, Value>> {
                let m: Map<String, Value> = serde_json::from_str(
                    &std::fs::read_to_string(store::account_dir(active_name).join("meta.json")).ok()?,
                )
                .ok()?;
                Some(taillog::meta_patch_balance(&m, &bs.balance))
            })();
            if let Some(patch) = patch {
                store::save_account_meta(active_name, &patch);
            }
        }
    }
    // Kuota SEMUA akun (termasuk aktif) ditarik segar dari API — endpoint yang
    // sama dengan aplikasi resmi. Akun aktif memakai hasil API bila berhasil;
    // data log aplikasi jadi cadangan, dan cache meta cadangan terakhir.
    // Pool dipanaskan dulu (DNS pre-resolve), lalu seluruh request kuota
    // ditembakkan serentak (HTTP/1.1 — lihat catatan pengukuran di net.rs).
    let t_phase = std::time::Instant::now();
    net::ensure_balance_dns_pinned();
    let st = spawn_balance_refresh(names.clone());
    let total = names.len();
    // baris progres disegarkan di tempat (VT) supaya masa tunggu terasa hidup;
    // stdout piped (skrip) tetap senyap seperti dulu; pre-warm latar senyap total
    let vt = if quiet {
        false
    } else {
        std::io::IsTerminal::is_terminal(&std::io::stdout()) && crate::winutil::enable_vt_stdout()
    };
    if !vt && !quiet {
        outln(&format!("    Menyegarkan kuota {} akun ...", total));
    }
    // polling rapat (40ms) supaya selesainya request TERAKHIR tidak menunggu
    // sisa jeda polling lama (150ms) — baris progres digambar ulang hanya saat
    // angkanya benar-benar berubah
    let mut tampil: usize = usize::MAX;
    while st.done.load(std::sync::atomic::Ordering::Relaxed) < total {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        if vt {
            let d = st.done.load(std::sync::atomic::Ordering::Relaxed);
            if d != tampil {
                tampil = d;
                logging::out_raw(&format!("\r  Menyegarkan kuota {}/{} akun ...", d, total));
            }
        }
    }
    if vt {
        // hapus baris progres supaya render berikutnya mulai bersih
        logging::out_raw("\r\x1b[2K");
    }
    logging::log_info_quiet(&format!(
        "[segarkan] {} akun selesai {}ms",
        total,
        t_phase.elapsed().as_millis()
    ));
    let fresh: std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)> =
        st.fresh.lock().unwrap().clone();
    // histogram status HTTP (hanya ke file log): 1 baris ringkas untuk
    // memantau kesehatan burst — kegagalan massal (0/5xx) langsung terlihat
    {
        let mut hist: std::collections::BTreeMap<u16, usize> = std::collections::BTreeMap::new();
        for (_, s) in fresh.values() {
            *hist.entry(*s).or_insert(0) += 1;
        }
        let bagian: Vec<String> = hist.iter().map(|(k, v)| format!("{}={}", k, v)).collect();
        logging::log_info_quiet(&format!("[segarkan] status: {}", bagian.join(" ")));
    }
    // meta baru saja diperbarui hasil segarkan API — ambil ulang urutan nama
    // supaya nomor yang tampil di layar INI (terurut sisa token terbanyak)
    // sama persis dengan yang dihitung "zr switch/hapus/klaim <nomor>"
    // ketika perintah itu dijalankan setelahnya
    let names = store::list_account_names();
    *segarkan_cache().lock().unwrap() = Some(SegarkanCache {
        at: std::time::Instant::now(),
        names: names.clone(),
        fresh: fresh.clone(),
    });
    Ok((names, fresh))
}

/// Pre-warm menu: panaskan koneksi TLS/DNS ke server ZCode + muat seluruh
/// metadata akun & dekripsi JWT ke RAM di latar begitu menu utama terbuka,
/// TANPA menghabiskan kuota rate-limit server sebelum pengguna memilih [1]/[3].
/// Saat pengguna menekan [1] atau [3], penyegaran live ke server langsung
/// melesat tanpa hambatan I/O disk, dekripsi AES, maupun cold handshake TLS.
pub async fn prewarm_balances() {
    net::warm_balance_pool();
    tokio::task::spawn_blocking(|| {
        if taillog::last_balance().is_none() {
            taillog::seed_balance_from_logs();
        }
        let names = store::list_account_names();
        for n in names {
            if let Ok(acc) = store::load_account(&n) {
                let _ = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                let _ = crate::device::ensure_for_account(&n, &acc.meta);
            }
        }
    });
}

/// Satu task kuota per akun: panggil API billing dengan deviceMid akunnya
/// sendiri (panggilan inilah yang membuat server menyediakan tawaran Start
/// Plan untuk device tersebut), tulis hasilnya ke meta, lalu laporkan.
pub async fn fetch_and_patch_balance(n: String) -> (String, Option<Vec<taillog::BucketPct>>, u16) {
    fetch_and_patch_balance_striped(n, 0, std::sync::Arc::new(Vec::new())).await
}

pub(super) async fn fetch_and_patch_balance_striped(
    n: String,
    idx: usize,
    proxies: std::sync::Arc<Vec<String>>,
) -> (String, Option<Vec<taillog::BucketPct>>, u16) {
    let Ok(acc) = store::load_account(&n) else { return (n, None, 0u16) };
    let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
    let dev = crate::device::ensure_for_account(&n, &acc.meta);
    let (status, bal) = net::fetch_account_balance_with_mid_striped(&jwt, &dev.device_mid, idx, &proxies).await;
    if status != 200 {
        return (n, None, status);
    }
    let patch = match &bal {
        Some(b) => acc
            .meta
            .as_object()
            .map(|m| taillog::meta_patch_balance(m, b)),
        None => {
            let mut p = Map::new();
            p.insert(String::from("lastPercent"), Value::Null);
            p.insert(String::from("lastBuckets"), json!([]));
            p.insert(String::from("lastBalanceAt"), Value::String(logging::ts()));
            p.insert(String::from("lastModels"), json!([]));
            Some(p)
        }
    };
    if let Some(patch) = patch {
        store::save_account_meta(&n, &patch);
    }
    (n, bal.map(|bb| bb.buckets), status)
}

/// Keadaan segarkan bersama: hasil per akun + penghitung selesai untuk baris
/// progres. fresh diisi task di latar, dibaca pemanggil sewaktu-waktu.
pub struct RefreshState {
    pub fresh: std::sync::Mutex<std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>>,
    pub done: std::sync::atomic::AtomicUsize,
}

/// Tembakkan SEKALI seluruh request kuota untuk `names` secara paralel di
/// latar; tiap jawaban langsung masuk RefreshState dan meta akunnya
/// diperbarui. Tidak menunggu apa pun — pemanggil yang menunggu lewat `done`.
pub fn spawn_balance_refresh(names: Vec<String>) -> std::sync::Arc<RefreshState> {
    let st = std::sync::Arc::new(RefreshState {
        fresh: std::sync::Mutex::new(std::collections::HashMap::new()),
        done: std::sync::atomic::AtomicUsize::new(0),
    });
    let st2 = st.clone();
    tokio::spawn(async move {
        use futures_util::StreamExt;
        let proxies = std::sync::Arc::new(
            crate::cmds_proxy::load_pool()
                .into_iter()
                .filter(|p| !p.contains("38.154.185.97"))
                .collect::<Vec<String>>(),
        );
        let mut set = futures_util::stream::FuturesUnordered::new();
        for (idx, n) in names.into_iter().enumerate() {
            let p = proxies.clone();
            set.push(tokio::spawn(fetch_and_patch_balance_striped(n, idx, p)));
        }
        while let Some(joined) = set.next().await {
            if let Ok(msg) = joined {
                st2.fresh.lock().unwrap().insert(msg.0, (msg.1, msg.2));
            }
            st2.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    st
}

/// Rakit baris daftar bernomor dari urutan nama + hasil segarkan yang
/// diberikan — tanpa jaringan, tanpa efek samping. Dipakai `zr list` maupun
/// menu, sehingga tampilan dan penomoran selalu identik.
/// Satu baris daftar akun dalam bentuk TERSTRUKTUR — dipakai bersama oleh
/// `zr list` (teks bracket) dan menu daftar akun (tabel profesional).
pub struct ListRow {
    pub idx: usize,
    pub name: String,
    pub email: String,
    pub buckets: Option<Vec<taillog::BucketPct>>,
    pub note: String,
    pub aktif: bool,
}

pub fn build_list_struct(
    names: &[String],
    fresh: &std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
) -> AResult<Vec<ListRow>> {
    if taillog::last_balance().is_none() {
        taillog::seed_balance_from_logs();
    }
    let active = store::detect_active_account();
    let b = taillog::balance_summary();
    let mut rows: Vec<ListRow> = Vec::new();
    for (i, n) in names.iter().enumerate() {
        let mut email = String::from("-");
        let mut buckets: Option<Vec<taillog::BucketPct>> = None;
        let is_active = active.as_ref().map_or(false, |(a, _)| a == n);
        let _ = (|| -> Option<()> {
            let acc = store::load_account(n).ok()?;
            email = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), "-");
            let meta = &acc.meta;
            let api_fresh = fresh.get(n).and_then(|(b, _)| b.clone());
            if is_active {
                if let Some(bk) = api_fresh {
                    // hasil API segar menang untuk akun aktif (endpoint resmi)
                    buckets = Some(bk);
                } else if let Some(bs) = &b {
                    // cadangan: data log aplikasi (paling segar yang tersedia).
                    // HANYA bila dihasilkan SETELAH pergantian terakhir — data
                    // log lebih tua dari switch itu milik akun sebelumnya.
                    let stlh_switch = store::last_switch_ms().map_or(true, |sw| bs.balance.at > sw);
                    if stlh_switch {
                        buckets = Some(bs.balance.buckets.clone());
                    }
                }
                if buckets.is_none() {
                    buckets = meta_buckets(meta);
                }
            } else if let Some((fb, st)) = fresh.get(n) {
                if let Some(bk) = fb {
                    buckets = Some(bk.clone());
                } else if *st != 200 {
                    // API gagal -> data terakhir yang tersimpan
                    buckets = meta_buckets(meta);
                }
                // status 200 tanpa plan: memang belum ada plan — jangan pakai cache
            } else {
                buckets = meta_buckets(meta);
            }
            Some(())
        })();
        // keterangan sebab kuota kosong, supaya tidak lagi jadi teka-teki.
        // TEKS PENDEK: di tabel menu catatan dicetak menggantikan kolom kuota
        // sehingga harus muat dalam lebar console (~60 kolom) tanpa patah baris.
        let note = match fresh.get(n) {
            Some((b, 200)) if b.is_none() && buckets.is_none() => {
                String::from("  <- belum ada plan")
            }
            Some((_, 401)) | Some((_, 403)) => String::from("  <- token ditolak server"),
            Some((_, 0)) if buckets.is_none() => String::from("  <- server tidak menjawab"),
            None if buckets.is_none() => {
                if let Ok(acc) = store::load_account(n) {
                    if let Some(s) = acc.meta.get("lastNote").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        format!("  <- {}", s.trim_start_matches("<-").trim())
                    } else if acc.meta.get("lastPercent").is_some_and(|v| v.is_null()) {
                        String::from("  <- belum ada plan")
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        };
        rows.push(ListRow { idx: i + 1, name: n.clone(), email, buckets, note, aktif: is_active });
    }

    Ok(rows)
}

/// `zr list` — baris teks bracket (format lama, tetap dipakai CLI).
pub fn build_list_lines(
    names: &[String],
    fresh: &std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
) -> AResult<Vec<String>> {
    let rows = build_list_struct(names, fresh)?;
    // bracket kuota: tiap bucket dalam kurungnya sendiri, kolom sejajar antar baris
    let rows_buckets: Vec<Option<Vec<taillog::BucketPct>>> = rows.iter().map(|r| r.buckets.clone()).collect();
    let (row_brackets, col_w) = taillog::layout_bucket_brackets(&rows_buckets);
    // email ditepati sampai lebar email terpanjang + 2 spasi; nomor satu digit
    // diberi spasi tambahan DI LUAR kurung supaya tulisannya sejajar dengan
    // baris nomor dua digit
    let w = rows.iter().map(|r| r.email.chars().count()).max().unwrap_or(10).max(10) + 2;
    let iw = rows.len().to_string().len();
    // seluruh baris daftar dirakit dulu lalu dicetak SEKALI (satu tulisan
    // atomik ke console) — mengecilkan jendela artefak rendering conhost
    let mut keluaran: Vec<String> = Vec::new();
    for r in &rows {
        let rb = &row_brackets[r.idx - 1];
        let extra = match rb {
            Some(v) => {
                let parts: Vec<String> = v
                    .iter()
                    .enumerate()
                    .map(|(j, b)| format!("{:<w$}", b, w = col_w[j]))
                    .collect();
                format!("  {}", parts.join(" "))
            }
            None => String::new(),
        };
        keluaran.push(format!(
            "    [{}]{} {}{}{}",
            r.idx,
            " ".repeat(iw - r.idx.to_string().len()),
            store::pad_end(&r.email, w),
            extra,
            r.note
        ));
    }
    Ok(keluaran)
}

/// `zr list` — cetak daftar penuh sekali jalan (dipakai dari terminal;
/// menu [1] memakai list_rows() + tampilan per halaman agar tidak perlu
/// me-scroll jendela — scroll cepat memicu bug render conhost).
pub async fn cmd_list() -> AResult<()> {
    let rows = list_rows().await?;
    if rows.is_empty() {
        outln("    Belum ada akun tersimpan.");
        return Ok(());
    }
    let mut keluaran = String::new();
    for l in &rows {
        keluaran.push_str(l);
        keluaran.push('\n');
    }
    logging::out_raw(&keluaran);
    Ok(())
}

/// Versi realtime (tampil instan dari cache, diperbarui di tempat, pantau
/// langsung sampai tombol ditekan). Dipertahankan sebagai alternatif —
/// menu memakai cmd_list versi tunggu-selesai seperti di versi 12.
#[allow(dead_code)]
pub async fn cmd_list_realtime() -> AResult<()> {
    // coba isi lastBalance dari log yang sudah ada (baca ekor file log hari ini sekali)
    if taillog::last_balance().is_none() {
        taillog::seed_balance_from_logs();
    }
    let names = store::list_account_names();
    if names.is_empty() {
        outln("    Belum ada akun tersimpan.");
        return Ok(());
    }
    let active = store::detect_active_account();
    let b = taillog::balance_summary();
    // panen data kuota akun AKTIF dari log ke meta-nya. Log aplikasi TIDAK
    // membawa identitas akun: tepat setelah pergantian, baris balance
    // terbaru di log masih milik akun LAMA — jangan ditanam ke meta akun baru.
    if let (Some(bs), Some((active_name, _))) = (&b, &active) {
        let dari_sebelum_switch = store::last_switch_ms().map_or(false, |sw| bs.balance.at <= sw);
        if !dari_sebelum_switch && bs.age_min <= cfg::cfg().balance_max_age_min as i64 {
            let patch = (|| -> Option<Map<String, Value>> {
                let m: Map<String, Value> = serde_json::from_str(
                    &std::fs::read_to_string(store::account_dir(active_name).join("meta.json")).ok()?,
                )
                .ok()?;
                Some(taillog::meta_patch_balance(&m, &bs.balance))
            })();
            if let Some(patch) = patch {
                store::save_account_meta(active_name, &patch);
            }
        }
    }

    // ===== REALTIME =====
    // Dulu: tunggu SEMUA request kuota selesai (35 akun × timeout 8 dtk) sebelum
    // satu baris pun tampil — itulah yang membuat menu terasa lambat. Kini:
    // tabel tampil SEKETIKA dari cache, lalu kuota tiap akun diperbarui langsung
    // di tempat begitu jawaban server masing-masing datang.
    use futures_util::StreamExt;
    use std::io::IsTerminal;
    let interactive = std::io::stdout().is_terminal();
    let vt = interactive && crate::winutil::enable_vt_stdout();
    let active_name = active.as_ref().map(|(a, _)| a.clone());
    // cadangan kuota akun aktif dari log aplikasi
    let active_log_buckets = b.as_ref().map(|bs| bs.balance.buckets.clone());

    let total = names.len();
    let fresh = std::collections::HashMap::new();
    let mut rows: Vec<RtRow> = names
        .iter()
        .enumerate()
        .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
        .collect();
    let mut canvas = ListCanvas::empty();
    if interactive && vt {
        // tampilan instan hanya masuk akal bila VT aktif (bisa ditimpa di
        // tempat) — console tanpa VT mencetak sekali di akhir saja, kalau tidak
        // blok-blok akan menumpuk menjadi tulisan berulang-ulang
        print_list_block(&mut canvas, &rows, &ListStatus::Refreshing(0, total), vt, interactive);
    }

    let mut fresh: std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)> =
        std::collections::HashMap::new();
    let mut set = futures_util::stream::FuturesUnordered::new();
    for n in &names {
        let n = n.clone();
        set.push(tokio::spawn(async move {
            let Ok(acc) = store::load_account(&n) else { return (n, None, 0u16) };
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            // balance dengan deviceMid akun ini sendiri (bukan mid fallback PC):
            // inilah panggilan billing yang membuat server menyediakan tawaran
            // Start Plan untuk device akun tersebut
            let dev = crate::device::ensure_for_account(&n, &acc.meta);
            let (status, bal) = net::fetch_account_balance_with_mid(&jwt, &dev.device_mid).await;
            if status != 200 {
                return (n, None, status);
            }
            let patch = match &bal {
                Some(b) => (|| -> Option<Map<String, Value>> {
                    let m: Map<String, Value> = serde_json::from_str(
                        &std::fs::read_to_string(store::account_dir(&n).join("meta.json")).ok()?,
                    )
                    .ok()?;
                    Some(taillog::meta_patch_balance(&m, b))
                })(),
                None => {
                    let mut p = Map::new();
                    p.insert(String::from("lastPercent"), Value::Null);
                    p.insert(String::from("lastBuckets"), json!([]));
                    p.insert(String::from("lastBalanceAt"), Value::String(logging::ts()));
                    p.insert(String::from("lastModels"), json!([]));
                    Some(p)
                }
            };
            if let Some(patch) = patch {
                store::save_account_meta(&n, &patch);
            }
            let buckets = bal.map(|bb| bb.buckets);
            (n, buckets, status)
        }));
    }
    let mut done = 0usize;
    let mut last_render = logging::now_ms();
    while done < total {
        match tokio::time::timeout(std::time::Duration::from_millis(250), set.next()).await {
            Ok(Some(Ok((n, models, st)))) => {
                done += 1;
                fresh.insert(n, (models, st));
                rows = names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
                    .collect();
                if vt && logging::now_ms() - last_render >= 300 {
                    print_list_block(&mut canvas, &rows, &ListStatus::Refreshing(done, total), vt, interactive);
                    last_render = logging::now_ms();
                }
            }
            Ok(Some(Err(_))) => done += 1, // task panic — tanpa data, lanjut
            Ok(None) => break,             // semua selesai
            Err(_) => {
                // tombol ditekan saat menyegarkan: lewati sisa segarkan —
                // mode pantau berikutnya yang akan menghentikan alur
                if crate::winutil::console_key_pressed() {
                    break;
                }
            }
        }
    }
    rows = names
        .iter()
        .enumerate()
        .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
        .collect();
    if interactive {
        print_list_block(&mut canvas, &rows, &ListStatus::Final, vt, interactive);
    } else {
        // stdout di-pipe (skrip): perilaku lama — cetak sekali tanpa status
        print_list_block(&mut canvas, &rows, &ListStatus::Final, false, false);
        return Ok(());
    }

    // ===== PANTAU LANGSUNG =====
    // Setelah segaris penuh tersegarkan, terus pantau: tiap siklus pendek kuota
    // & status token ditarik ulang dan tabel diperbarui di tempat — perubahan
    // (kuota turun/naik, token ditolak, akun pulih) tampil realtime tanpa
    // keluar-masuk menu. Tombol apa pun menghentikan pantauan.
    const WATCH_INTERVAL_MS: i64 = 5000;
    // saring dulu: event mouse/fokus/resize tidak boleh dianggap "tombol"
    crate::winutil::console_input_keys_only();
    loop {
        let wait_until = logging::now_ms() + WATCH_INTERVAL_MS;
        let mut stop = false;
        while logging::now_ms() < wait_until {
            if crate::winutil::console_key_pressed() {
                stop = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        if stop {
            crate::winutil::flush_console_input();
            break;
        }
        let mut set2 = futures_util::stream::FuturesUnordered::new();
        for n in &names {
            let n = n.clone();
            set2.push(tokio::spawn(async move {
                let Ok(acc) = store::load_account(&n) else { return (n, None, 0u16) };
                let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                let dev = crate::device::ensure_for_account(&n, &acc.meta);
                let (status, bal) = net::fetch_account_balance_with_mid(&jwt, &dev.device_mid).await;
                if status != 200 {
                    return (n, None, status);
                }
                let patch = match &bal {
                    Some(b) => (|| -> Option<Map<String, Value>> {
                        let m: Map<String, Value> = serde_json::from_str(
                            &std::fs::read_to_string(store::account_dir(&n).join("meta.json")).ok()?,
                        )
                        .ok()?;
                        Some(taillog::meta_patch_balance(&m, b))
                    })(),
                    None => {
                        let mut p = Map::new();
                        p.insert(String::from("lastPercent"), Value::Null);
                    p.insert(String::from("lastBuckets"), json!([]));
                        p.insert(String::from("lastBalanceAt"), Value::String(logging::ts()));
                        p.insert(String::from("lastModels"), json!([]));
                        Some(p)
                    }
                };
                if let Some(patch) = patch {
                    store::save_account_meta(&n, &patch);
                }
                let buckets = bal.map(|bb| bb.buckets);
                (n, buckets, status)
            }));
        }
        let mut done2 = 0usize;
        while done2 < total {
            if crate::winutil::console_key_pressed() {
                stop = true;
                break;
            }
            match tokio::time::timeout(std::time::Duration::from_millis(250), set2.next()).await {
                Ok(Some(Ok((n, models, st)))) => {
                    done2 += 1;
                    fresh.insert(n, (models, st));
                    rows = names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
                        .collect();
                    if logging::now_ms() - last_render >= 300 {
                        let t = chrono::Local::now().format("%H:%M:%S").to_string();
                        print_list_block(&mut canvas, &rows, &ListStatus::Watching(t), vt, interactive);
                        last_render = logging::now_ms();
                    }
                }
                Ok(Some(Err(_))) => done2 += 1,
                Ok(None) => break,
                Err(_) => {}
            }
        }
        rows = names
            .iter()
            .enumerate()
            .map(|(i, n)| build_list_row(n, i + 1, active_name.as_deref(), active_log_buckets.clone(), &fresh))
            .collect();
        if stop {
            crate::winutil::flush_console_input();
            print_list_block(&mut canvas, &rows, &ListStatus::Final, vt, interactive);
            break;
        }
        let t = chrono::Local::now().format("%H:%M:%S").to_string();
        print_list_block(&mut canvas, &rows, &ListStatus::Watching(t), vt, interactive);
        last_render = logging::now_ms();
    }
    Ok(())
}

/// Status garis atas blok daftar.
pub(super) enum ListStatus {
    /// sedang menunggu jawaban server (x dari y akun)
    Refreshing(usize, usize),
    /// segaris penuh selesai
    Final,
    /// mode pantau langsung — jam terakhir pembaruan
    Watching(String),
}

/// Baris milik tampilan realtime (mode pantau) — bentuknya sama dengan
/// `ListRow` tetapi tanpa penanda aktif (penanda ditangani pemanggil).
pub(super) struct RtRow {
    idx: usize,
    email: String,
    buckets: Option<Vec<taillog::BucketPct>>,
    note: String,
}

/// Susun satu baris tampilan daftar: email, kuota (hasil API menang, cache
/// log/meta cadangan), dan keterangan sebab — logika sama persis dengan
/// tampilan lama, hanya dipisah agar bisa dipanggil ulang untuk pembaruan
/// realtime.
pub(super) fn build_list_row(
    n: &str,
    idx: usize,
    active_name: Option<&str>,
    active_log_buckets: Option<Vec<taillog::BucketPct>>,
    fresh: &std::collections::HashMap<String, (Option<Vec<taillog::BucketPct>>, u16)>,
) -> RtRow {
    let mut email = String::from("-");
    let mut buckets: Option<Vec<taillog::BucketPct>> = None;
    let _ = (|| -> Option<()> {
        let acc = store::load_account(n).ok()?;
        email = store::display_name(store::account_identity(&acc.cred_obj).as_ref(), "-");
        let meta = &acc.meta;
        let is_active = active_name == Some(n);
        let api_fresh = fresh.get(n).and_then(|(b, _)| b.clone());
        if is_active {
            if let Some(bk) = api_fresh {
                // hasil API segar menang untuk akun aktif (endpoint resmi)
                buckets = Some(bk);
            } else if let Some(lb) = &active_log_buckets {
                // cadangan: data log aplikasi (paling segar yang tersedia)
                buckets = Some(lb.clone());
            } else {
                buckets = meta_buckets(meta);
            }
        } else if let Some((fb, st)) = fresh.get(n) {
            if let Some(bk) = fb {
                buckets = Some(bk.clone());
            } else if *st != 200 {
                // API gagal -> data terakhir yang tersimpan
                buckets = meta_buckets(meta);
            }
            // status 200 tanpa plan: memang belum ada plan — jangan pakai cache
        } else {
            buckets = meta_buckets(meta);
        }
        Some(())
    })();
    // keterangan sebab kuota kosong, supaya tidak lagi jadi teka-teki
    let note = match fresh.get(n) {
        Some((b, 200)) if b.is_none() && buckets.is_none() => {
            String::from("  <- belum ada plan (klaim dulu: zr klaim)")
        }
        Some((_, 401)) | Some((_, 403)) => {
            let bisa_pulih = store::load_account(n)
                .ok()
                .and_then(|a| store::load_chat_session_token(&a.meta))
                .is_some();
            if bisa_pulih {
                String::from("  <- token ditolak server (bisa dipulihkan otomatis: zr refresh)")
            } else {
                String::from("  <- token ditolak server")
            }
        }
        Some((_, 0)) if buckets.is_none() => String::from("  <- server tidak menjawab"),
        _ => String::new(),
    };
    RtRow { idx, email, buckets, note }
}

/// Render blok tabel daftar (realtime in-place maupun fallback polos).
pub(super) fn render_list_block(rows: &[RtRow], status: &ListStatus, with_hint: bool) -> String {
    let rows_buckets: Vec<Option<Vec<taillog::BucketPct>>> = rows.iter().map(|r| r.buckets.clone()).collect();
    let (row_brackets, col_w) = taillog::layout_bucket_brackets(&rows_buckets);
    // email ditepati sampai lebar email terpanjang + 2 spasi; nomor satu digit
    // diberi spasi tambahan DI LUAR kurung supaya tulisannya sejajar dengan
    // baris nomor dua digit
    let w = rows.iter().map(|r| r.email.chars().count()).max().unwrap_or(10).max(10) + 2;
    let iw = rows.len().to_string().len();
    let mut out = String::new();
    match status {
        ListStatus::Refreshing(done, total) => {
            out.push_str(&format!("    kuota: menyegarkan dari server … {}/{}\n", done, total))
        }
        ListStatus::Final => out.push_str(&format!("    {} akun — kuota segar dari server\n", rows.len())),
        ListStatus::Watching(t) => out.push_str(&format!(
            "    PANTAU LANGSUNG — terakhir diperbarui {} — perubahan kuota/token tampil otomatis; tekan tombol apa pun untuk berhenti\n",
            t
        )),
    }
    for (r, rb) in rows.iter().zip(&row_brackets) {
        let extra = match rb {
            Some(v) => {
                let parts: Vec<String> = v
                    .iter()
                    .enumerate()
                    .map(|(i, b)| format!("{:<w$}", b, w = col_w[i]))
                    .collect();
                format!("  {}", parts.join(" "))
            }
            None => String::new(),
        };
        out.push_str(&format!(
            "    [{}]{} {}{}{}\n",
            r.idx,
            " ".repeat(iw - r.idx.to_string().len()),
            store::pad_end(&r.email, w),
            extra,
            r.note
        ));
    }
    if with_hint {
        // tampil sejak render pertama — terlihat seperti proses yang berjalan
        out.push_str("    [Enter] kembali ke menu ...\n");
    }
    out
}

/// Kanvas blok daftar: baris logis terakhir yang dirender. Pembaruan
/// berikutnya dibandingkan dengannya — hanya baris yang berubah yang ditulis
/// ulang, sehingga tidak ada clear-all + repaint (sumber kedip).
pub(super) struct ListCanvas {
    lines: Vec<String>,
}

impl ListCanvas {
    fn empty() -> Self {
        ListCanvas { lines: Vec::new() }
    }
}

/// Cetak/mutakhirkan blok tabel TANPA KEDIP:
/// - gambar pertama: tulis blok (tanpa newline terakhir — kursor berakhir di
///   akhir baris terakhir, jadi inilah posisi awal diff berikutnya);
/// - pembaruan: bandingkan baris demi baris, tulis ulang HANYA baris yang
///   berubah (kursor berpindah presisi, `\x1b[2K` per baris) — bila tidak ada
///   yang berubah, tidak ada output sama sekali;
/// - tinggi berubah (resize console): repaint penuh sekali blok.
/// Invariant posisi kursor setelah setiap panggilan: di akhir baris terakhir.
pub(super) fn print_list_block(canvas: &mut ListCanvas, rows: &[RtRow], status: &ListStatus, vt: bool, with_hint: bool) {
    let block = render_list_block(rows, status, with_hint);
    let new_lines: Vec<String> = block.lines().map(|s| s.to_string()).collect();
    if !vt {
        // tanpa VT (stdout di-pipe / console tua): cetak blok penuh apa adanya
        if !canvas.lines.is_empty() {
            logging::out_raw("\n");
        }
        logging::out_raw(&block);
        canvas.lines = new_lines;
        return;
    }
    let n = new_lines.len();
    if canvas.lines.is_empty() {
        logging::out_raw(block.trim_end_matches('\n'));
        canvas.lines = new_lines;
        return;
    }
    if n != canvas.lines.len() {
        // tinggi berubah: repaint penuh satu blok (jarang — resize console)
        logging::out_raw(&format!("\r\x1b[{}A\x1b[J", canvas.lines.len() - 1));
        logging::out_raw(block.trim_end_matches('\n'));
        canvas.lines = new_lines;
        return;
    }
    // diff baris — tanpa clear layar, tanpa blank flash
    let mut seq = String::new();
    let mut last: Option<usize> = None;
    for (i, (old, new)) in canvas.lines.iter().zip(new_lines.iter()).enumerate() {
        if old == new {
            continue;
        }
        let from = last.unwrap_or(n - 1);
        if i <= from {
            seq.push('\r');
            if from - i > 0 {
                seq.push_str(&format!("\x1b[{}A", from - i));
            }
        } else {
            if i - from > 0 {
                seq.push_str(&format!("\x1b[{}B", i - from));
            }
            seq.push('\r');
        }
        seq.push_str("\x1b[2K");
        seq.push_str(new);
        last = Some(i);
    }
    if let Some(i) = last {
        if i < n - 1 {
            seq.push_str(&format!("\x1b[{}B", n - 1 - i));
        }
    }
    if !seq.is_empty() {
        logging::out_raw(&seq);
    }
    canvas.lines = new_lines;
}

pub(super) fn meta_buckets(meta: &Value) -> Option<Vec<taillog::BucketPct>> {
    taillog::meta_buckets_from(meta)
}

/// Kedaluwarsa (epoch ms) oauth:zai:access_token milik snapshot, bila JWT-nya
/// membawa klaim exp. Token tanpa exp dianggap tak berbatas -> None.
pub(super) fn access_token_exp_ms(cred_obj: &Map<String, Value>) -> Option<i64> {
    let tok = net::decrypt_field(cred_obj, "oauth:zai:access_token");
    let p = crypt::jwt_payload(&tok)?;
    let exp = p.get("exp")?.as_f64()?;
    Some((exp * 1000.0) as i64)
}

