// rotasi/standby.rs — Kolam akun siaga (spare-pool.json) & eksekutor pergantian akun
use super::*;
use super::policy::*;
use super::watcher::{cek_aktif, paksa_model_pasca_switch, patch_meta_dari_balance};

/// Penjaga ROTASI_JALAN - pastikan flag lepas di semua jalur keluar.
struct KunciRotasi;
impl KunciRotasi {
    fn coba() -> Option<Self> {
        ROTASI_JALAN
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            .then_some(KunciRotasi)
    }
}
impl Drop for KunciRotasi {
    fn drop(&mut self) {
        ROTASI_JALAN.store(false, Ordering::SeqCst);
    }
}

// ---------- kolam akun siaga (pre-validated standby pool, 0ms switch) ----------

#[derive(Clone, Debug)]
pub(super) struct AkunSiaga {
    nama: String,
    token: String,
    persen: f64,
    dicek_ms: i64,
}

pub(super) fn kolam_siaga() -> &'static Mutex<Vec<AkunSiaga>> {
    static K: OnceLock<Mutex<Vec<AkunSiaga>>> = OnceLock::new();
    K.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn tulis_kolam_ke_disk(kolam: &[AkunSiaga]) {
    let items: Vec<crate::hosthook::SpareItem> = kolam
        .iter()
        .map(|a| crate::hosthook::SpareItem {
            name: a.nama.clone(),
            token: a.token.clone(),
            percent: a.persen,
        })
        .collect();
    crate::hosthook::tulis_spare_pool(&items);
}

/// Ambil 1 akun sehat yang sudah tervalidasi dari kolam siaga (0ms, tanpa tunggu HTTP).
pub(super) fn ambil_dari_kolam_siaga(aktif: &str, ambang: f64, now: i64) -> Option<(String, f64)> {
    let left = daftar_ditinggal();
    let mut g = kolam_siaga().lock().unwrap();
    g.retain(|a| {
        a.nama != aktif
            && now - a.dicek_ms < SIAGA_TTL_MS
            && a.persen > ambang
            && !baru_ditinggal(&a.nama, &left, now, ambang, Some(a.persen))
    });
    if g.is_empty() {
        return None;
    }
    let terpilih = g.remove(0);
    tulis_kolam_ke_disk(&g);
    Some((terpilih.nama, terpilih.persen))
}

/// Tandai kuota model terkunci pada meta akun sebagai 0% (habis) agar tidak
/// terpilih kembali dari cache saat sinyal lambat.
pub(super) fn tandai_meta_habis(nama: &str, model: &str) {
    if nama.is_empty() {
        return;
    }
    let _ = (|| -> Option<()> {
        let mp = store::account_dir(nama).join("meta.json");
        let mut m: Map<String, Value> = serde_json::from_str(&std::fs::read_to_string(&mp).ok()?).ok()?;
        let t = norm_model(model);
        if let Some(arr) = m.get_mut("lastModels").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                let n = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !n.is_empty() && norm_model(n) == t {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert(String::from("percent"), json!(0.0));
                    }
                }
            }
        }
        if let Some(arr) = m.get_mut("lastBuckets").and_then(|v| v.as_array_mut()) {
            for item in arr.iter_mut() {
                let n = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !n.is_empty() && norm_model(n) == t {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert(String::from("percent"), json!(0.0));
                    }
                }
            }
        }
        store::save_account_meta(nama, &m);
        Some(())
    })();
}

