// integrasi/toolchains.rs — Provisioning runtime (Node, Chrome, Camoufox, Rust, uv, Java, Dart)
use super::*;

// ---------------------------------------------------------------------------
// Node.js / npm (otomatis unduh LTS portabel tanpa UAC bila belum ada / lama)
// ---------------------------------------------------------------------------

pub(super) fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let clean = s.trim().trim_start_matches('v');
    let core = clean.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let maj: u32 = it.next()?.parse().ok()?;
    let min: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let pat: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    Some((maj, min, pat))
}

pub(super) fn node_memenuhi(v: (u32, u32, u32), req: NodeReq) -> bool {
    match req {
        NodeReq::Min(maj, min) => (v.0, v.1) >= (maj, min),
        NodeReq::ChromeDevtools => {
            (v.0 == 20 && v >= (20, 19, 0))
                || (v.0 == 22 && v >= (22, 12, 0))
                || v.0 >= 23
        }
        NodeReq::Rea => {
            (v.0 == 22 && v >= (22, 23, 4))
                || (v.0 == 24 && v >= (24, 22, 1))
                || v >= (26, 12, 1)
        }
    }
}

pub(super) fn versi_node(node: &Path) -> Option<(u32, u32, u32)> {
    let s = keluaran(node, &["-v"])?;
    parse_semver(&s)
}

pub(super) fn npm_for_node(node: &Path) -> Option<PathBuf> {
    let p = node.with_file_name(if cfg!(windows) { "npm.cmd" } else { "npm" });
    p.is_file().then_some(p)
}

pub(super) fn node_kandidat() -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_file() {
            let key = p.to_string_lossy().to_lowercase();
            if seen.insert(key) {
                out.push(p);
            }
        }
    };
    for p in which_all("node") {
        push(p);
    }
    if let Ok(rd) = std::fs::read_dir(tools_dir()) {
        let mut managed: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .map(|n| n.to_string_lossy().to_lowercase().starts_with("nodejs"))
                        .unwrap_or(false)
            })
            .collect();
        managed.sort();
        managed.reverse();
        for dir in managed {
            push(dir.join(if cfg!(windows) { "node.exe" } else { "node" }));
        }
    }
    out
}

pub(super) fn cari_node(req: NodeReq) -> Option<(PathBuf, (u32, u32, u32))> {
    for p in node_kandidat() {
        if npm_for_node(&p).is_none() {
            continue;
        }
        if let Some(v) = versi_node(&p) {
            if node_memenuhi(v, req) {
                return Some((p, v));
            }
        }
    }
    None
}

pub(super) fn node_exe() -> Option<PathBuf> {
    node_kandidat().into_iter().next()
}

pub(super) fn npm_cmd() -> Option<PathBuf> {
    for n in node_kandidat() {
        if let Some(p) = npm_for_node(&n) {
            return Some(p);
        }
    }
    which("npm")
}

pub(super) fn winget_install(id: &str, label: &str, cx: &Ctx) -> Result<(), String> {
    let wg = which("winget").ok_or_else(|| format!("{label} belum terpasang dan winget tidak tersedia."))?;
    (cx.log)(&format!("Fallback memasang {label} lewat winget (mungkin muncul jendela izin Windows)…"));
    jalankan(
        &wg,
        &[
            "install",
            "-e",
            "--id",
            id,
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
        None,
        cx,
    )
    .map(|_| ())
}

/// Pilih rilis Node.js LTS terbaru (zip portabel Windows) yang memenuhi `req`.
pub(super) fn pilih_rilis_node_lts(index: &Value, arch_zip: &str, req: NodeReq) -> Option<String> {
    let arr = index.as_array()?;
    let cocok = |e: &Value, wajib_lts: bool| -> Option<String> {
        if wajib_lts && !e["lts"].is_string() {
            return None;
        }
        let ver = e["version"].as_str()?;
        let sem = parse_semver(ver)?;
        if !node_memenuhi(sem, req) {
            return None;
        }
        let has_zip = e["files"]
            .as_array()
            .map(|fs| fs.iter().any(|f| f.as_str() == Some(arch_zip)))
            .unwrap_or(false);
        has_zip.then(|| ver.to_string())
    };
    arr.iter()
        .find_map(|e| cocok(e, true))
        .or_else(|| arr.iter().find_map(|e| cocok(e, false)))
}

pub(super) fn pasang_node_portabel(req: NodeReq, cx: &Ctx) -> Result<PathBuf, String> {
    let arch = if cfg!(target_arch = "aarch64") { "win-arm64" } else { "win-x64" };
    let arch_zip = format!("{arch}-zip");
    let index = fetch_json("https://nodejs.org/dist/index.json", "daftar rilis Node.js", cx)?;
    let ver = pilih_rilis_node_lts(&index, &arch_zip, req)
        .ok_or_else(|| format!("Tidak menemukan rilis Node.js portabel yang memenuhi {}.", req.label()))?;
    let url = format!("https://nodejs.org/dist/{ver}/node-{ver}-{arch}.zip");
    let kerja = folder_kerja("node");
    let zip = kerja.0.join(format!("node-{ver}-{arch}.zip"));
    unduh(&url, &zip, &format!("Node.js {ver} LTS"), None, cx)?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let akar = akar_tunggal(&x).ok_or("Struktur arsip Node.js tidak dikenali.")?;

    std::fs::create_dir_all(tools_dir()).map_err(|e| e.to_string())?;
    let mut tujuan = tools_dir().join("nodejs");
    if hapus_folder(&tujuan).is_err() {
        // Folder nodejs lama sedang dipakai proses lain (mis. MCP aktif): pakai folder berversi.
        tujuan = tools_dir().join(format!("nodejs-{ver}"));
        hapus_folder(&tujuan)?;
    }
    std::fs::rename(&akar, &tujuan)
        .or_else(|_| salin_rek(&akar, &tujuan))
        .map_err(|e| format!("Gagal memindahkan Node.js ke {}: {e}", tujuan.display()))?;

    // Samakan perilaku npm portabel dengan MSI resmi agar paket global selalu masuk %APPDATA%\npm.
    let npmrc = tujuan.join("node_modules").join("npm").join("npmrc");
    if let Some(p) = npmrc.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::write(&npmrc, "prefix=${APPDATA}\\npm\r\n");
    let _ = std::fs::create_dir_all(appdata().join("npm"));

    tambah_path_user(&tujuan, cx);
    tambah_path_user(&appdata().join("npm"), cx);

    let node = tujuan.join("node.exe");
    if !node.is_file() || npm_for_node(&node).is_none() {
        return Err("node.exe atau npm.cmd tidak ditemukan setelah ekstrak Node.js.".into());
    }
    (cx.log)(&format!("Node.js {ver} portabel dipasang di {}", tujuan.display()));
    Ok(node)
}

pub(super) fn pastikan_node(req: NodeReq, cx: &Ctx) -> Result<PathBuf, String> {
    if let Some((node, (a, b, c))) = cari_node(req) {
        (cx.log)(&format!("Memakai Node.js v{a}.{b}.{c}: {}", node.display()));
        if node.starts_with(tools_dir()) {
            if let Some(dir) = node.parent() {
                tambah_path_user(dir, cx);
            }
        }
        return Ok(node);
    }
    if let Some(old) = node_exe() {
        let v = keluaran(&old, &["-v"]).unwrap_or_else(|| String::from("lama"));
        (cx.log)(&format!(
            "Node.js terpasang ({v}) belum memenuhi {} — memasang Node.js LTS portabel otomatis…",
            req.label()
        ));
    } else {
        (cx.log)(&format!(
            "Node.js belum terpasang — mengunduh & memasang Node.js LTS portabel otomatis ({})…",
            req.label()
        ));
    }
    (cx.progress)("Menyiapkan Node.js LTS…");
    match pasang_node_portabel(req, cx) {
        Ok(node) => Ok(node),
        Err(err) => {
            (cx.log)(&format!("Unduh Node.js portabel gagal ({err}) — mencoba fallback winget…"));
            winget_install("OpenJS.NodeJS.LTS", "Node.js", cx)?;
            cari_node(req)
                .map(|(p, _)| p)
                .ok_or_else(|| format!("Node.js yang memenuhi {} belum terdeteksi setelah instalasi.", req.label()))
        }
    }
}

pub(super) fn npm_pkg_dir(pkg: &str) -> Option<PathBuf> {
    let cari_di = |root: PathBuf| -> Option<PathBuf> {
        let mut p = root;
        for seg in pkg.split('/') {
            p.push(seg);
        }
        p.join("package.json").is_file().then_some(p)
    };
    if let Some(p) = cari_di(appdata().join("npm").join("node_modules")) {
        return Some(p);
    }
    let npm = npm_cmd()?;
    let root = keluaran(&npm, &["root", "-g"]).map(PathBuf::from)?;
    cari_di(root)
}

/// Path script JS milik `bin` di package.json paket global.
pub(super) fn npm_bin_script(pkg: &str, bin: &str) -> Option<PathBuf> {
    let dir = npm_pkg_dir(pkg)?;
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).ok()?).ok()?;
    let rel = match &v["bin"] {
        Value::String(s) => s.clone(),
        Value::Object(m) => m.get(bin)?.as_str()?.to_string(),
        _ => return None,
    };
    let p = dir.join(rel.trim_start_matches("./"));
    p.is_file().then_some(p)
}