/// Segarkan kolam akun siaga di latar belakang (validasi paralel, tidak
/// pernah menahan loop_watcher). Bila sinyal putus total, tetap isi
/// `spare-pool.json` dari cache meta terbaik agar `zr-hook.cjs` selalu siap.
pub(super) async fn segarkan_kolam_siaga(s: &Setelan) -> Option<String> {
    // Akun yang login tidak tersimpan: tak ada snapshot yang perlu dikecualikan.
    let Ok(aktif) = asal_rotasi(&store::deteksi_aktif()) else {
        return None;
    };
    let now = logging::now_ms();
    let left = daftar_ditinggal();
    let mut saat_ini: Vec<AkunSiaga> = {
        let mut g = kolam_siaga().lock().unwrap();
        g.retain(|a| {
            a.nama != aktif
                && now - a.dicek_ms < SIAGA_TTL_MS
                && a.persen > s.threshold_percent
                && !baru_ditinggal(&a.nama, &left, now, s.threshold_percent, Some(a.persen))
        });
        g.clone()
    };
    if saat_ini.len() >= SIAGA_POOL_TARGET {
        tulis_kolam_ke_disk(&saat_ini);
        return saat_ini.first().map(|a| a.token.clone());
    }

    let names = store::list_account_names();
    let persen_fn = |n: &str| -> Option<f64> {
        store::load_account(n).ok().and_then(|a| persen_model_dari_meta(&a.meta, &s.model))
    };
    let kandidat = urutan_kandidat(&aktif, s.threshold_percent, &names, &persen_fn, &left, now);
    let sudah_ada: Vec<String> = saat_ini.iter().map(|a| a.nama.clone()).collect();
    let butuh = SIAGA_POOL_TARGET.saturating_sub(saat_ini.len());
    let calon: Vec<(String, String, Option<f64>)> = kandidat
        .into_iter()
        .filter(|k| !sudah_ada.contains(&k.nama))
        .filter_map(|k| {
            let acc = store::load_account(&k.nama).ok()?;
            let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
            if jwt.is_empty() {
                None
            } else {
                Some((k.nama, jwt, k.persen))
            }
        })
        .take((butuh + 2).min(6))
        .collect();

    if !calon.is_empty() {
        let model_target = s.model.clone();
        let futs = calon.iter().map(|(nama, jwt, _)| {
            let nama = nama.clone();
            let jwt = jwt.clone();
            let m = model_target.clone();
            async move {
                let (st, bal) = net::fetch_account_balance_ex(&jwt).await;
                if st == 200 {
                    if let Some(b) = &bal {
                        patch_meta_dari_balance(&nama, b);
                    }
                    let pct = bal.as_ref().and_then(|b| persen_model_dari_balance(b, &m));
                    (nama, jwt, st, pct)
                } else {
                    (nama, jwt, st, None)
                }
            }
        });
        let hasil = futures_util::future::join_all(futs).await;
        let ts = logging::now_ms();
        for (nama, jwt, st, pct) in hasil {
            if st == 200 {
                if let Some(p) = pct {
                    if p > s.threshold_percent && saat_ini.len() < SIAGA_POOL_TARGET {
                        saat_ini.push(AkunSiaga {
                            nama,
                            token: jwt,
                            persen: p,
                            dicek_ms: ts,
                        });
                    }
                }
            }
        }
    }

    // Fallback sinyal lemot/offline: bila server gagal dihubungi dan kolam
    // masih kosong, isi spare-pool.json dari kandidat cache meta (> ambang)
    // supaya zr-hook.cjs tetap punya peluru cadangan saat offline/brownout.
    if saat_ini.is_empty() {
        let mut fallback_items: Vec<crate::hosthook::SpareItem> = Vec::new();
        for (nama, jwt, pct_opt) in calon.iter() {
            if let Some(p) = pct_opt {
                if *p > s.threshold_percent {
                    fallback_items.push(crate::hosthook::SpareItem {
                        name: nama.clone(),
                        token: jwt.clone(),
                        percent: *p,
                    });
                    if fallback_items.len() >= SIAGA_POOL_TARGET {
                        break;
                    }
                }
            }
        }
        if !fallback_items.is_empty() {
            let tok = fallback_items.first().map(|x| x.token.clone());
            crate::hosthook::tulis_spare_pool(&fallback_items);
            return tok;
        }
    }

    saat_ini.sort_by(|a, b| {
        let ra = rank(Some(a.persen), s.threshold_percent);
        let rb = rank(Some(b.persen), s.threshold_percent);
        ra.cmp(&rb)
            .then_with(|| b.persen.partial_cmp(&a.persen).unwrap_or(std::cmp::Ordering::Equal))
    });
    let tok = saat_ini.first().map(|a| a.token.clone());
    tulis_kolam_ke_disk(&saat_ini);
    *kolam_siaga().lock().unwrap() = saat_ini;
    tok
}

/// Sinkronkan pergantian akun yang sudah dilakukan duluan secara in-flight
/// oleh `zr-hook.cjs` di dalam proses `app-server`.
pub(super) async fn sinkron_hook_swap(status: &Arc<Mutex<Status>>, s: &Setelan) -> bool {
    let Some(sw) = crate::hosthook::ambil_hook_swapped() else {
        return false;
    };
    let aktif_sebelum = store::detect_active_account()
        .map(|(n, _)| n)
        .unwrap_or_default();
    let mut tujuan = sw.name.trim().to_string();
    if tujuan.is_empty() {
        for n in store::list_account_names() {
            if let Ok(acc) = store::load_account(&n) {
                let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                if jwt == sw.token {
                    tujuan = n;
                    break;
                }
            }
        }
    }
    if tujuan.is_empty() || tujuan == aktif_sebelum {
        return false;
    }
    let mut pct_tujuan: Option<f64> = None;
    {
        let mut g = kolam_siaga().lock().unwrap();
        if let Some(pos) = g.iter().position(|a| a.nama == tujuan) {
            pct_tujuan = Some(g.remove(pos).persen);
            tulis_kolam_ke_disk(&g);
        }
    }
    if pct_tujuan.is_none() {
        pct_tujuan = store::load_account(&tujuan)
            .ok()
            .and_then(|a| persen_model_dari_meta(&a.meta, &s.model));
    }
    if !aktif_sebelum.is_empty() {
        tandai_meta_habis(&aktif_sebelum, &s.model);
        push_ditinggal(&aktif_sebelum, "kuota");
    }
    let alasan = String::from("failover in-flight (zr-hook 0ms tanpa putus sesi)");
    logging::log_info_quiet(&format!(
        "[ROTASI] Sinkron failover in-flight: {} -> {} ({:.0}% {})",
        if aktif_sebelum.is_empty() { "?" } else { &aktif_sebelum },
        tujuan,
        pct_tujuan.unwrap_or(100.0),
        s.model
    ));
    if zproc::perform_switch(&tujuan, zproc::SwitchMode::Hot, false).await.is_ok() {
        taillog::set_last_balance(None);
        catat_ganti(&aktif_sebelum, &tujuan, &alasan, &s.model);
        let model_ok = paksa_model_pasca_switch(&s.model).await;
        let now = logging::now_ms();
        let mut st = status.lock().unwrap();
        st.last = Some(GantiTerakhir {
            at_ms: now,
            from: aktif_sebelum,
            to: tujuan.clone(),
            reason: alasan,
            model: s.model.clone(),
        });
        st.aktif = tujuan;
        st.aktif_percent = pct_tujuan;
        st.model_ok = model_ok;
        st.warning = String::new();
    }
    let s_klon = s.clone();
    tokio::spawn(async move {
        let _ = segarkan_kolam_siaga(&s_klon).await;
    });
    true
}