pub(super) fn npm_install_spec(node: &Path, spec: &str, ignore_scripts: bool, cx: &Ctx) -> Result<(), String> {
    let npm = npm_for_node(node)
        .or_else(npm_cmd)
        .ok_or("npm tidak ditemukan (biasanya ikut Node.js).")?;
    let node_dir = node.parent().unwrap_or_else(|| Path::new(""));
    let prefix = appdata().join("npm");
    let _ = std::fs::create_dir_all(&prefix);
    let prefix_s = prefix.to_string_lossy().to_string();

    let run = |skip_scripts: bool| {
        let mut args = vec!["install", "-g", "--no-fund", "--no-audit"];
        if skip_scripts {
            args.push("--ignore-scripts");
        }
        args.push(spec);
        jalankan_ext(&npm, &args, None, &[node_dir], &[("npm_config_prefix", &prefix_s)], cx)
    };

    if ignore_scripts {
        run(true)?;
        return Ok(());
    }
    match run(false) {
        Ok(_) => Ok(()),
        Err(err) => {
            let low = err.to_lowercase();
            if low.contains("node-gyp") || low.contains("gyp err") || low.contains("msb") || low.contains("better-sqlite3") {
                (cx.log)("Skrip build native (node-gyp) gagal karena tidak ada C++ Build Tools — mengulang dengan biner prebuilt (--ignore-scripts)…");
                run(true)?;
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

pub(super) fn npm_install_for_node(node: &Path, pkg: &str, ignore_scripts: bool, cx: &Ctx) -> Result<(), String> {
    let spec = format!("{pkg}@latest");
    npm_install_spec(node, &spec, ignore_scripts, cx)
}

/// Jika `node` default di PATH sistem lebih tua dari syarat (mis. HKLM punya Node lama),
/// buat shim CLI di `zr-tools\bin` yang langsung memanggil `node` portabel yang sesuai.
pub(super) fn pastikan_shim_node_cli(node: &Path, req: NodeReq, pkg: &str, cli_bins: &[&str], cx: &Ctx) {
    let default_ok = which("node")
        .and_then(|p| versi_node(&p))
        .map(|v| node_memenuhi(v, req))
        .unwrap_or(false);
    if default_ok {
        return;
    }
    for bin in cli_bins {
        if let Some(script) = npm_bin_script(pkg, bin) {
            let isi = format!("@echo off\n\"{}\" \"{}\" %*\n", node.display(), script.display());
            if tulis_shim(bin, &isi, cx).is_ok() {
                tambah_path_user(&tools_bin(), cx);
            }
        }
    }
}

pub(super) fn npm_uninstall(pkg: &str, cx: &Ctx) -> Result<(), String> {
    let npm = npm_cmd().ok_or("npm tidak ditemukan.")?;
    let prefix = appdata().join("npm");
    let prefix_s = prefix.to_string_lossy().to_string();
    let node_dir = npm.parent().unwrap_or_else(|| Path::new(""));
    jalankan_ext(
        &npm,
        &["uninstall", "-g", pkg],
        None,
        &[node_dir],
        &[("npm_config_prefix", &prefix_s)],
        cx,
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Chrome / Chrome for Testing (untuk Chrome DevTools MCP & Reverse API)
// ---------------------------------------------------------------------------

pub(super) fn chrome_portabel_exe() -> PathBuf {
    tools_dir().join("chrome").join("chrome.exe")
}

pub(super) fn cari_chrome_sistem() -> Option<PathBuf> {
    let cand = [
        PathBuf::from("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"),
        PathBuf::from("C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe"),
        local_appdata().join("Google").join("Chrome").join("Application").join("chrome.exe"),
    ];
    if let Some(p) = cand.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    for p in which_all("chrome") {
        if !p.starts_with(tools_dir()) && p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("exe")).unwrap_or(false) {
            return Some(p);
        }
    }
    None
}

/// Kembalikan `(path_chrome_exe, apakah_portabel_kelolaan_zr)`.
pub(super) fn cari_chrome() -> Option<(PathBuf, bool)> {
    if let Some(p) = cari_chrome_sistem() {
        return Some((p, false));
    }
    let port = chrome_portabel_exe();
    if port.is_file() {
        return Some((port, true));
    }
    None
}

/// Tautkan Chrome portabel ke lokasi standar user `%LOCALAPPDATA%\Google\Chrome\Application`
/// lewat junction NTFS (tanpa admin/UAC) agar Puppeteer, Playwright, chrome-devtools CLI,
/// maupun pemeriksaan agent langsung mendeteksi Chrome secara native.
pub(super) fn pastikan_chrome_junction(portabel_dir: &Path, cx: &Ctx) -> Option<PathBuf> {
    let std_dir = local_appdata().join("Google").join("Chrome").join("Application");
    let std_exe = std_dir.join("chrome.exe");
    if std_exe.is_file() {
        return Some(std_exe);
    }
    if std_dir.exists() {
        return None;
    }
    if let Some(parent) = std_dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let cmd_exe = system32("cmd.exe");
    let link_s = std_dir.to_string_lossy().to_string();
    let target_s = portabel_dir.to_string_lossy().to_string();
    let mk = format!("mklink /J \"{link_s}\" \"{target_s}\"");
    let mut c = siapkan(&cmd_exe, &["/C", &mk], None);
    c.stdout(Stdio::null()).stderr(Stdio::null());
    if c.status().map(|s| s.success()).unwrap_or(false) && std_exe.is_file() {
        (cx.log)(&format!("Chrome portabel ditautkan ke {}", std_dir.display()));
        return Some(std_exe);
    }
    None
}

pub(super) fn tulis_cd4a_config(chrome_exe: &Path, cx: &Ctx) {
    let p = local_appdata().join("Google").join("cd4a").join("config.json");
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut v = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("executablePath".into(), Value::String(chrome_exe.to_string_lossy().to_string()));
    }
    if let Ok(body) = serde_json::to_string_pretty(&v) {
        if std::fs::write(&p, format!("{body}\n")).is_ok() {
            (cx.log)(&format!("Config chrome-devtools CLI ditulis: {}", p.display()));
        }
    }
}

pub(super) fn pastikan_chrome(cx: &Ctx) -> Result<(PathBuf, bool), String> {
    if let Some(p) = cari_chrome_sistem() {
        (cx.log)(&format!("Memakai Chrome: {}", p.display()));
        return Ok((p, false));
    }
    let port = chrome_portabel_exe();
    if port.is_file() {
        if let Some(dir) = port.parent() {
            if let Some(std_exe) = pastikan_chrome_junction(dir, cx) {
                return Ok((std_exe, false));
            }
        }
        tulis_cd4a_config(&port, cx);
        (cx.log)(&format!("Memakai Chrome portabel: {}", port.display()));
        return Ok((port, true));
    }
    (cx.log)("Google Chrome belum terpasang — mengunduh Chrome for Testing portabel otomatis…");
    let meta = fetch_json(
        "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json",
        "Chrome for Testing",
        cx,
    )?;
    let stable = &meta["channels"]["Stable"];
    let ver = stable["version"].as_str().unwrap_or("stable");
    let downloads = stable["downloads"]["chrome"]
        .as_array()
        .ok_or("Daftar unduhan Chrome for Testing tidak ditemukan.")?;
    let url = downloads
        .iter()
        .find(|d| d["platform"].as_str() == Some("win64"))
        .or_else(|| downloads.iter().find(|d| d["platform"].as_str() == Some("win32")))
        .and_then(|d| d["url"].as_str())
        .ok_or("URL Chrome for Testing Windows tidak ditemukan.")?;

    let kerja = folder_kerja("chrome");
    let zip = kerja.0.join("chrome-win64.zip");
    unduh(url, &zip, &format!("Chrome {ver}"), None, cx)?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let akar = akar_tunggal(&x).ok_or("Struktur arsip Chrome for Testing tidak dikenali.")?;
    let tujuan = tools_dir().join("chrome");
    hapus_folder(&tujuan)?;
    std::fs::create_dir_all(tools_dir()).map_err(|e| e.to_string())?;
    std::fs::rename(&akar, &tujuan)
        .or_else(|_| salin_rek(&akar, &tujuan))
        .map_err(|e| format!("Gagal memasang Chrome portabel: {e}"))?;
    let exe = tujuan.join("chrome.exe");
    if !exe.is_file() {
        return Err("chrome.exe tidak ditemukan setelah ekstrak Chrome for Testing.".into());
    }
    let _ = tulis_shim("chrome", &format!("@echo off\n\"{}\" %*\n", exe.display()), cx);
    tambah_path_user(&tools_bin(), cx);
    (cx.log)(&format!("Chrome {ver} portabel dipasang di {}", exe.display()));
    if let Some(std_exe) = pastikan_chrome_junction(&tujuan, cx) {
        return Ok((std_exe, false));
    }
    tulis_cd4a_config(&exe, cx);
    Ok((exe, true))
}

// ---------------------------------------------------------------------------
// Camoufox browser binary (untuk Camofox Browser MCP)
// ---------------------------------------------------------------------------

pub(super) fn camoufox_cache_dir() -> PathBuf {
    local_appdata().join("camoufox").join("camoufox").join("Cache")
}

pub(super) fn camoufox_ready() -> bool {
    for k in ["CAMOUFOX_EXECUTABLE", "CAMOUFOX_EXECUTABLE_PATH", "CAMOFOX_EXECUTABLE_PATH"] {
        if let Ok(v) = std::env::var(k) {
            if !v.trim().is_empty() && Path::new(v.trim()).is_file() {
                return true;
            }
        }
    }
    let cache = camoufox_cache_dir();
    cache.join("version.json").is_file() || cache.join("camoufox.exe").is_file()
}

/// Camoufox 152.0.4-beta.30 tidak mengenal field Juggler baru (`legacyInterceptor`)
/// yang diperkenalkan di playwright-core >= 1.60; pin ke 1.58.2 bila versi lebih baru.
pub(super) fn camofox_playwright_ok(pkg_dir: &Path) -> bool {
    let p = pkg_dir.join("node_modules").join("playwright-core").join("package.json");
    let Ok(raw) = std::fs::read_to_string(&p) else {
        return true;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return true;
    };
    match v["version"].as_str().and_then(parse_semver) {
        Some((maj, min, _)) => (maj, min) < (1, 60),
        None => true,
    }
}

pub(super) fn pastikan_camoufox_browser(node: &Path, pkg_dir: &Path, cx: &Ctx) -> Result<(), String> {
    let node_dir = node.parent().unwrap_or_else(|| Path::new(""));
    // Pastikan playwright-core kompatibel dengan protokol Firefox Juggler milik Camoufox.
    if !camofox_playwright_ok(pkg_dir) {
        if let Some(npm) = npm_for_node(node).or_else(npm_cmd) {
            (cx.log)("Menyesuaikan playwright-core@1.58.2 agar kompatibel dengan protokol Camoufox…");
            (cx.progress)("Menyesuaikan playwright-core@1.58.2…");
            jalankan_ext(
                &npm,
                &[
                    "install",
                    "--no-save",
                    "--omit=dev",
                    "--no-fund",
                    "--no-audit",
                    "--ignore-scripts",
                    "playwright-core@1.58.2",
                ],
                Some(pkg_dir),
                &[node_dir],
                &[],
                cx,
            )?;
        }
    }
    // Verifikasi binding prebuilt better-sqlite3 bisa dimuat oleh Node.
    let bs3 = pkg_dir.join("node_modules").join("better-sqlite3");
    if bs3.is_dir() {
        let cek = keluaran_ext(
            node,
            &["-e", "require('./node_modules/better-sqlite3'); console.log('ok')"],
            Some(pkg_dir),
            &[node_dir],
        );
        if cek.is_none() {
            (cx.log)("Peringatan: prebuilt better-sqlite3 belum cocok dengan arsitektur ini — mencoba verifikasi ulang…");
        }
    }
    if camoufox_ready() {
        (cx.log)("Browser anti-deteksi Camoufox sudah terpasang.");
        return Ok(());
    }
    (cx.log)("Mengunduh browser anti-deteksi Camoufox (±300 MB)…");
    (cx.progress)("Mengunduh browser Camoufox…");
    let dl_script = pkg_dir.join("lib").join("camoufox-download.js");
    let post_script = pkg_dir.join("postinstall.js");
    let unset_env = [
        ("CAMOFOX_SKIP_DOWNLOAD", ""),
        ("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", ""),
    ];
    if dl_script.is_file() {
        let s = dl_script.to_string_lossy().to_string();
        jalankan_ext(node, &[&s], Some(pkg_dir), &[node_dir], &unset_env, cx)?;
    } else if post_script.is_file() {
        let s = post_script.to_string_lossy().to_string();
        jalankan_ext(node, &[&s], Some(pkg_dir), &[node_dir], &unset_env, cx)?;
    }
    if !camoufox_ready() {
        return Err("Browser Camoufox belum terunduh lengkap. Coba klik Perbaiki lagi saat koneksi stabil.".into());
    }
    (cx.log)("Browser Camoufox siap digunakan.");
    Ok(())
}

pub(super) fn camofox_launcher_path() -> PathBuf {
    tools_dir().join("camofox-mcp-launcher.mjs")
}

/// Tulis wrapper MCP untuk Camofox yang otomatis menyalakan server REST lokal
/// (`server.js` di port 9377) saat MCP dipanggil agent sehingga langsung terkoneksi.
pub(super) fn tulis_camofox_launcher(pkg_dir: &Path, mcp_script: &Path, cx: &Ctx) -> Result<PathBuf, String> {
    let server_js = pkg_dir.join("server.js");
    if !server_js.is_file() {
        return Ok(mcp_script.to_path_buf());
    }
    std::fs::create_dir_all(tools_dir()).map_err(|e| e.to_string())?;
    let p = camofox_launcher_path();
    let pkg_json = serde_json::to_string(&pkg_dir.to_string_lossy().to_string()).unwrap();
    let srv_json = serde_json::to_string(&server_js.to_string_lossy().to_string()).unwrap();
    let mcp_json = serde_json::to_string(&mcp_script.to_string_lossy().to_string()).unwrap();
    let body = format!(
        r#"// Auto-launcher Camofox Browser MCP (dibuat oleh ZCode Rotator).
// Otomatis menyalakan server REST Camofox lokal bila belum berjalan agar MCP siap pakai.
import {{ execFileSync, spawn }} from 'node:child_process';
import http from 'node:http';
import {{ pathToFileURL }} from 'node:url';

pub(super) const PKG_DIR = {pkg_json};
pub(super) const SERVER_JS = {srv_json};
pub(super) const MCP_JS = {mcp_json};
pub(super) const PORT = Number(process.env.CAMOFOX_PORT || process.env.PORT || 9377);
pub(super) const BASE_URL = (process.env.CAMOFOX_BASE_URL || `http://127.0.0.1:${{PORT}}`).replace(/\/$/, '');

function checkHealth() {{
  return new Promise((resolve) => {{
    const req = http.get(`${{BASE_URL}}/health`, {{ timeout: 600 }}, (res) => {{
      res.resume();
      resolve((res.statusCode || 0) >= 200 && (res.statusCode || 0) < 500);
    }});
    req.on('error', () => resolve(false));
    req.on('timeout', () => {{ req.destroy(); resolve(false); }});
  }});
}}

function startServerDetached() {{
  if (process.platform === 'win32') {{
    // Pakai PowerShell Start-Process agar proses latar belakang server.js TIDAK mewarisi
    // handle pipe stdio dari klien MCP/CLI (mencegah pipe menggantung saat sesi MCP ditutup).
    const ps = process.env.SystemRoot
      ? `${{process.env.SystemRoot}}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe`
      : 'powershell.exe';
    const psQuote = (s) => "'" + String(s).replace(/'/g, "''") + "'";
    const argQuoted = psQuote('"' + SERVER_JS + '"');
    const psCmd = `Start-Process -FilePath ${{psQuote(process.execPath)}} -ArgumentList ${{argQuoted}} -WorkingDirectory ${{psQuote(PKG_DIR)}} -WindowStyle Hidden`;
    try {{
      execFileSync(ps, ['-NoProfile', '-NonInteractive', '-WindowStyle', 'Hidden', '-Command', psCmd], {{
        stdio: 'ignore',
        windowsHide: true,
        timeout: 8000,
      }});
      return;
    }} catch {{
      // Fallback ke spawn standar bila PowerShell tidak tersedia.
    }}
  }}
  const child = spawn(process.execPath, [SERVER_JS], {{
    cwd: PKG_DIR,
    detached: true,
    stdio: 'ignore',
    windowsHide: true,
    env: {{ ...process.env }},
  }});
  child.unref();
}}

async function ensureRestServer() {{
  if (await checkHealth()) return;
  startServerDetached();
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) {{
    if (await checkHealth()) return;
    await new Promise((r) => setTimeout(r, 300));
  }}
}}

await ensureRestServer();
await import(pathToFileURL(MCP_JS).href);
"#
    );
    std::fs::write(&p, body).map_err(|e| format!("Gagal menulis {}: {e}", p.display()))?;
    (cx.log)(&format!("Auto-launcher Camofox MCP dibuat: {}", p.display()));
    Ok(p)
}

// ---------------------------------------------------------------------------
// Rust / Cargo / rust-analyzer (otomatis pasang via rustup-init tanpa VS)
// ---------------------------------------------------------------------------

pub(super) fn cargo_exe() -> Option<PathBuf> {
    which("cargo").or_else(|| {
        let p = cargo_home().join("bin").join("cargo.exe");
        p.is_file().then_some(p)
    })
}

pub(super) fn rustup_exe() -> Option<PathBuf> {
    which("rustup").or_else(|| {
        let p = cargo_home().join("bin").join("rustup.exe");
        p.is_file().then_some(p)
    })
}

pub(super) fn msvc_tersedia() -> bool {
    for p in which_all("link.exe") {
        let low = p.to_string_lossy().to_lowercase();
        if low.contains("visual studio") || low.contains("buildtools") || low.contains("\\msvc\\") {
            return true;
        }
    }
    let vswhere = PathBuf::from("C:\\Program Files (x86)\\Microsoft Visual Studio\\Installer\\vswhere.exe");
    if vswhere.is_file() {
        if let Some(out) = keluaran(
            &vswhere,
            &[
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ],
        ) {
            if !out.trim().is_empty() {
                return true;
            }
        }
    }
    false
}

pub(super) fn rust_analyzer_tersedia() -> bool {
    if let Some(ru) = rustup_exe() {
        if let Some(p) = keluaran(&ru, &["which", "rust-analyzer"]) {
            if Path::new(p.trim()).is_file() {
                return true;
            }
        }
    }
    which("rust-analyzer")
        .and_then(|p| keluaran(&p, &["--version"]))
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

pub(super) fn rust_component_tersedia(bin: &str) -> bool {
    if let Some(ru) = rustup_exe() {
        if let Some(p) = keluaran(&ru, &["which", bin]) {
            if Path::new(p.trim()).is_file() {
                return true;
            }
        }
    }
    which(bin).is_some()
}

pub(super) fn rustfmt_clippy_tersedia() -> bool {
    rust_component_tersedia("rustfmt") && rust_component_tersedia("clippy-driver")
}

pub(super) fn pastikan_rustfmt_clippy(rustup: Option<&Path>, cx: &Ctx) {
    if rustfmt_clippy_tersedia() {
        return;
    }
    let Some(ru) = rustup else { return };
    (cx.log)("Memasang komponen rustfmt & clippy untuk Rust Anything…");
    (cx.progress)("Memasang rustfmt & clippy…");
    let _ = jalankan(ru, &["component", "add", "rustfmt", "clippy"], None, cx);
}

pub(super) fn rust_anything_asset_cocok(name: &str) -> bool {
    name.starts_with("rust-anything-") && name.ends_with("-x86_64-pc-windows-msvc.zip")
}

pub(super) fn pasang_rust_anything_github(cx: &Ctx) -> Result<(PathBuf, String), String> {
    if cfg!(target_arch = "aarch64") {
        return Err("Rilis prebuilt Windows ARM64 belum tersedia — fallback ke cargo install.".into());
    }
    let (tag, name, url, size) = github_rilis("erkamyaman/rust-anything", &rust_anything_asset_cocok, cx)?;
    (cx.log)(&format!("Mengunduh Rust Anything {tag} ({name})…"));
    let kerja = folder_kerja("rust-anything");
    let zip = kerja.0.join(&name);
    unduh(&url, &zip, &format!("Rust Anything {tag}"), Some(size), cx)?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let src = cari_file_rek(&x, "rust-anything.exe")
        .ok_or("rust-anything.exe tidak ditemukan di arsip rilis GitHub.")?;
    let bin_dir = tools_bin();
    std::fs::create_dir_all(&bin_dir).map_err(|e| format!("Gagal membuat {}: {e}", bin_dir.display()))?;
    let dst = bin_dir.join("rust-anything.exe");
    let tmp = bin_dir.join("rust-anything.exe.zr-tmp");
    std::fs::copy(&src, &tmp).map_err(|e| format!("Gagal menyalin rust-anything.exe: {e}"))?;
    let _ = std::fs::remove_file(&dst);
    std::fs::rename(&tmp, &dst).map_err(|e| format!("Gagal memasang rust-anything.exe: {e}"))?;
    tambah_path_user(&bin_dir, cx);
    // Bila instalasi lama ada di ~/.cargo/bin/rust-anything.exe, selaraskan versinya agar PATH konsisten.
    let cargo_bin_exe = cargo_home().join("bin").join("rust-anything.exe");
    if cargo_bin_exe.is_file() && cargo_bin_exe != dst {
        if std::fs::copy(&dst, &cargo_bin_exe).is_ok() {
            (cx.log)(&format!("Menyelaraskan {} ke {tag}.", cargo_bin_exe.display()));
        }
    }
    (cx.log)(&format!("Rust Anything {tag} dipasang di {}", dst.display()));
    Ok((dst, tag))
}

pub(super) fn pastikan_rust(cx: &Ctx) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(cargo) = cargo_exe() {
        (cx.log)(&format!("Memakai Cargo: {}", cargo.display()));
        return Ok((cargo, rustup_exe()));
    }
    (cx.log)("Rust toolchain (rustup & cargo) belum terpasang — mengunduh rustup-init otomatis…");
    let kerja = folder_kerja("rustup");
    let init = kerja.0.join("rustup-init.exe");
    let (url, host) = if cfg!(target_arch = "aarch64") {
        ("https://win.rustup.rs/aarch64", "aarch64-pc-windows-msvc")
    } else if msvc_tersedia() {
        ("https://win.rustup.rs/x86_64", "x86_64-pc-windows-msvc")
    } else {
        // Tanpa Visual Studio Build Tools, target windows-gnu menyertakan linker rust-mingw mandiri.
        ("https://win.rustup.rs/x86_64", "x86_64-pc-windows-gnu")
    };
    unduh(url, &init, "rustup-init.exe", None, cx)?;
    (cx.log)(&format!("Memasang Rust toolchain ({host}) secara otomatis…"));
    (cx.progress)(&format!("Memasang Rust ({host})…"));
    jalankan(
        &init,
        &[
            "-y",
            "--no-modify-path",
            "--profile",
            "minimal",
            "--default-toolchain",
            "stable",
            "--default-host",
            host,
        ],
        None,
        cx,
    )?;
    tambah_path_user(&cargo_home().join("bin"), cx);
    let cargo = cargo_exe().ok_or("Cargo belum terdeteksi setelah instalasi rustup.")?;
    Ok((cargo, rustup_exe()))
}

// ---------------------------------------------------------------------------
// uv & Python tools (unduh biner langsung dari GitHub + fallback astral.sh)
// ---------------------------------------------------------------------------

pub(super) fn uv_exe() -> Option<PathBuf> {
    which("uv").or_else(|| {
        [
            home().join(".local").join("bin").join("uv.exe"),
            tools_bin().join("uv.exe"),
        ]
        .into_iter()
        .find(|p| p.is_file())
    })
}

pub(super) fn cari_file_rek(dir: &Path, nama_lower: &str) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() {
            if e.file_name().to_string_lossy().to_lowercase() == nama_lower {
                return Some(p);
            }
        } else if p.is_dir() {
            if let Some(found) = cari_file_rek(&p, nama_lower) {
                return Some(found);
            }
        }
    }
    None
}

pub(super) fn pasang_uv_github(cx: &Ctx) -> Result<PathBuf, String> {
    let aset = if cfg!(target_arch = "aarch64") {
        "uv-aarch64-pc-windows-msvc.zip"
    } else {
        "uv-x86_64-pc-windows-msvc.zip"
    };
    let (tag, name, url, size) = github_rilis("astral-sh/uv", &|n| n == aset, cx)?;
    (cx.log)(&format!("Mengunduh uv {tag} ({name})…"));
    let kerja = folder_kerja("uv");
    let zip = kerja.0.join(&name);
    unduh(&url, &zip, &format!("uv {tag}"), Some(size), cx)?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let local_bin = home().join(".local").join("bin");
    std::fs::create_dir_all(&local_bin).map_err(|e| format!("Gagal membuat {}: {e}", local_bin.display()))?;
    let uv_src = cari_file_rek(&x, "uv.exe").ok_or("uv.exe tidak ditemukan di arsip rilis.")?;
    let uv_dst = local_bin.join("uv.exe");
    std::fs::copy(&uv_src, &uv_dst).map_err(|e| format!("Gagal menyalin uv.exe: {e}"))?;
    if let Some(uvx_src) = cari_file_rek(&x, "uvx.exe") {
        let _ = std::fs::copy(&uvx_src, local_bin.join("uvx.exe"));
    }
    tambah_path_user(&local_bin, cx);
    (cx.log)(&format!("uv {tag} dipasang di {}", uv_dst.display()));
    Ok(uv_dst)
}

pub(super) fn pastikan_uv(cx: &Ctx) -> Result<PathBuf, String> {
    if let Some(u) = uv_exe() {
        (cx.log)(&format!("Memakai uv: {}", u.display()));
        return Ok(u);
    }
    (cx.log)("uv belum terpasang — memasang uv secara otomatis…");
    match pasang_uv_github(cx) {
        Ok(u) => Ok(u),
        Err(err) => {
            (cx.log)(&format!("Unduh uv dari GitHub gagal ({err}) — mencoba installer resmi astral.sh…"));
            let ps = system32("WindowsPowerShell\\v1.0\\powershell.exe");
            jalankan(
                &ps,
                &["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", "irm https://astral.sh/uv/install.ps1 | iex"],
                None,
                cx,
            )?;
            tambah_path_user(&home().join(".local").join("bin"), cx);
            uv_exe().ok_or_else(|| String::from("uv belum terdeteksi setelah instalasi."))
        }
    }
}

/// Cari Python 3 asli di PATH (abaikan stub Microsoft Store di WindowsApps).
pub(super) fn cari_python_nyata() -> Option<PathBuf> {
    for bin in ["python", "python3"] {
        for p in which_all(bin) {
            if is_windows_store_stub(&p) {
                continue;
            }
            if let Some(v) = keluaran(&p, &["--version"]) {
                if v.starts_with("Python 3.") {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub(super) fn pastikan_python_cli(uv: &Path, cx: &Ctx) -> Result<(), String> {
    if let Some(py) = cari_python_nyata() {
        (cx.log)(&format!("Python CLI tersedia: {}", py.display()));
        return Ok(());
    }
    (cx.log)("Python belum tersedia di PATH — memasang Python portabel lewat uv…");
    (cx.progress)("Memasang Python portabel lewat uv…");
    if jalankan(uv, &["python", "install", "--default"], None, cx).is_err() {
        let _ = jalankan(uv, &["python", "install"], None, cx);
    }
    tambah_path_user(&home().join(".local").join("bin"), cx);
    Ok(())
}

pub(super) fn playwright_chromium_ready() -> bool {
    let dir = local_appdata().join("ms-playwright");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_lowercase();
        if p.is_dir() && name.starts_with("chromium-") {
            if p.join("chrome-win").join("chrome.exe").is_file()
                || p.join("chrome-win64").join("chrome.exe").is_file()
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn pastikan_playwright_chromium(uv: &Path, pkg: &str, cx: &Ctx) -> Result<(), String> {
    if playwright_chromium_ready() {
        (cx.log)("Playwright Chromium sudah terpasang.");
        return Ok(());
    }
    let tool_dir = keluaran(uv, &["tool", "dir"])
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|| appdata().join("uv").join("tools"));
    let pw = tool_dir.join(pkg).join("Scripts").join("playwright.exe");
    if !pw.is_file() {
        (cx.log)("Peringatan: playwright.exe tidak ditemukan di env tool; melewati unduh Chromium.");
        return Ok(());
    }
    (cx.log)("Mengunduh browser Playwright Chromium untuk mode manual…");
    (cx.progress)("Mengunduh Playwright Chromium…");
    jalankan(&pw, &["install", "chromium"], None, cx)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Reverse API Engineer — konfigurasi siap pakai (auto + opencode free model)
// ---------------------------------------------------------------------------

pub(super) fn reverse_api_config_path() -> PathBuf {
    home().join(".reverse-api").join("config.json")
}

pub(super) fn opencode_siap() -> bool {
    npm_pkg_dir("opencode-ai").is_some()
        && which("opencode")
            .and_then(|p| keluaran(&p, &["--version"]))
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
}

pub(super) fn reverse_api_config_siap() -> bool {
    let p = reverse_api_config_path();
    let Ok(raw) = std::fs::read_to_string(&p) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) else {
        return false;
    };
    let prov = v["agent_provider"].as_str().unwrap_or("chrome-mcp");
    let sdk = v["sdk"].as_str().unwrap_or("claude");
    if prov == "chrome-mcp" {
        return false;
    }
    if prov == "auto" && npm_pkg_dir("rae-playwright-mcp").is_none() {
        return false;
    }
    if sdk == "opencode" {
        return opencode_siap()
            && v["opencode_npx_package"].as_str().unwrap_or("opencode-ai@latest") != "opencode-ai@latest";
    }
    if sdk == "claude" {
        return std::env::var("ANTHROPIC_API_KEY").map(|s| !s.trim().is_empty()).unwrap_or(false);
    }
    true
}

pub(super) fn pastikan_reverse_api_siap(node: &Path, cx: &Ctx) -> Result<(), String> {
    let node_dir = node.parent().unwrap_or_else(|| Path::new(""));
    // 1. Pre-install rae-playwright-mcp@0.0.9 agar `agent_provider: "auto"` langsung menyala <1dtk.
    if npm_pkg_dir("rae-playwright-mcp").is_none() {
        (cx.log)("Memasang rae-playwright-mcp@0.0.9 (mesin browser mode auto)…");
        (cx.progress)("Memasang rae-playwright-mcp…");
        npm_install_spec(node, "rae-playwright-mcp@0.0.9", false, cx)?;
    }

    // 2. Jika belum punya ANTHROPIC_API_KEY, siapkan OpenCode (model gratis big-pickle tanpa API key).
    let punya_anthropic = std::env::var("ANTHROPIC_API_KEY")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !punya_anthropic && !opencode_siap() {
        (cx.log)("Memasang opencode-ai (backend model gratis untuk Reverse API Engineer)…");
        (cx.progress)("Mengunduh opencode-ai…");
        npm_install_for_node(node, "opencode-ai", false, cx)?;
        if let Some(oc_dir) = npm_pkg_dir("opencode-ai") {
            let post = oc_dir.join("postinstall.mjs");
            if post.is_file() {
                let s = post.to_string_lossy().to_string();
                let _ = jalankan_ext(node, &[&s], Some(&oc_dir), &[node_dir], &[], cx);
            }
        }
        tambah_path_user(&appdata().join("npm"), cx);
    }

    // 3. Tulis / perbarui ~/.reverse-api/config.json agar siap pakai tanpa perlu setup manual.
    let cfg_path = reverse_api_config_path();
    if let Some(parent) = cfg_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Gagal membuat {}: {e}", parent.display()))?;
    }
    let mut v = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = v.as_object_mut() {
        let cur_prov = obj.get("agent_provider").and_then(|x| x.as_str()).unwrap_or("");
        if cur_prov.is_empty() || cur_prov == "chrome-mcp" {
            obj.insert("agent_provider".into(), Value::String(String::from("auto")));
        }
        let cur_sdk = obj.get("sdk").and_then(|x| x.as_str()).unwrap_or("");
        if cur_sdk.is_empty() || (cur_sdk == "claude" && !punya_anthropic) {
            let chosen = if punya_anthropic { "claude" } else { "opencode" };
            obj.insert("sdk".into(), Value::String(chosen.to_string()));
        }
        if obj.get("sdk").and_then(|x| x.as_str()) == Some("opencode") {
            obj.entry("opencode_provider").or_insert_with(|| Value::String(String::from("opencode")));
            obj.entry("opencode_model").or_insert_with(|| Value::String(String::from("big-pickle")));
            obj.entry("opencode_auto_start").or_insert_with(|| Value::Bool(true));
            // Pakai `opencode-ai` (bukan `@latest`) agar `npx` langsung memakai paket global yang sudah ter-postinstall.
            obj.insert("opencode_npx_package".into(), Value::String(String::from("opencode-ai")));
        }
    }
    let body = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    std::fs::write(&cfg_path, format!("{body}\n"))
        .map_err(|e| format!("Gagal menulis {}: {e}", cfg_path.display()))?;
    (cx.log)(&format!("Konfigurasi Reverse API Engineer disiapkan di {}", cfg_path.display()));

    // 4. Verifikasi preflight nyata (`--dry-run` harus `"status": "ok"`).
    if let Some(rae) = which("reverse-api-engineer") {
        (cx.progress)("Memverifikasi kesiapan Reverse API Engineer…");
        let out = keluaran(&rae, &["agent", "-p", "preflight check", "-u", "https://example.com", "--dry-run"]);
        if let Some(raw) = out {
            if let Ok(resp) = serde_json::from_str::<Value>(&raw) {
                if resp["status"].as_str() == Some("ok") {
                    (cx.log)("Preflight Reverse API Engineer lulus (status: ok, siap pakai).");
                    return Ok(());
                }
                let err_msg = resp["error"].as_str().unwrap_or("preflight gagal");
                return Err(format!("Preflight Reverse API Engineer gagal: {err_msg}"));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Verifikasi Live MCP & CLI (uji koneksi nyata setelah instalasi)
// ---------------------------------------------------------------------------

/// Uji koneksi nyata server MCP via JSON-RPC stdio (`initialize` -> `tools/list`).
/// Mengembalikan jumlah tool yang berhasil dimuat server MCP.
pub(super) fn verifikasi_mcp_hidup(server: &str, command: &Path, args: &[String], cx: &Ctx) -> Result<usize, String> {
    use std::io::Write;
    (cx.progress)(&format!("Memverifikasi koneksi MCP \"{server}\"…"));
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let mut cmd = siapkan(command, &arg_refs, None);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("MCP \"{server}\" gagal dijalankan: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("stdin MCP tidak tersedia")?;
    let stdout = child.stdout.take().ok_or("stdout MCP tidak tersedia")?;
    let stderr = child.stderr.take().ok_or("stderr MCP tidak tersedia")?;

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut br = BufReader::new(stdout);
        let mut line = String::new();
        while br.read_line(&mut line).unwrap_or(0) > 0 {
            if tx.send(line.clone()).is_err() {
                break;
            }
            line.clear();
        }
    });
    let err_handle = std::thread::spawn(move || {
        let mut s = String::new();
        let mut r = stderr;
        let _ = r.read_to_string(&mut s);
        s
    });

    let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"zcode-rotator","version":"4.0"}}}"#;
    let _ = writeln!(stdin, "{init_req}");
    let _ = stdin.flush();

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut result: Result<usize, String> = Err(format!("MCP \"{server}\" timeout saat verifikasi koneksi."));
    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(rem.min(Duration::from_millis(500))) {
            Ok(line) => {
                let t = line.trim();
                if t.is_empty() || !t.starts_with('{') {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(t) else {
                    continue;
                };
                if v["id"] == json!(1) && v["result"].is_object() {
                    let _ = writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#);
                    let _ = writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#);
                    let _ = stdin.flush();
                } else if v["id"] == json!(2) && v["result"].is_object() {
                    let count = v["result"]["tools"].as_array().map(|a| a.len()).unwrap_or(0);
                    result = Ok(count);
                    break;
                } else if v["error"].is_object() {
                    result = Err(format!("MCP \"{server}\" mengembalikan error: {}", v["error"]));
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(st)) = child.try_wait() {
                    result = Err(format!("MCP \"{server}\" berhenti lebih awal (kode {}).", st.code().unwrap_or(-1)));
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let st = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
                result = Err(format!("MCP \"{server}\" menutup koneksi (kode {st})."));
                break;
            }
        }
    }

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    if let Err(ref mut msg) = result {
        let err_s = err_handle.join().unwrap_or_default();
        let snippet: String = err_s.trim().lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
        if !snippet.is_empty() {
            msg.push_str(&format!(" ({})", snippet.chars().take(220).collect::<String>()));
        }
    }
    if let Ok(n) = result {
        (cx.log)(&format!("Verifikasi MCP \"{server}\" terhubung ({n} tool siap pakai)."));
    }
    result
}

pub(super) fn verifikasi_cli_hidup(bin: &str, cx: &Ctx) {
    if let Some(p) = which(bin) {
        if let Some(out) = keluaran(&p, &["--version"]) {
            let first = out.lines().next().unwrap_or("").trim();
            if !first.is_empty() {
                (cx.log)(&format!("Verifikasi `{bin}` siap pakai: {first}"));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Java (untuk Apktool & Ghidra)
// ---------------------------------------------------------------------------

pub(super) fn versi_jdk(home: &Path) -> Option<u32> {
    if !home.join("bin").join("java.exe").is_file() && !home.join("bin").join("java").is_file() {
        return None;
    }
    let rel = std::fs::read_to_string(home.join("release")).ok()?;
    let line = rel.lines().find(|l| l.starts_with("JAVA_VERSION="))?;
    let v = line.trim_start_matches("JAVA_VERSION=").trim_matches('"');
    let mut it = v.split(['.', '_', '+', '-']);
    let a: u32 = it.next()?.parse().ok()?;
    if a == 1 {
        it.next()?.parse().ok()
    } else {
        Some(a)
    }
}

pub(super) fn kandidat_jdk() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if let Ok(j) = std::env::var("JAVA_HOME") {
        v.push(PathBuf::from(j));
    }
    if let Some(j) = get_env_user("JAVA_HOME") {
        v.push(PathBuf::from(j));
    }
    let scan = |dir: PathBuf, v: &mut Vec<PathBuf>| {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                let n = e.file_name().to_string_lossy().to_lowercase();
                if p.is_dir() && (n.starts_with("jdk") || n.contains("openjdk") || n.starts_with("java")) {
                    v.push(p);
                }
            }
        }
    };
    scan(tools_dir(), &mut v);
    scan(zcode_dir().join("tools"), &mut v);
    for pf in ["C:\\Program Files\\Eclipse Adoptium", "C:\\Program Files\\Java", "C:\\Program Files\\Microsoft", "C:\\Program Files\\Zulu"] {
        scan(PathBuf::from(pf), &mut v);
    }
    if let Some(j) = which("java") {
        if let Some(h) = j.parent().and_then(|b| b.parent()) {
            v.push(h.to_path_buf());
        }
    }
    v
}

pub(super) fn cari_jdk(min: u32) -> Option<(PathBuf, u32)> {
    kandidat_jdk()
        .into_iter()
        .filter_map(|h| versi_jdk(&h).map(|m| (h, m)))
        .filter(|(_, m)| *m >= min)
        .max_by_key(|(_, m)| *m)
}

pub(super) fn pastikan_java_home_env(jdk: &Path, cx: &Ctx) {
    let existing_ok = get_env_user("JAVA_HOME")
        .map(|v| PathBuf::from(v).join("bin").join("java.exe").is_file())
        .unwrap_or(false);
    if !existing_ok {
        let s = jdk.to_string_lossy().to_string();
        set_env_user("JAVA_HOME", Some(&s));
        (cx.log)(&format!("JAVA_HOME disetel ke {s}"));
    }
}

pub(super) fn pastikan_jdk(min: u32, cx: &Ctx) -> Result<PathBuf, String> {
    if let Some((h, m)) = cari_jdk(min) {
        (cx.log)(&format!("Memakai JDK {m}: {}", h.display()));
        pastikan_java_home_env(&h, cx);
        return Ok(h);
    }
    let fitur = min.max(25);
    (cx.log)(&format!("JDK ≥ {min} tidak ditemukan — mengunduh Eclipse Temurin {fitur}…"));
    let url = format!(
        "https://api.adoptium.net/v3/binary/latest/{fitur}/ga/windows/x64/jdk/hotspot/normal/eclipse"
    );
    let kerja = folder_kerja("jdk");
    let zip = kerja.0.join("jdk.zip");
    unduh(&url, &zip, &format!("Temurin JDK {fitur}"), None, cx)?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let akar = akar_tunggal(&x).ok_or("Struktur arsip JDK tidak dikenali.")?;
    let tujuan = tools_dir().join(format!("jdk-{fitur}"));
    hapus_folder(&tujuan)?;
    std::fs::create_dir_all(tools_dir()).map_err(|e| e.to_string())?;
    std::fs::rename(&akar, &tujuan).or_else(|_| salin_rek(&akar, &tujuan)).map_err(|e| e.to_string())?;
    pastikan_java_home_env(&tujuan, cx);
    (cx.log)(&format!("JDK {fitur} dipasang di {}", tujuan.display()));
    Ok(tujuan)
}

pub(super) fn tulis_shim(nama: &str, isi: &str, cx: &Ctx) -> Result<PathBuf, String> {
    let bin = tools_bin();
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let p = bin.join(format!("{nama}.cmd"));
    std::fs::write(&p, isi.replace('\n', "\r\n")).map_err(|e| format!("Gagal menulis {}: {e}", p.display()))?;
    (cx.log)(&format!("Shim dibuat: {}", p.display()));
    Ok(p)
}

// ---------------------------------------------------------------------------
// Dart SDK
// ---------------------------------------------------------------------------

pub(super) fn dart_exe() -> Option<PathBuf> {
    let cand = [
        local_appdata().join("dart-sdk").join("bin").join("dart.exe"),
        zcode_dir().join("tools").join("flutter").join("bin").join("cache").join("dart-sdk").join("bin").join("dart.exe"),
        PathBuf::from("C:\\src\\flutter\\bin\\cache\\dart-sdk\\bin\\dart.exe"),
        PathBuf::from("C:\\flutter\\bin\\cache\\dart-sdk\\bin\\dart.exe"),
        local_appdata().join("flutter").join("bin").join("cache").join("dart-sdk").join("bin").join("dart.exe"),
    ];
    which("dart.exe").or_else(|| cand.into_iter().find(|p| p.is_file()))
}

pub(super) fn versi_dart_lengkap(dart: &Path) -> Option<String> {
    let s = keluaran(dart, &["--version"])?;
    let idx = s.find("version:")?;
    let v = s[idx + 8..].trim();
    let tok = v.split_whitespace().next()?;
    let clean = tok.split(['-', '+']).next()?;
    (!clean.is_empty()).then(|| clean.to_string())
}

pub(super) fn versi_dart(dart: &Path) -> Option<(u32, u32)> {
    let v = versi_dart_lengkap(dart)?;
    let mut it = v.split(|c: char| !c.is_ascii_digit());
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

pub(super) fn pasang_dart_sdk(cx: &Ctx) -> Result<PathBuf, String> {
    let kerja = folder_kerja("dart");
    let zip = kerja.0.join("dart.zip");
    unduh(
        "https://storage.googleapis.com/dart-archive/channels/stable/release/latest/sdk/dartsdk-windows-x64-release.zip",
        &zip,
        "Dart SDK",
        None,
        cx,
    )?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let src = x.join("dart-sdk");
    if !src.is_dir() {
        return Err("Struktur arsip Dart SDK tidak dikenali.".into());
    }
    let tujuan = local_appdata().join("dart-sdk");
    hapus_folder(&tujuan)?;
    std::fs::rename(&src, &tujuan).or_else(|_| salin_rek(&src, &tujuan)).map_err(|e| e.to_string())?;
    tambah_path_user(&tujuan.join("bin"), cx);
    let dart = tujuan.join("bin").join("dart.exe");
    if !dart.is_file() {
        return Err("dart.exe tidak ditemukan setelah ekstrak.".into());
    }
    (cx.log)(&format!("Dart SDK dipasang di {}", tujuan.display()));
    Ok(dart)
}