/// Satu percobaan rotasi: cek gate, ambil dari kolam siaga (0ms) atau validasi
/// paralel kandidat terbaik (dengan fallback cache bila sinyal lambat), ganti
/// akun lewat jalur ganti-langsung, tegakkan model terkunci, dan bila dipicu
/// penghentian reaktif lanjutkan percakapan secara otomatis.
pub(super) async fn coba_rotasi(status: &Arc<Mutex<Status>>, s: &Setelan, o: &CobaOpsi) -> Result<Option<RingkasRotasi>, String> {
    let _kunci = match KunciRotasi::coba() {
        Some(k) => k,
        None => return Err(String::from("rotasi lain sedang berjalan")),
    };
    let now = logging::now_ms();

    // masa jaga pilihan manual pengguna (menu [1]/[2] tanpa rotasi) - hormati.
    // KECUALI jalur reaktif atau mid_stream: akun yang kuotanya habis/kritis
    // harus tetap ditinggal.
    if !o.paksa && !o.reaktif && !o.mid_stream {
        let st = store::load_state();
        let hold = st
            .get("manualHoldUntil")
            .and_then(|v| v.as_str())
            .and_then(store::parse_iso_ms)
            .unwrap_or(0);
        if hold > now {
            let mnt = (hold - now + 59_999) / 60_000;
            status.lock().unwrap().warning = format!("pilihan manual dijaga ({} mnt lagi)", mnt);
            return Err(format!("pilihan manual pengguna dijaga ({} mnt lagi)", mnt));
        }
    }

    // akun aktif saat ini
    let aktif = match asal_rotasi(&store::deteksi_aktif()) {
        Ok(a) => a,
        Err(alasan) => {
            status.lock().unwrap().warning = format!(
                "credentials.json ZCode tidak terbaca: {}. Rotasi otomatis ditahan sampai file itu bisa dibaca.",
                alasan
            );
            return Err(format!("credentials.json ZCode tidak terbaca: {}", alasan));
        }
    };

    let ambang_eff = if o.mid_stream {
        s.threshold_percent.max(MID_STREAM_PCT)
    } else {
        s.threshold_percent
    };

    // Debounce pintar: jangan pernah menahan pergantian selama 90 detik bila
    // kuota akun aktif memang sudah <= ambang atau gagal reaktif. Hanya cegah
    // pergantian ganda dari akun asal yang SAMA dalam < 2.5 detik.
    if !o.paksa {
        let last_info = status.lock().unwrap().last.clone().or_else(ganti_terakhir);
        if let Some(last) = last_info {
            if now - last.at_ms < 2500 && (last.from == aktif || last.to == aktif) && !o.reaktif {
                return Err(String::from("pergantian baru saja selesai (<2.5 dtk)"));
            }
        }
        if !o.reaktif && !o.mid_stream {
            let pct_now = status.lock().unwrap().aktif_percent;
            let darurat = pct_now.map_or(false, |p| p <= ambang_eff);
            if !darurat {
                let jeda_ms = (cfg::cfg().min_switch_interval_sec * 1000.0) as i64;
                if let Some(sw) = store::last_switch_ms() {
                    if now - sw < jeda_ms {
                        return Err(format!(
                            "masih dalam jeda antar-pergantian ({:.0} dtk lagi)",
                            (jeda_ms - (now - sw)) / 1000
                        ));
                    }
                }
            }
        }
    }

    // ambang: proaktif hanya pindah bila kuota model terkunci <= ambang efektif.
    if !o.reaktif && !o.paksa && !o.mid_stream {
        let pct = status.lock().unwrap().aktif_percent;
        match pct {
            Some(p) if p > ambang_eff => return Ok(None), // masih sehat - tidak perlu
            Some(p) if p <= ambang_eff && p <= 0.5 && ambang_eff <= 0.5 => {
                // konfirmasi ulang cepat hanya bila pengguna memasang ambang 0%
                let (nama_k, pct_k, http_k) = cek_aktif(s).await;
                {
                    let mut st = status.lock().unwrap();
                    if !nama_k.is_empty() {
                        st.aktif = nama_k;
                    }
                    if http_k == 200 && pct_k.is_some() {
                        st.aktif_percent = pct_k;
                    }
                }
                if http_k == 200 {
                    if let Some(pk) = pct_k {
                        if pk > ambang_eff {
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Pembacaan 0% TIDAK terkonfirmasi ulang (sekarang {:.1}%) - akun tetap dipakai.",
                                pk
                            ));
                            return Ok(None);
                        }
                    }
                }
                // bila sinyal lambat (http_k != 200), tetap lanjut pindah demi mencegah turn mati
            }
            None => return Err(String::from("kuota model terkunci belum terukur - menunggu tick berikutnya")),
            _ => {}
        }
    }

    // urutan kandidat sesuai aturan prioritas
    let names = store::list_account_names();
    let left = daftar_ditinggal();
    let persen_fn = |n: &str| -> Option<f64> {
        store::load_account(n).ok().and_then(|a| persen_model_dari_meta(&a.meta, &s.model))
    };
    let kandidat = urutan_kandidat(&aktif, ambang_eff, &names, &persen_fn, &left, now);
    if kandidat.is_empty() {
        status.lock().unwrap().warning = format!("SEMUA akun tidak tersedia untuk {}", s.model);
        return Err(String::from("tidak ada kandidat (aktif satu-satunya / semua dijaga histeresis)"));
    }
    if o.kering {
        let k = kandidat.first().unwrap();
        status.lock().unwrap().warning = String::new();
        return Ok(Some(RingkasRotasi {
            from: asal_tampil(&aktif).to_string(),
            to: k.nama.clone(),
            persen: k.persen,
            di_bawah_ambang: k.persen.map_or(false, |p| p <= ambang_eff),
        }));
    }

    // JALUR CEPAT 0ms: ambil dari kolam akun siaga yang sudah divalidasi di latar belakang
    let pilihan_akhir: (String, Option<f64>, String) =
        if let Some((nama_siaga, pct_siaga)) = ambil_dari_kolam_siaga(&aktif, ambang_eff, now) {
            (nama_siaga, Some(pct_siaga), String::from("kolam siaga (instan 0ms)"))
        } else {
            // Kolam siaga kosong -> validasi kandidat teratas secara PARALEL
            let ttl_ms = (cfg::cfg().balance_max_age_min * 60.0 * 1000.0) as i64;
            let mut calon_val: Vec<(String, String, Option<f64>, bool)> = Vec::new();
            for k in kandidat.iter().take(MAX_VALIDASI) {
                let Ok(acc) = store::load_account(&k.nama) else { continue };
                let jwt = net::decrypt_field(&acc.cred_obj, "zcodejwttoken");
                if jwt.is_empty() {
                    continue;
                }
                let cache_segar = acc
                    .meta
                    .get("lastBalanceAt")
                    .and_then(|v| v.as_str())
                    .and_then(store::parse_iso_ms)
                    .map_or(false, |t| now - t < ttl_ms);
                calon_val.push((k.nama.clone(), jwt, k.persen, cache_segar));
            }

            let model_target = s.model.clone();
            let futs = calon_val.iter().map(|(nama, jwt, pct_cache, segar)| {
                let nama = nama.clone();
                let jwt = jwt.clone();
                let pct_cache = *pct_cache;
                let segar = *segar;
                let m = model_target.clone();
                async move {
                    let res = tokio::time::timeout(
                        Duration::from_millis(4500),
                        net::fetch_account_balance_ex(&jwt),
                    )
                    .await;
                    let (st, bal) = res.unwrap_or((0, None));
                    (nama, pct_cache, segar, st, bal, m)
                }
            });
            let hasil_val = futures_util::future::join_all(futs).await;

            let mut terkonfirmasi: Vec<(String, f64)> = Vec::new();
            let mut tak_konklusif: Vec<(String, Option<f64>, bool)> = Vec::new();
            let mut habis_dikonfirmasi = 0usize;
            let mut ditolak = 0usize;

            for (nama, pct_cache, segar, st, bal, m) in hasil_val {
                match st {
                    200 => {
                        let real = bal.as_ref().and_then(|b| persen_model_dari_balance(b, &m));
                        if let Some(b) = &bal {
                            patch_meta_dari_balance(&nama, b);
                        }
                        match real {
                            Some(p) if p > 0.0 => terkonfirmasi.push((nama, p)),
                            Some(_) => habis_dikonfirmasi += 1,
                            None => tak_konklusif.push((nama, pct_cache, segar)),
                        }
                    }
                    401 | 403 => {
                        ditolak += 1;
                        logging::log_info_quiet(&format!(
                            "[ROTASI] Kandidat \"{}\" token-nya ditolak server (HTTP {}) - dilewati.",
                            nama, st
                        ));
                    }
                    _ => {
                        tak_konklusif.push((nama, pct_cache, segar));
                    }
                }
            }

            if ditolak > 0 {
                tokio::spawn(crate::zproc::recovery_sweep(false));
            }

            terkonfirmasi.sort_by(|(_, a), (_, b)| {
                let ra = rank(Some(*a), ambang_eff);
                let rb = rank(Some(*b), ambang_eff);
                ra.cmp(&rb)
                    .then_with(|| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal))
            });

            if let Some((n, p)) = terkonfirmasi.first() {
                (n.clone(), Some(*p), String::from("terkonfirmasi server (paralel)"))
            } else {
                // Fallback 1: cache segar (> ambang)
                let mut fresh2: Vec<(&String, f64)> = tak_konklusif
                    .iter()
                    .filter(|(_, _, segar)| *segar)
                    .filter_map(|(n, p, _)| p.map(|v| (n, v)))
                    .collect();
                fresh2.sort_by(|(_, a), (_, b)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
                if let Some((n, p)) = fresh2.first().filter(|(_, p)| *p > 0.0) {
                    ((*n).clone(), Some(*p), String::from("cache segar - server lambat/timeout"))
                } else {
                    // Fallback 2 (SINYAL LAMBAT / BROWNOUT): bila semua cek server timeout
                    // tetapi di meta.json ada kandidat dengan kuota > ambang, TETAP PINDAH
                    // ke kandidat terbaik tersebut agar sesi tidak berhenti karena sinyal lemot!
                    let mut cached_any: Vec<(&String, f64)> = tak_konklusif
                        .iter()
                        .filter_map(|(n, p, _)| p.map(|v| (n, v)))
                        .filter(|(_, p)| *p > ambang_eff)
                        .collect();
                    cached_any.sort_by(|(_, a), (_, b)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
                    if let Some((n, p)) = cached_any.first() {
                        ((*n).clone(), Some(*p), String::from("cache meta darurat (sinyal lambat)"))
                    } else if let Some(k_top) = kandidat.iter().find(|k| k.persen.map_or(false, |p| p > ambang_eff)) {
                        (k_top.nama.clone(), k_top.persen, String::from("cache meta kandidat teratas (sinyal lambat)"))
                    } else if habis_dikonfirmasi > 0 {
                        if habis_terakhir(&s.model).map_or(true, |t| now - t > HABIS_KESEPAKAT_MS) {
                            catat_habis(&s.model);
                            logging::log_warn(&format!(
                                "[ROTASI] SEMUA akun habis untuk {} - chat dibiarkan terbuka, menunggu kuota reset.",
                                s.model
                            ));
                        }
                        status.lock().unwrap().warning = format!("SEMUA akun habis untuk {} - menunggu reset kuota", s.model);
                        return Err(String::from("semua akun habis untuk model terkunci"));
                    } else {
                        status.lock().unwrap().warning = String::from(
                            "tidak ada kandidat yang bisa dikonfirmasi server (jaringan) - menunggu tick berikutnya",
                        );
                        return Err(String::from("tidak ada kandidat terkonfirmasi server - menunggu tick berikutnya"));
                    }
                }
            }
        };

    let (tujuan, persen_akhir, dasar_data) = pilihan_akhir;

    // ---- laksanakan pergantian (jalur mode [2]: ganti-langsung, tanpa restart) ----
    logging::log_info_quiet(&format!(
        "[ROTASI] Pergantian: {} -> {} ({}) [{} - {}]",
        asal_tampil(&aktif),
        tujuan,
        o.alasan,
        match persen_akhir {
            Some(p) => format!("kuota {} {:.0}%", s.model, p),
            None => format!("kuota {} ?", s.model),
        },
        dasar_data
    ));
    match zproc::perform_switch(&tujuan, zproc::SwitchMode::Hot, false).await {
        Ok(_) => {
            taillog::set_last_balance(None); // cache kuota akun lama basi
            if o.reaktif {
                tandai_meta_habis(&aktif, &s.model);
            }
            catat_ganti(asal_tampil(&aktif), &tujuan, &o.alasan, &s.model);
            if !aktif.is_empty() {
                push_ditinggal(&aktif, "kuota");
            }
            // isi ulang kolam siaga di latar belakang agar switch berikutnya tetap 0ms
            let s_bg = s.clone();
            tokio::spawn(async move {
                let _ = segarkan_kolam_siaga(&s_bg).await;
            });
            // tegakkan model terkunci di ZCode yang sedang hidup
            let model_ok = paksa_model_pasca_switch(&s.model).await;
            {
                let mut st = status.lock().unwrap();
                st.last = Some(GantiTerakhir {
                    at_ms: now,
                    from: asal_tampil(&aktif).to_string(),
                    to: tujuan.clone(),
                    reason: o.alasan.clone(),
                    model: s.model.clone(),
                });
                st.aktif = tujuan.clone();
                st.aktif_percent = persen_akhir;
                st.model_ok = model_ok;
                st.warning = String::new();
            }
            logging::log_info_quiet(&format!(
                "[ROTASI] Selesai - akun aktif: {} ({:.0}% {}) - model terkunci {}",
                tujuan,
                persen_akhir.unwrap_or(0.0),
                s.model,
                if model_ok { "OK" } else { "BELUM terverifikasi (dicoba ulang tick berikutnya)" }
            ));
            // Setelah pergantian akun (baik reaktif maupun proaktif mid-stream),
            // selalu cek apakah ada banner error kuota di UI ZCode; bila turn
            // sempat berhenti sepersekian detik sebelum pergantian selesai,
            // otomatis lanjutkan percakapan di akun baru!
            if !o.paksa && !o.kering {
                let st_lanjut = status.clone();
                let tujuan_lanjut = tujuan.clone();
                let pct_lanjut = persen_akhir.unwrap_or(100.0);
                let is_reaktif = o.reaktif;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if let Some(port) = hotsw::discover_debug_port().await {
                        let mut hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                        if hasil_lanjut.starts_with("lewati:") && is_reaktif {
                            // beri waktu render error banner bila baru saja muncul
                            tokio::time::sleep(Duration::from_millis(750)).await;
                            hasil_lanjut = hotsw::lanjutkan_turn(port).await;
                        }
                        if !hasil_lanjut.starts_with("lewati:") {
                            logging::log_info_quiet(&format!(
                                "[ROTASI] Auto-continue percakapan di akun {} ({:.0}%): {}",
                                tujuan_lanjut, pct_lanjut, hasil_lanjut
                            ));
                        }
                        if hasil_lanjut.starts_with("ok") {
                            st_lanjut.lock().unwrap().warning = format!(
                                "kuota akun lama habis -> otomatis pindah ke {} ({:.0}%) & percakapan dilanjutkan",
                                tujuan_lanjut, pct_lanjut
                            );
                        }
                    }
                });
            }
            Ok(Some(RingkasRotasi {
                from: asal_tampil(&aktif).to_string(),
                to: tujuan,
                persen: persen_akhir,
                di_bawah_ambang: persen_akhir.map_or(false, |p| p <= ambang_eff),
            }))
        }
        Err(e) => {
            catat_ganti_gagal(asal_tampil(&aktif), &tujuan, &o.alasan, &s.model, &e.msg);
            logging::log_error(&format!("[ROTASI] Gagal ganti akun ke \"{}\": {}", tujuan, e.msg));
            Err(format!("gagal ganti akun: {}", e.msg))
        }
    }
}


