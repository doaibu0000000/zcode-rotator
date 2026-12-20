// integrasi/installer.rs — Inspeksi status, prasyarat, pasang & hapus menyeluruh
use super::*;

// ---------------------------------------------------------------------------
// Ringkasan Prasyarat (untuk modal detail & CLI)
// ---------------------------------------------------------------------------

pub(super) fn label_node_status(req: NodeReq) -> String {
    match cari_node(req) {
        Some((_, (a, b, c))) => format!("{} (✓ v{a}.{b}.{c})", req.label()),
        None => format!("{} (belum ada — dipasang otomatis)", req.label()),
    }
}

pub fn prasyarat_ringkas(e: &Entri) -> String {
    match &e.resep {
        Resep::McpNpm { node_req, post, .. } => {
            let mut parts = vec![label_node_status(*node_req)];
            match post {
                PostNpm::None => {}
                PostNpm::ChromeBrowser => {
                    let s = match cari_chrome() {
                        Some((_, false)) => "Google Chrome (✓)",
                        Some((_, true)) => "Chrome portabel (✓)",
                        None => "Chrome (belum ada — dipasang otomatis)",
                    };
                    parts.push(s.to_string());
                }
                PostNpm::CamoufoxBrowser => {
                    let s = if camoufox_ready() {
                        "Browser Camoufox (✓)"
                    } else {
                        "Browser Camoufox (belum ada — diunduh otomatis)"
                    };
                    parts.push(s.to_string());
                }
            }
            parts.join(" · ")
        }
        Resep::McpCargo { .. } => {
            let rust_s = if cargo_exe().is_some() {
                "Rust & Cargo (✓)"
            } else {
                "Rust & Cargo (belum ada — dipasang otomatis)"
            };
            let ra_s = if rust_analyzer_tersedia() {
                "rust-analyzer (✓)"
            } else {
                "rust-analyzer (belum ada — dipasang otomatis)"
            };
            format!("{rust_s} · {ra_s}")
        }
        Resep::McpRustAnything => {
            let rust_s = if cargo_exe().is_some() {
                "Rust & Cargo (✓)"
            } else {
                "Rust & Cargo (belum ada — dipasang otomatis)"
            };
            let comp_s = if rustfmt_clippy_tersedia() {
                "rustfmt & clippy (✓)"
            } else {
                "rustfmt & clippy (belum ada — dipasang otomatis)"
            };
            format!("{rust_s} · {comp_s}")
        }
        Resep::McpDart => match dart_exe().and_then(|d| versi_dart(&d)) {
            Some((maj, min)) if (maj, min) >= (3, 9) => format!("Dart SDK ≥ 3.9 (✓ {maj}.{min})"),
            Some((maj, min)) => format!("Dart SDK ≥ 3.9 (terpasang {maj}.{min} — diperbarui otomatis)"),
            None => String::from("Dart SDK ≥ 3.9 (belum ada — dipasang otomatis)"),
        },
        Resep::CliUv {
            pkg,
            python_req,
            need_node,
            ensure_python_cli,
            playwright_chromium,
            need_chrome,
            ..
        } => {
            let mut parts = vec![if uv_exe().is_some() {
                format!("uv & Python {python_req} (✓)")
            } else {
                format!("uv & Python {python_req} (belum ada — dipasang otomatis)")
            }];
            if let Some(req) = need_node {
                parts.push(label_node_status(*req));
            }
            if *ensure_python_cli {
                parts.push(
                    if cari_python_nyata().is_some() {
                        "Python CLI (✓)"
                    } else {
                        "Python CLI (belum ada — dipasang otomatis)"
                    }
                    .to_string(),
                );
            }
            if *need_chrome {
                parts.push(
                    match cari_chrome() {
                        Some((_, false)) => "Google Chrome (✓)",
                        Some((_, true)) => "Chrome portabel (✓)",
                        None => "Chrome (belum ada — dipasang otomatis)",
                    }
                    .to_string(),
                );
            }
            if *playwright_chromium {
                parts.push(
                    if playwright_chromium_ready() {
                        "Playwright Chromium (✓)"
                    } else {
                        "Playwright Chromium (diunduh otomatis)"
                    }
                    .to_string(),
                );
            }
            if *pkg == "reverse-api-engineer" {
                parts.push(
                    if reverse_api_config_siap() {
                        "OpenCode & config auto (✓)"
                    } else {
                        "OpenCode & config auto (disiapkan otomatis)"
                    }
                    .to_string(),
                );
            }
            parts.join(" · ")
        }
        Resep::CliApktool => match cari_jdk(11) {
            Some((_, m)) => format!("JDK ≥ 11 (✓ JDK {m})"),
            None => String::from("JDK ≥ 11 (belum ada — Temurin JDK dipasang otomatis)"),
        },
        Resep::CliGhidra => match cari_jdk(21) {
            Some((_, m)) => format!("JDK ≥ 21 (✓ JDK {m})"),
            None => String::from("JDK ≥ 21 (belum ada — Temurin JDK dipasang otomatis)"),
        },
        Resep::Skills(_) => String::from("Tidak butuh runtime tambahan (file SKILL.md murni)"),
    }
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

pub(super) fn st(state: i32, text: &str, detail: String) -> Status {
    Status { state, text: text.to_string(), detail }
}

pub(super) fn mcp_exec_path_arg(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--executablePath" || a == "-e" {
            return it.next().cloned();
        }
        if let Some(rest) = a.strip_prefix("--executablePath=") {
            return Some(rest.to_string());
        }
    }
    None
}

pub(super) fn status_mcp(server: &str) -> Status {
    let Some(v) = mcp_server(server) else {
        return st(0, "Belum terpasang", String::new());
    };
    let cmd = v["command"].as_str().unwrap_or("").to_string();
    let args: Vec<String> = v["args"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let cmd_ok = !cmd.is_empty() && (Path::new(&cmd).is_file() || which(&cmd).is_some());
    let script_ok = args
        .iter()
        .filter(|a| {
            let p = Path::new(a.as_str());
            p.is_absolute() && matches!(p.extension().and_then(|e| e.to_str()), Some("js" | "mjs" | "cjs"))
        })
        .all(|a| Path::new(a).is_file());
    let short_cmd = Path::new(&cmd).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or(cmd.clone());
    let short_args: Vec<String> = args
        .iter()
        .map(|a| {
            let p = Path::new(a);
            if p.is_absolute() {
                p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or(a.clone())
            } else {
                a.clone()
            }
        })
        .collect();
    let detail = format!("server \"{server}\" · {} {}", short_cmd, short_args.join(" ")).trim().to_string();
    if cmd_ok && script_ok {
        st(1, "Terpasang", detail)
    } else {
        st(2, "Perlu perbaikan", format!("Perintah MCP tidak ditemukan · {detail}"))
    }
}

pub(super) fn status_bins(bins: &[&str]) -> Status {
    let found: Vec<PathBuf> = bins.iter().filter_map(|b| which(b)).collect();
    if found.len() == bins.len() {
        st(1, "Terpasang", found[0].display().to_string())
    } else if !found.is_empty() {
        st(2, "Sebagian", format!("{} dari {} perintah ditemukan", found.len(), bins.len()))
    } else {
        st(0, "Belum terpasang", String::new())
    }
}

pub(super) fn ghidra_dir() -> PathBuf {
    tools_dir().join("ghidra")
}

pub(super) fn versi_ghidra(dir: &Path) -> Option<String> {
    let s = std::fs::read_to_string(dir.join("Ghidra").join("application.properties")).ok()?;
    s.lines()
        .find(|l| l.starts_with("application.version="))
        .map(|l| l.trim_start_matches("application.version=").trim().to_string())
}

pub(super) fn status_ghidra() -> Status {
    let d = ghidra_dir();
    let shim = tools_bin().join("ghidra-headless.cmd");
    if d.join("ghidraRun.bat").is_file() && shim.is_file() {
        let v = versi_ghidra(&d).unwrap_or_default();
        if cari_jdk(21).is_none() {
            return st(2, "Perlu perbaikan", format!("JDK ≥ 21 belum terpasang · Ghidra {v}"));
        }
        return st(1, "Terpasang", format!("Ghidra {v} · {}", d.display()));
    }
    if let Some(ext) = get_env_user("GHIDRA_INSTALL_DIR").map(PathBuf::from) {
        if ext.join("ghidraRun.bat").is_file() {
            if cari_jdk(21).is_none() {
                return st(2, "Perlu perbaikan", format!("JDK ≥ 21 belum terpasang · {}", ext.display()));
            }
            return st(1, "Terpasang", format!("Instalasi eksternal · {}", ext.display()));
        }
    }
    if d.exists() {
        return st(2, "Perlu perbaikan", d.display().to_string());
    }
    st(0, "Belum terpasang", String::new())
}

pub(super) fn status_apktool() -> Status {
    let jar = tools_dir().join("apktool").join("apktool.jar");
    let shim = tools_bin().join("apktool.cmd");
    match (jar.is_file(), shim.is_file()) {
        (true, true) => {
            if cari_jdk(11).is_none() {
                st(2, "Perlu perbaikan", format!("JDK ≥ 11 belum terpasang · {}", shim.display()))
            } else {
                st(1, "Terpasang", shim.display().to_string())
            }
        }
        (true, false) | (false, true) => st(2, "Perlu perbaikan", jar.display().to_string()),
        _ => match which("apktool") {
            Some(p) => {
                if cari_jdk(11).is_none() {
                    st(2, "Perlu perbaikan", format!("JDK ≥ 11 belum terpasang · {}", p.display()))
                } else {
                    st(1, "Terpasang", format!("Instalasi eksternal · {}", p.display()))
                }
            }
            None => st(0, "Belum terpasang", String::new()),
        },
    }
}

pub(super) fn status_skills(pack: &SkillPack) -> Status {
    let dir = skills_dir();
    let ada: Vec<&str> = pack
        .skills
        .iter()
        .filter(|(_, n)| dir.join(n).join("SKILL.md").is_file())
        .map(|(_, n)| *n)
        .collect();
    let total = pack.skills.len();
    let names = pack.skills.iter().map(|(_, n)| *n).collect::<Vec<_>>().join(", ");
    if ada.len() == total {
        st(1, "Terpasang", names)
    } else if !ada.is_empty() {
        let kurang: Vec<&str> = pack.skills.iter().map(|(_, n)| *n).filter(|n| !ada.contains(n)).collect();
        st(2, &format!("{}/{} terpasang", ada.len(), total), format!("Belum: {}", kurang.join(", ")))
    } else {
        st(0, "Belum terpasang", names)
    }
}

pub(super) fn status_mcp_npm(server: &str, cli_bins: &[&str], node_req: NodeReq, post: PostNpm) -> Status {
    let mcp = status_mcp(server);
    let base = if cli_bins.is_empty() {
        mcp
    } else {
        let cli = status_bins(cli_bins);
        let cli_list = cli_bins.join(", ");
        match (mcp.state, cli.state) {
            (1, 1) => st(1, "Terpasang", format!("{} · CLI {cli_list}", mcp.detail)),
            (0, 0) => st(0, "Belum terpasang", format!("MCP \"{server}\" · CLI {cli_list}")),
            (1, _) => st(2, "Perlu lengkapi", format!("{} · CLI {cli_list} belum di PATH", mcp.detail)),
            (0, _) => st(2, "Sebagian", format!("CLI {cli_list} terpasang · MCP \"{server}\" belum terdaftar")),
            _ => st(2, "Perlu perbaikan", format!("{} · CLI {cli_list}", mcp.detail)),
        }
    };
    if base.state != 1 {
        return base;
    }
    // Cek kesesuaian runtime saat MCP sudah terdaftar.
    if let Some(v) = mcp_server(server) {
        let cmd = v["command"].as_str().unwrap_or("");
        let cmd_path = if Path::new(cmd).is_file() {
            Some(PathBuf::from(cmd))
        } else {
            which(cmd)
        };
        if let Some(np) = cmd_path {
            if let Some(ver) = versi_node(&np) {
                if !node_memenuhi(ver, node_req) {
                    return st(
                        2,
                        "Perlu perbaikan",
                        format!("Node.js v{}.{}.{} < {} · {}", ver.0, ver.1, ver.2, node_req.label(), base.detail),
                    );
                }
            }
        }
        match post {
            PostNpm::None => {}
            PostNpm::ChromeBrowser => {
                let args: Vec<String> = v["args"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                    .unwrap_or_default();
                if let Some(ep) = mcp_exec_path_arg(&args) {
                    if !Path::new(&ep).is_file() {
                        return st(
                            2,
                            "Perlu perbaikan",
                            format!("Chrome pada --executablePath tidak ditemukan · {}", base.detail),
                        );
                    }
                } else if cari_chrome_sistem().is_none() {
                    return st(
                        2,
                        "Perlu lengkapi",
                        format!("Google Chrome belum terpasang (klik Lengkapi untuk pasang otomatis) · {}", base.detail),
                    );
                }
            }
            PostNpm::CamoufoxBrowser => {
                if !camoufox_ready() {
                    return st(
                        2,
                        "Perlu lengkapi",
                        format!("Browser Camoufox belum diunduh · {}", base.detail),
                    );
                }
                if let Some(d) = npm_pkg_dir("@askjo/camofox-browser") {
                    if !camofox_playwright_ok(&d) {
                        return st(
                            2,
                            "Perlu lengkapi",
                            format!("playwright-core perlu disesuaikan ke 1.58.2 · {}", base.detail),
                        );
                    }
                }
            }
        }
    }
    base
}

pub(super) fn gabung_status_skill(primary: Status, primary_label: &str, sk: Status, skill_count: usize) -> Status {
    match (primary.state, sk.state) {
        (1, 1) => st(1, "Terpasang", format!("{} · {skill_count} skill ({})", primary.detail, sk.detail)),
        (0, 0) => {
            let head = if primary.detail.is_empty() {
                primary_label.to_string()
            } else {
                primary.detail
            };
            st(0, "Belum terpasang", format!("Mencakup: {head} · {skill_count} skill ({})", sk.detail))
        }
        (1, 0) => st(
            2,
            "Perlu lengkapi",
            format!("{} · {skill_count} skill belum dipasang ({})", primary.detail, sk.detail),
        ),
        (1, 2) => st(2, "Perlu lengkapi", format!("{} · skill {} ({})", primary.detail, sk.text, sk.detail)),
        (0, _) => st(2, "Sebagian", format!("{primary_label} belum terpasang · skill: {}", sk.text)),
        (_, 1) => st(2, &primary.text, format!("{} · {skill_count} skill terpasang", primary.detail)),
        _ => st(2, "Perlu perbaikan", format!("{} · skill: {}", primary.detail, sk.text)),
    }
}

pub fn status(e: &Entri) -> Status {
    let primary = match &e.resep {
        Resep::McpNpm { server, cli_bins, node_req, post, .. } => {
            status_mcp_npm(server, cli_bins, *node_req, *post)
        }
        Resep::McpCargo { server, .. } => {
            let s = status_mcp(server);
            if s.state == 1 && !rust_analyzer_tersedia() {
                st(2, "Perlu lengkapi", format!("komponen rust-analyzer belum terpasang · {}", s.detail))
            } else {
                s
            }
        }
        Resep::McpRustAnything => {
            let mcp = status_mcp("rust-anything");
            let cli_ok = tools_bin().join("rust-anything.exe").is_file() || which("rust-anything").is_some();
            let base = match (mcp.state, cli_ok) {
                (1, true) => st(1, "Terpasang", format!("{} · CLI rust-anything", mcp.detail)),
                (0, false) => st(0, "Belum terpasang", String::from("MCP \"rust-anything\" · CLI rust-anything")),
                (1, false) => st(2, "Perlu lengkapi", format!("{} · CLI rust-anything belum di PATH", mcp.detail)),
                (0, true) => st(2, "Sebagian", String::from("CLI rust-anything terpasang · MCP \"rust-anything\" belum terdaftar")),
                _ => st(2, "Perlu perbaikan", format!("{} · CLI rust-anything", mcp.detail)),
            };
            if base.state == 1 {
                if cargo_exe().is_none() {
                    st(2, "Perlu lengkapi", format!("Rust & Cargo belum terpasang · {}", base.detail))
                } else if !rustfmt_clippy_tersedia() {
                    st(2, "Perlu lengkapi", format!("komponen rustfmt/clippy belum terpasang · {}", base.detail))
                } else {
                    base
                }
            } else {
                base
            }
        }
        Resep::McpDart => {
            let s = status_mcp("dart");
            if s.state == 1 {
                let terlalu_lama = mcp_server("dart")
                    .and_then(|v| v["command"].as_str().map(PathBuf::from))
                    .filter(|p| p.is_file())
                    .or_else(dart_exe)
                    .and_then(|d| versi_dart(&d))
                    .filter(|&(maj, min)| (maj, min) < (3, 9));
                if let Some((maj, min)) = terlalu_lama {
                    st(2, "Perlu perbaikan", format!("Dart SDK {maj}.{min} < 3.9 · {}", s.detail))
                } else {
                    s
                }
            } else {
                s
            }
        }
        Resep::CliUv { pkg, bins, need_node, ensure_python_cli, playwright_chromium, need_chrome, .. } => {
            let s = status_bins(bins);
            if s.state == 1 {
                if let Some(req) = need_node.filter(|req| cari_node(*req).is_none()) {
                    st(2, "Perlu lengkapi", format!("{} belum terpasang · {}", req.label(), s.detail))
                } else if *ensure_python_cli && cari_python_nyata().is_none() {
                    st(2, "Perlu lengkapi", format!("Python CLI belum di PATH · {}", s.detail))
                } else if *need_chrome && cari_chrome().is_none() {
                    st(2, "Perlu lengkapi", format!("Google Chrome belum terpasang · {}", s.detail))
                } else if *playwright_chromium && !playwright_chromium_ready() {
                    st(2, "Perlu lengkapi", format!("Playwright Chromium belum terpasang · {}", s.detail))
                } else if *pkg == "reverse-api-engineer" && !reverse_api_config_siap() {
                    st(2, "Perlu lengkapi", format!("Config siap-pakai & OpenCode belum disiapkan · {}", s.detail))
                } else {
                    s
                }
            } else {
                s
            }
        }
        Resep::CliApktool => status_apktool(),
        Resep::CliGhidra => status_ghidra(),
        Resep::Skills(p) => return status_skills(p),
    };
    if let Some(pack) = e.extra_skills {
        let label = match e.tab {
            Tab::Mcp => "MCP & CLI",
            Tab::Cli => "CLI",
            Tab::Skill => "Skill",
        };
        return gabung_status_skill(primary, label, status_skills(pack), pack.skills.len());
    }
    primary
}

// ---------------------------------------------------------------------------
// Pasang (semua prasyarat dipasang otomatis sebelum/sesudah instalasi utama)
// ---------------------------------------------------------------------------

pub fn pasang(id: &str, cx: &Ctx) -> Hasil {
    let e = cari(id).ok_or_else(|| format!("Item katalog tidak dikenal: {id}"))?;
    (cx.log)(&format!("=== Memasang {} ===", e.nama));
    let mut ringkas: Vec<String> = Vec::new();
    match &e.resep {
        Resep::McpNpm { server, pkg, bin, args, cli_bins, node_req, post } => {
            let node = pastikan_node(*node_req, cx)?;
            let skip_scripts = matches!(post, PostNpm::CamoufoxBrowser);
            npm_install_for_node(&node, pkg, skip_scripts, cx)?;
            tambah_path_user(&appdata().join("npm"), cx);
            pastikan_shim_node_cli(&node, *node_req, pkg, cli_bins, cx);
            let pkg_dir = npm_pkg_dir(pkg)
                .ok_or_else(|| format!("Folder paket {pkg} tidak ditemukan setelah instalasi."))?;
            let script = npm_bin_script(pkg, bin)
                .ok_or_else(|| format!("Script `{bin}` dari paket {pkg} tidak ditemukan setelah instalasi."))?;

            let mut a = vec![script.to_string_lossy().to_string()];
            a.extend(args.iter().map(|s| s.to_string()));

            match post {
                PostNpm::None => {}
                PostNpm::ChromeBrowser => {
                    let (chrome_exe, managed) = pastikan_chrome(cx)?;
                    if managed {
                        a.push(String::from("--executablePath"));
                        a.push(chrome_exe.to_string_lossy().to_string());
                        ringkas.push(String::from("Chrome portabel"));
                    }
                }
                PostNpm::CamoufoxBrowser => {
                    pastikan_camoufox_browser(&node, &pkg_dir, cx)?;
                    let launcher = tulis_camofox_launcher(&pkg_dir, &script, cx)?;
                    a[0] = launcher.to_string_lossy().to_string();
                    ringkas.push(String::from("Browser Camoufox + auto-server"));
                }
            }

            mcp_set(server, &node, &a, cx)?;
            let tools_n = verifikasi_mcp_hidup(server, &node, &a, cx)?;
            if !cli_bins.is_empty() {
                cek_bins(cli_bins)?;
                ringkas.push(format!("MCP ({tools_n} tool) + CLI ({})", cli_bins.join(", ")));
            } else {
                ringkas.push(format!("MCP ({tools_n} tool)"));
            }
        }
        Resep::McpCargo { server, krate, exe } => {
            hentikan_proses_cocok(&[exe], &[exe], cx);
            let (cargo, rustup) = pastikan_rust(cx)?;
            if let Some(ref ru) = rustup {
                if !rust_analyzer_tersedia() {
                    (cx.log)("Memasang komponen rust-analyzer…");
                    (cx.progress)("Memasang komponen rust-analyzer…");
                    jalankan(ru, &["component", "add", "rust-analyzer"], None, cx)?;
                }
            }
            if !rust_analyzer_tersedia() {
                return Err("Komponen rust-analyzer tidak ditemukan. Pastikan rustup terpasang.".into());
            }
            (cx.progress)("cargo install sedang mengompilasi (bisa beberapa menit)…");
            let install_res = jalankan(&cargo, &["install", "--locked", krate], None, cx);
            if let Err(err) = install_res {
                let low = err.to_lowercase();
                if low.contains("link.exe") {
                    if let Some(ref ru) = rustup {
                        (cx.log)("Linker MSVC (link.exe) tidak ditemukan — menyiapkan toolchain GNU portabel (tanpa Visual Studio)…");
                        jalankan(
                            ru,
                            &["toolchain", "install", "stable-x86_64-pc-windows-gnu", "--profile", "minimal"],
                            None,
                            cx,
                        )?;
                        let _ = jalankan(
                            ru,
                            &["component", "add", "--toolchain", "stable-x86_64-pc-windows-gnu", "rust-analyzer"],
                            None,
                            cx,
                        );
                        if jalankan(&cargo, &["+stable-x86_64-pc-windows-gnu", "install", "--locked", krate], None, cx).is_err() {
                            jalankan(&cargo, &["+stable-x86_64-pc-windows-gnu", "install", krate], None, cx)?;
                        }
                    } else {
                        return Err(err);
                    }
                } else {
                    (cx.log)("Mencoba ulang cargo install tanpa --locked…");
                    jalankan(&cargo, &["install", krate], None, cx)?;
                }
            }
            let exe_p = cargo_home().join("bin").join(exe);
            if !exe_p.is_file() {
                return Err(format!("{} tidak ditemukan setelah cargo install.", exe_p.display()));
            }
            tambah_path_user(&cargo_home().join("bin"), cx);
            mcp_set(server, &exe_p, &[], cx)?;
            let tools_n = verifikasi_mcp_hidup(server, &exe_p, &[], cx)?;
            ringkas.push(format!("MCP ({tools_n} tool) + rust-analyzer"));
        }
        Resep::McpRustAnything => {
            hentikan_proses_cocok(&["rust-anything.exe"], &["rust-anything.exe"], cx);
            let (cargo, rustup) = pastikan_rust(cx)?;
            pastikan_rustfmt_clippy(rustup.as_deref(), cx);

            let (exe_p, ver_label) = match pasang_rust_anything_github(cx) {
                Ok(ok) => ok,
                Err(err) => {
                    (cx.log)(&format!("Unduh rilis GitHub gagal ({err}) — beralih ke cargo install rust-anything…"));
                    (cx.progress)("cargo install rust-anything (bisa beberapa menit)…");
                    if jalankan(&cargo, &["install", "--locked", "rust-anything"], None, cx).is_err() {
                        jalankan(&cargo, &["install", "rust-anything"], None, cx)?;
                    }
                    let c_exe = cargo_home().join("bin").join("rust-anything.exe");
                    if !c_exe.is_file() {
                        return Err(format!("{} tidak ditemukan setelah cargo install.", c_exe.display()));
                    }
                    tambah_path_user(&cargo_home().join("bin"), cx);
                    let ver = keluaran(&c_exe, &["--version"])
                        .map(|s| versi_pendek(&s))
                        .unwrap_or_default();
                    (c_exe, ver)
                }
            };

            if !ver_label.is_empty() {
                simpan_rev("mcp-rust-anything", ver_label.trim_start_matches(['v', 'V']));
            }
            let mcp_args = vec![String::from("mcp")];
            mcp_set("rust-anything", &exe_p, &mcp_args, cx)?;
            let tools_n = verifikasi_mcp_hidup("rust-anything", &exe_p, &mcp_args, cx)?;
            verifikasi_cli_hidup("rust-anything", cx);
            ringkas.push(format!("MCP ({tools_n} tool) + CLI (rust-anything)"));
        }
        Resep::McpDart => {
            let mut dart = match dart_exe() {
                Some(d) => d,
                None => pasang_dart_sdk(cx)?,
            };
            let managed_dart = local_appdata().join("dart-sdk");
            let mut perlu_upgrade = false;
            if let Some((maj, min)) = versi_dart(&dart) {
                (cx.log)(&format!("Dart SDK {maj}.{min} · {}", dart.display()));
                if (maj, min) < (3, 9) {
                    (cx.log)("Versi Dart < 3.9 belum punya `dart mcp-server` — memperbarui Dart SDK…");
                    perlu_upgrade = true;
                }
            }
            if !perlu_upgrade && dart.starts_with(&managed_dart) {
                if let (Some(lokal), Some(terbaru)) = (versi_dart_lengkap(&dart), dart_versi_terbaru_remote()) {
                    if versi_lebih_baru(&lokal, &terbaru) {
                        (cx.log)(&format!("Memperbarui Dart SDK {lokal} → {terbaru}…"));
                        hentikan_proses_cocok(&["dart.exe"], &["mcp-server", "dart-sdk\\bin\\dart.exe"], cx);
                        perlu_upgrade = true;
                    }
                }
            }
            if perlu_upgrade {
                dart = pasang_dart_sdk(cx)?;
            }
            let dart_args = vec![String::from("mcp-server")];
            mcp_set("dart", &dart, &dart_args, cx)?;
            let tools_n = verifikasi_mcp_hidup("dart", &dart, &dart_args, cx)?;
            ringkas.push(format!("MCP Dart & Flutter ({tools_n} tool)"));
        }
        Resep::CliUv {
            pkg,
            install_spec,
            bins,
            python_req,
            need_node,
            ensure_python_cli,
            playwright_chromium,
            need_chrome,
        } => {
            let node_opt = if let Some(req) = need_node {
                Some(pastikan_node(*req, cx)?)
            } else {
                None
            };
            let uv = pastikan_uv(cx)?;
            let spec = if install_spec.is_empty() { *pkg } else { *install_spec };
            (cx.progress)(&format!("Memasang {pkg} lewat uv…"));
            jalankan(
                &uv,
                &["tool", "install", "--force", "--upgrade", "--python", python_req, spec],
                None,
                cx,
            )?;
            let _ = jalankan(&uv, &["tool", "update-shell"], None, cx);
            tambah_path_user(&home().join(".local").join("bin"), cx);
            if *ensure_python_cli {
                pastikan_python_cli(&uv, cx)?;
            }
            if *need_chrome {
                let (_, managed) = pastikan_chrome(cx)?;
                if managed {
                    ringkas.push(String::from("Chrome portabel"));
                }
            }
            if *playwright_chromium {
                pastikan_playwright_chromium(&uv, pkg, cx)?;
                ringkas.push(String::from("Chromium"));
            }
            cek_bins(bins)?;
            if *pkg == "reverse-api-engineer" {
                if let Some(ref node) = node_opt {
                    pastikan_reverse_api_siap(node, cx)?;
                    ringkas.push(String::from("OpenCode + mode auto"));
                }
            } else if let Some(first_bin) = bins.first() {
                verifikasi_cli_hidup(first_bin, cx);
            }
            ringkas.push(format!("CLI ({})", bins.join(", ")));
        }
        Resep::CliApktool => return pasang_apktool(cx),
        Resep::CliGhidra => return pasang_ghidra(cx),
        Resep::Skills(p) => return pasang_skills(p, cx),
    }

    if let Some(pack) = e.extra_skills {
        pasang_skills(pack, cx)?;
        ringkas.push(format!("{} skill", pack.skills.len()));
    }

    let note = match e.tab {
        Tab::Mcp => "Terverifikasi & langsung terkoneksi di ZCode.",
        Tab::Cli => "Siap dipakai di terminal & agent ZCode.",
        Tab::Skill => "Siap dipakai di daftar Skills ZCode.",
    };
    Ok(format!("{} terpasang ({}). {note}", e.nama, ringkas.join(" + ")))
}

pub(super) fn cek_bins(bins: &[&str]) -> Result<(), String> {
    let hilang: Vec<&str> = bins.iter().copied().filter(|b| which(b).is_none()).collect();
    if hilang.is_empty() {
        Ok(())
    } else {
        Err(format!("Instalasi selesai tetapi perintah {} tidak ditemukan di PATH.", hilang.join(", ")))
    }
}

pub(super) fn pasang_apktool(cx: &Ctx) -> Hasil {
    let jdk = pastikan_jdk(11, cx)?;
    let (tag, name, url, size) = github_rilis("iBotPeaches/Apktool", &|n| n.starts_with("apktool_") && n.ends_with(".jar"), cx)?;
    (cx.log)(&format!("Rilis Apktool {tag}: {name}"));
    let dir = tools_dir().join("apktool");
    let jar = dir.join("apktool.jar");
    let tmp = dir.join("apktool.jar.part");
    unduh(&url, &tmp, &name, Some(size), cx)?;
    std::fs::rename(&tmp, &jar).map_err(|e| e.to_string())?;
    let java = jdk.join("bin").join("java.exe");
    let isi = format!(
        "@echo off\nsetlocal\nset \"JAVA_EXE={}\"\nif not exist \"%JAVA_EXE%\" set \"JAVA_EXE=java\"\n\"%JAVA_EXE%\" -jar -Xmx1024M -Duser.language=en -Dfile.encoding=UTF8 \"{}\" %*\n",
        java.display(),
        jar.display()
    );
    tulis_shim("apktool", &isi, cx)?;
    tambah_path_user(&tools_bin(), cx);
    simpan_rev("cli-apktool", tag.trim_start_matches(['v', 'V']));
    verifikasi_cli_hidup("apktool", cx);
    Ok(format!("Apktool {tag} terpasang & siap pakai."))
}

pub(super) fn pasang_ghidra(cx: &Ctx) -> Hasil {
    let (tag, name, url, size) = github_rilis(
        "NationalSecurityAgency/ghidra",
        &|n| n.starts_with("ghidra_") && n.ends_with(".zip"),
        cx,
    )?;
    (cx.log)(&format!("Rilis Ghidra {tag}: {name}"));
    let kerja = folder_kerja("ghidra");
    let zip = kerja.0.join(&name);
    unduh(&url, &zip, &name, Some(size), cx)?;
    let x = kerja.0.join("x");
    (cx.log)("Mengekstrak Ghidra (beberapa menit)…");
    ekstrak(&zip, &x, cx)?;
    let _ = std::fs::remove_file(&zip);
    let akar = akar_tunggal(&x).ok_or("Struktur arsip Ghidra tidak dikenali.")?;
    let tujuan = ghidra_dir();
    hapus_folder(&tujuan)?;
    std::fs::create_dir_all(tools_dir()).map_err(|e| e.to_string())?;
    std::fs::rename(&akar, &tujuan).or_else(|_| salin_rek(&akar, &tujuan)).map_err(|e| e.to_string())?;
    drop(kerja);

    let props = std::fs::read_to_string(tujuan.join("Ghidra").join("application.properties")).unwrap_or_default();
    let java_min: u32 = props
        .lines()
        .find(|l| l.starts_with("application.java.min="))
        .and_then(|l| l.trim_start_matches("application.java.min=").trim().parse().ok())
        .unwrap_or(21);
    let jdk = pastikan_jdk(java_min, cx)?;

    let pre = format!(
        "@echo off\nsetlocal\nset \"JAVA_HOME={}\"\nset \"PATH=%JAVA_HOME%\\bin;%PATH%\"\n",
        jdk.display()
    );
    tulis_shim("ghidra", &format!("{pre}call \"{}\" %*\n", tujuan.join("ghidraRun.bat").display()), cx)?;
    tulis_shim(
        "ghidra-headless",
        &format!("{pre}call \"{}\" %*\n", tujuan.join("support").join("analyzeHeadless.bat").display()),
        cx,
    )?;
    tambah_path_user(&tools_bin(), cx);
    set_env_user("GHIDRA_INSTALL_DIR", Some(&tujuan.to_string_lossy()));
    (cx.log)(&format!("GHIDRA_INSTALL_DIR = {}", tujuan.display()));
    Ok(format!(
        "Ghidra {} terpasang. Restart ZCode agar `ghidra` & `ghidra-headless` dikenali.",
        versi_ghidra(&tujuan).unwrap_or(tag)
    ))
}

pub(super) fn pasang_skills(pack: &SkillPack, cx: &Ctx) -> Hasil {
    let kerja = folder_kerja("skill");
    let zip = kerja.0.join("src.zip");
    let url = format!("https://codeload.github.com/{}/zip/refs/heads/{}", pack.repo, pack.branch);
    unduh(&url, &zip, pack.repo, None, cx)?;
    let x = kerja.0.join("x");
    ekstrak(&zip, &x, cx)?;
    let akar = akar_tunggal(&x).ok_or("Struktur arsip repo tidak dikenali.")?;
    let dest_root = skills_dir();
    std::fs::create_dir_all(&dest_root).map_err(|e| format!("Gagal membuat {}: {e}", dest_root.display()))?;

    let mut ok = 0usize;
    let mut lewati: Vec<&str> = Vec::new();
    for (src, name) in pack.skills {
        let s = akar.join(src);
        if !s.join("SKILL.md").is_file() {
            (cx.log)(&format!("Lewati {name}: {src}/SKILL.md tidak ada di repo."));
            lewati.push(name);
            continue;
        }
        (cx.progress)(&format!("Menyalin skill {name}…"));
        let staging = dest_root.join(format!(".{name}.zr-tmp"));
        hapus_folder(&staging)?;
        salin_rek(&s, &staging).map_err(|e| format!("Gagal menyalin {name}: {e}"))?;
        for (sk, from, to) in pack.extra.iter().filter(|(sk, _, _)| sk == name) {
            let f = akar.join(from);
            if f.exists() {
                salin_rek(&f, &staging.join(to)).map_err(|e| format!("Gagal menyalin {from} ke {sk}: {e}"))?;
            } else {
                (cx.log)(&format!("Peringatan: {from} tidak ada di repo."));
            }
        }
        let tujuan = dest_root.join(name);
        hapus_folder(&tujuan)?;
        std::fs::rename(&staging, &tujuan).map_err(|e| format!("Gagal memasang {name}: {e}"))?;
        (cx.log)(&format!("Skill terpasang: {}", tujuan.display()));
        ok += 1;
    }
    if ok == 0 {
        return Err("Tidak ada skill yang berhasil dipasang.".into());
    }
    if let Some((sha, _)) = github_commit_terbaru(pack.repo, pack.branch) {
        simpan_rev(&skill_rev_key(pack), &sha);
    }
    let extra = if lewati.is_empty() { String::new() } else { format!(" ({} dilewati)", lewati.len()) };
    Ok(format!("{ok} skill dipasang ke ~/.zcode/skills{extra}. Siap dipakai di daftar Skills ZCode."))
}

// ---------------------------------------------------------------------------
// Hapus (uninstall menyeluruh: proses aktif, paket, biner, shim, config, cache, skill)
// ---------------------------------------------------------------------------

/// Hapus folder (atau junction NTFS tanpa masuk ke target) dengan retry singkat
/// agar tidak gagal saat proses baru saja dihentikan di Windows.
pub(super) fn hapus_folder_kuat(p: &Path) -> Result<(), String> {
    if !p.exists() && std::fs::symlink_metadata(p).is_err() {
        return Ok(());
    }
    if let Ok(meta) = std::fs::symlink_metadata(p) {
        if meta.file_type().is_symlink() {
            return std::fs::remove_dir(p)
                .or_else(|_| std::fs::remove_file(p))
                .map_err(|e| format!("Gagal melepas tautan {}: {e}", p.display()));
        }
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match std::fs::remove_dir_all(p) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }
    Err(format!(
        "Gagal menghapus {}: {}",
        p.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

#[cfg(windows)]
pub(super) fn hentikan_proses_cocok(exe_allow: &[&str], pola: &[&str], cx: &Ctx) {
    if exe_allow.is_empty() || pola.is_empty() {
        return;
    }
    let exes: Vec<String> = exe_allow
        .iter()
        .map(|s| format!("'{}'", s.to_lowercase().replace('\'', "''")))
        .collect();
    let arr: Vec<String> = pola
        .iter()
        .map(|s| format!("'{}'", s.replace('\'', "''")))
        .collect();
    let self_pid = std::process::id();
    let ps_cmd = format!(
        "$allow = @({}); $pats = @({}); $killed = 0; \
         Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | ForEach-Object {{ \
           if ($_.ProcessId -eq {self_pid} -or $_.ProcessId -eq $PID) {{ return }}; \
           $n = ([string]$_.Name).ToLowerInvariant(); \
           if ($allow -notcontains $n) {{ return }}; \
           $hay = ([string]$_.ExecutablePath) + ' ' + ([string]$_.CommandLine); \
           foreach ($p in $pats) {{ \
             if ($hay.IndexOf($p, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {{ \
               Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue; \
               $killed++; break \
             }} \
           }} \
         }}; \
         if ($killed -gt 0) {{ Write-Output $killed }}",
        exes.join(","),
        arr.join(",")
    );
    let ps = system32("WindowsPowerShell\\v1.0\\powershell.exe");
    let mut cmd = siapkan(&ps, &["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &ps_cmd], None);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    if let Ok(out) = cmd.output() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Ok(n) = s.parse::<usize>() {
            if n > 0 {
                (cx.log)(&format!("Menghentikan {n} proses latar belakang terkait sebelum uninstall…"));
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
}

#[cfg(not(windows))]
pub(super) fn hentikan_proses_cocok(_exe_allow: &[&str], _pola: &[&str], _cx: &Ctx) {}

pub(super) fn npm_semua_bin(pkg: &str) -> Vec<String> {
    let Some(dir) = npm_pkg_dir(pkg) else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(dir.join("package.json")) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    match &v["bin"] {
        Value::String(_) => v["name"]
            .as_str()
            .map(|n| vec![n.rsplit('/').next().unwrap_or(n).to_string()])
            .unwrap_or_default(),
        Value::Object(m) => m.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

pub(super) fn hapus_npm_menyeluruh(pkg: &str, extra_bins: &[&str], cx: &Ctx) -> Result<bool, String> {
    let mut removed = false;
    let mut all_bins: Vec<String> = npm_semua_bin(pkg);
    for b in extra_bins {
        if !all_bins.iter().any(|x| x.eq_ignore_ascii_case(b)) {
            all_bins.push((*b).to_string());
        }
    }
    let pkg_win = format!("node_modules\\{}", pkg.replace('/', "\\"));
    let pkg_unix = format!("node_modules/{pkg}");
    hentikan_proses_cocok(&["node.exe"], &[&pkg_win, &pkg_unix], cx);

    if npm_pkg_dir(pkg).is_some() {
        (cx.progress)(&format!("Menghapus paket npm {pkg}…"));
        if let Err(err) = npm_uninstall(pkg, cx) {
            (cx.log)(&format!("Peringatan npm uninstall {pkg} ({err}) — membersihkan folder sisa langsung…"));
        }
        removed = true;
    }

    // Bersihkan folder paket sisa bila masih tertinggal di %APPDATA%\npm\node_modules
    let npm_root = appdata().join("npm");
    let mut pkg_path = npm_root.join("node_modules");
    for seg in pkg.split('/') {
        pkg_path.push(seg);
    }
    if pkg_path.exists() {
        hapus_folder_kuat(&pkg_path)?;
        (cx.log)(&format!("Folder paket sisa dihapus: {}", pkg_path.display()));
        removed = true;
        // Hapus folder @scope bila sudah kosong
        if pkg.starts_with('@') {
            if let Some(scope_dir) = pkg_path.parent() {
                if std::fs::read_dir(scope_dir).map(|mut r| r.next().is_none()).unwrap_or(false) {
                    let _ = std::fs::remove_dir(scope_dir);
                }
            }
        }
    }

    // Bersihkan seluruh shim CLI sisa di %APPDATA%\npm dan zr-tools\bin
    for b in &all_bins {
        for ext in ["", ".cmd", ".ps1"] {
            let p = npm_root.join(format!("{b}{ext}"));
            if p.is_file() && std::fs::remove_file(&p).is_ok() {
                removed = true;
            }
        }
        let shim = tools_bin().join(format!("{b}.cmd"));
        if shim.is_file() && std::fs::remove_file(&shim).is_ok() {
            removed = true;
        }
    }

    Ok(removed)
}

pub(super) fn uv_tools_root(uv: Option<&Path>) -> PathBuf {
    uv.and_then(|u| keluaran(u, &["tool", "dir"]))
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|| appdata().join("uv").join("tools"))
}

pub(super) fn hapus_cli_uv_menyeluruh(pkg: &str, bins: &[&str], cx: &Ctx) -> Result<bool, String> {
    let uv = uv_exe();
    let tools_root = uv_tools_root(uv.as_deref());
    let pkg_venv = tools_root.join(pkg);
    let local_bin = home().join(".local").join("bin");

    // Kumpulkan semua nama executable milik tool ini (mis. Frida punya 17 biner: frida, frida-ps, frida-trace, dll.)
    let mut exe_names: Vec<String> = bins.iter().map(|b| (*b).to_string()).collect();
    let scripts_dir = pkg_venv.join("Scripts");
    if let Ok(rd) = std::fs::read_dir(&scripts_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    let low = stem.to_lowercase();
                    // Abaikan biner internal venv Python (python, pythonw, pip, activate, dll.)
                    if !matches!(
                        low.as_str(),
                        "python" | "pythonw" | "pip" | "pip3" | "activate" | "deactivate" | "pydoc"
                    ) && !low.starts_with("python3")
                        && !exe_names.iter().any(|x| x.eq_ignore_ascii_case(stem))
                    {
                        exe_names.push(stem.to_string());
                    }
                }
            }
        }
    }

    let ada_venv = pkg_venv.exists();
    let ada_bin = exe_names.iter().any(|b| {
        local_bin.join(format!("{b}.exe")).is_file()
            || local_bin.join(b).is_file()
            || which(b).is_some()
    });
    if !ada_venv && !ada_bin {
        return Ok(false);
    }

    // Hentikan proses yang mungkin masih memakai biner dari venv tool ini
    let mut exe_allow: Vec<String> = vec![String::from("python.exe"), String::from("pythonw.exe")];
    let mut pola: Vec<String> = vec![format!("uv\\tools\\{pkg}")];
    for b in bins {
        exe_allow.push(format!("{b}.exe"));
        pola.push(format!(".local\\bin\\{b}.exe"));
    }
    let exe_refs: Vec<&str> = exe_allow.iter().map(|s| s.as_str()).collect();
    let pola_refs: Vec<&str> = pola.iter().map(|s| s.as_str()).collect();
    hentikan_proses_cocok(&exe_refs, &pola_refs, cx);

    let mut removed = false;
    if let Some(ref u) = uv {
        (cx.progress)(&format!("Menghapus {pkg} lewat uv…"));
        match jalankan(u, &["tool", "uninstall", pkg], None, cx) {
            Ok(_) => removed = true,
            Err(err) => {
                (cx.log)(&format!("Peringatan uv tool uninstall {pkg} ({err}) — melanjutkan pembersihan manual…"));
            }
        }
    }

    // Hapus folder venv sisa bila masih tertinggal
    if pkg_venv.exists() {
        (cx.progress)(&format!("Menghapus lingkungan {pkg}…"));
        hapus_folder_kuat(&pkg_venv)?;
        (cx.log)(&format!("Folder tool uv dihapus: {}", pkg_venv.display()));
        removed = true;
    }

    // Pastikan seluruh biner di ~/.local/bin dan zr-tools/bin bersih
    for name in &exe_names {
        for cand in [
            local_bin.join(format!("{name}.exe")),
            local_bin.join(format!("{name}.cmd")),
            local_bin.join(name),
            tools_bin().join(format!("{name}.cmd")),
        ] {
            if cand.is_file() && std::fs::remove_file(&cand).is_ok() {
                (cx.log)(&format!("Biner sisa dihapus: {}", cand.display()));
                removed = true;
            }
        }
    }

    Ok(removed)
}

pub(super) fn masih_butuh_chrome(exclude_id: &str) -> bool {
    KATALOG.iter().any(|e| {
        if e.id == exclude_id {
            return false;
        }
        let butuh = matches!(
            e.resep,
            Resep::McpNpm { post: PostNpm::ChromeBrowser, .. }
                | Resep::CliUv { need_chrome: true, .. }
        );
        butuh && status(e).state != 0
    })
}

pub(super) fn hapus_chrome_portabel_jika_tidak_dipakai(exclude_id: &str, cx: &Ctx) -> Result<bool, String> {
    if masih_butuh_chrome(exclude_id) {
        return Ok(false);
    }
    let port_dir = tools_dir().join("chrome");
    let mut removed = false;

    // Lepas junction %LOCALAPPDATA%\Google\Chrome\Application HANYA jika benar-benar menunjuk ke zr-tools\chrome
    let std_dir = local_appdata().join("Google").join("Chrome").join("Application");
    if let Ok(meta) = std::fs::symlink_metadata(&std_dir) {
        if meta.file_type().is_symlink() {
            let menunjuk_zr = std::fs::read_link(&std_dir)
                .map(|t| t.to_string_lossy().to_lowercase().contains("zr-tools\\chrome"))
                .unwrap_or(false);
            if menunjuk_zr {
                hentikan_proses_cocok(&["chrome.exe"], &["zr-tools\\chrome\\chrome.exe", "Google\\Chrome\\Application\\chrome.exe"], cx);
                let _ = std::fs::remove_dir(&std_dir);
                (cx.log)(&format!("Tautan Chrome portabel dilepas: {}", std_dir.display()));
                removed = true;
            }
        }
    }

    if port_dir.exists() {
        hentikan_proses_cocok(&["chrome.exe"], &["zr-tools\\chrome\\chrome.exe"], cx);
        (cx.progress)("Menghapus Chrome portabel…");
        hapus_folder_kuat(&port_dir)?;
        (cx.log)(&format!("Chrome portabel dihapus: {}", port_dir.display()));
        removed = true;
    }

    let shim = tools_bin().join("chrome.cmd");
    if shim.is_file() && std::fs::remove_file(&shim).is_ok() {
        removed = true;
    }
    let cd4a = local_appdata().join("Google").join("cd4a");
    if cd4a.exists() {
        let _ = hapus_folder_kuat(&cd4a);
        removed = true;
    }
    Ok(removed)
}

pub(super) fn masih_butuh_jdk(exclude_id: &str) -> bool {
    KATALOG.iter().any(|e| {
        if e.id == exclude_id {
            return false;
        }
        matches!(e.resep, Resep::CliApktool | Resep::CliGhidra) && status(e).state != 0
    })
}

pub(super) fn hapus_jdk_kelolaan_jika_tidak_dipakai(exclude_id: &str, cx: &Ctx) -> bool {
    if masih_butuh_jdk(exclude_id) {
        return false;
    }
    let td = tools_dir();
    let mut removed = false;
    if let Ok(rd) = std::fs::read_dir(&td) {
        for e in rd.flatten() {
            let p = e.path();
            let n = e.file_name().to_string_lossy().to_lowercase();
            if p.is_dir() && n.starts_with("jdk-") {
                if hapus_folder_kuat(&p).is_ok() {
                    (cx.log)(&format!("JDK portabel tidak terpakai dihapus: {}", p.display()));
                    removed = true;
                }
            }
        }
    }
    if removed {
        if let Some(jh) = get_env_user("JAVA_HOME") {
            let low = jh.to_lowercase();
            if low.contains("zr-tools\\jdk-") && !Path::new(&jh).exists() {
                set_env_user("JAVA_HOME", None);
            }
        }
    }
    removed
}

pub(super) fn hapus_skills(pack: &SkillPack, cx: &Ctx) -> Result<usize, String> {
    let dir = skills_dir();
    let mut n = 0;
    for (_, name) in pack.skills {
        let p = dir.join(name);
        if p.exists() {
            hapus_folder_kuat(&p)?;
            (cx.log)(&format!("Skill dihapus: {}", p.display()));
            n += 1;
        }
        let tmp = dir.join(format!(".{name}.zr-tmp"));
        if tmp.exists() {
            let _ = hapus_folder_kuat(&tmp);
        }
    }
    Ok(n)
}

pub fn hapus(id: &str, cx: &Ctx) -> Hasil {
    let e = cari(id).ok_or_else(|| format!("Item katalog tidak dikenal: {id}"))?;
    (cx.log)(&format!("=== Menghapus {} secara menyeluruh ===", e.nama));
    (cx.progress)(&format!("Menghapus {}…", e.nama));
    let mut bagian: Vec<String> = Vec::new();
    match &e.resep {
        Resep::McpNpm { server, pkg, bin, cli_bins, post, .. } => {
            if matches!(post, PostNpm::CamoufoxBrowser) {
                hentikan_proses_cocok(
                    &["node.exe", "camoufox.exe"],
                    &["camofox-mcp-launcher.mjs", "camofox-browser", "camoufox.exe"],
                    cx,
                );
            }
            if mcp_hapus(server, cx)? {
                bagian.push(String::from("MCP"));
            }
            let mut extra_bins: Vec<&str> = cli_bins.to_vec();
            if !extra_bins.contains(bin) {
                extra_bins.push(bin);
            }
            if hapus_npm_menyeluruh(pkg, &extra_bins, cx)? {
                bagian.push(String::from("paket & CLI"));
            }
            match post {
                PostNpm::None => {}
                PostNpm::ChromeBrowser => {
                    let cd4a = local_appdata().join("Google").join("cd4a");
                    if cd4a.exists() {
                        let _ = hapus_folder_kuat(&cd4a);
                    }
                    if hapus_chrome_portabel_jika_tidak_dipakai(id, cx)? {
                        bagian.push(String::from("Chrome portabel"));
                    }
                }
                PostNpm::CamoufoxBrowser => {
                    let launcher = camofox_launcher_path();
                    if launcher.is_file() && std::fs::remove_file(&launcher).is_ok() {
                        (cx.log)(&format!("Auto-launcher dihapus: {}", launcher.display()));
                    }
                    let cam_root = local_appdata().join("camoufox");
                    if cam_root.exists() {
                        (cx.progress)("Menghapus browser Camoufox…");
                        hapus_folder_kuat(&cam_root)?;
                        (cx.log)(&format!("Browser Camoufox dihapus: {}", cam_root.display()));
                        bagian.push(String::from("Browser Camoufox"));
                    }
                    let cam_prof = home().join(".camofox");
                    if cam_prof.exists() {
                        let _ = hapus_folder_kuat(&cam_prof);
                        (cx.log)(&format!("Profil Camofox dihapus: {}", cam_prof.display()));
                    }
                }
            }
        }
        Resep::McpCargo { server, krate, exe } => {
            hentikan_proses_cocok(&[exe], &[exe], cx);
            if mcp_hapus(server, cx)? {
                bagian.push(String::from("MCP"));
            }
            let exe_p = cargo_home().join("bin").join(exe);
            if let Some(cargo) = cargo_exe() {
                (cx.progress)(&format!("Menghapus crate {krate}…"));
                if jalankan(&cargo, &["uninstall", krate], None, cx).is_ok() {
                    bagian.push(String::from("biner Cargo"));
                }
            }
            if exe_p.is_file() {
                std::fs::remove_file(&exe_p)
                    .map_err(|err| format!("Gagal menghapus {}: {err}", exe_p.display()))?;
                if !bagian.iter().any(|b| b == "biner Cargo") {
                    bagian.push(String::from("biner Cargo"));
                }
            }
        }
        Resep::McpRustAnything => {
            hentikan_proses_cocok(&["rust-anything.exe"], &["rust-anything.exe"], cx);
            if mcp_hapus("rust-anything", cx)? {
                bagian.push(String::from("MCP"));
            }
            let mut removed_bin = false;
            let managed = tools_bin().join("rust-anything.exe");
            if managed.is_file() {
                std::fs::remove_file(&managed)
                    .map_err(|err| format!("Gagal menghapus {}: {err}", managed.display()))?;
                (cx.log)(&format!("Biner dihapus: {}", managed.display()));
                removed_bin = true;
            }
            let cargo_exe_p = cargo_home().join("bin").join("rust-anything.exe");
            if cargo_exe_p.is_file() {
                if let Some(cargo) = cargo_exe() {
                    let _ = jalankan(&cargo, &["uninstall", "rust-anything"], None, cx);
                }
                if cargo_exe_p.is_file() {
                    let _ = std::fs::remove_file(&cargo_exe_p);
                }
                removed_bin = true;
            }
            if removed_bin {
                bagian.push(String::from("CLI rust-anything"));
            }
            hapus_rev("mcp-rust-anything");
        }
        Resep::McpDart => {
            hentikan_proses_cocok(&["dart.exe"], &["mcp-server", "dart-sdk\\bin\\dart.exe"], cx);
            if mcp_hapus("dart", cx)? {
                bagian.push(String::from("MCP"));
            }
            // Hapus Dart SDK portabel jika dipasang oleh ZCode Rotator di %LOCALAPPDATA%\dart-sdk
            let dart_dir = local_appdata().join("dart-sdk");
            if dart_dir.exists() {
                hentikan_proses_cocok(&["dart.exe"], &["dart-sdk\\bin\\dart.exe"], cx);
                (cx.progress)("Menghapus Dart SDK…");
                hapus_folder_kuat(&dart_dir)?;
                hapus_path_user(&dart_dir.join("bin"), cx);
                (cx.log)(&format!("Dart SDK dihapus: {}", dart_dir.display()));
                bagian.push(String::from("Dart SDK"));
            }
        }
        Resep::CliUv { pkg, bins, playwright_chromium, need_chrome, .. } => {
            if hapus_cli_uv_menyeluruh(pkg, bins, cx)? {
                bagian.push(String::from("CLI & venv"));
            }
            if *pkg == "reverse-api-engineer" {
                if hapus_npm_menyeluruh("rae-playwright-mcp", &["rae-playwright-mcp"], cx)? {
                    bagian.push(String::from("rae-playwright-mcp"));
                }
                hentikan_proses_cocok(&["opencode.exe", "node.exe"], &["opencode.exe", "opencode-ai"], cx);
                if hapus_npm_menyeluruh("opencode-ai", &["opencode"], cx)? {
                    bagian.push(String::from("OpenCode"));
                }
                let rae_cfg = home().join(".reverse-api");
                if rae_cfg.exists() {
                    hapus_folder_kuat(&rae_cfg)?;
                    (cx.log)(&format!("Config & data Reverse API dihapus: {}", rae_cfg.display()));
                    bagian.push(String::from("config"));
                }
            }
            if *pkg == "mitmproxy" {
                let mitm_dir = home().join(".mitmproxy");
                if mitm_dir.exists() {
                    let _ = hapus_folder_kuat(&mitm_dir);
                    (cx.log)(&format!("Folder config mitmproxy dihapus: {}", mitm_dir.display()));
                }
            }
            if *playwright_chromium {
                let pw_dir = local_appdata().join("ms-playwright");
                if pw_dir.exists() {
                    (cx.progress)("Menghapus Playwright Chromium…");
                    hapus_folder_kuat(&pw_dir)?;
                    (cx.log)(&format!("Playwright Chromium dihapus: {}", pw_dir.display()));
                    bagian.push(String::from("Playwright Chromium"));
                }
            }
            if *need_chrome && hapus_chrome_portabel_jika_tidak_dipakai(id, cx)? {
                bagian.push(String::from("Chrome portabel"));
            }
        }
        Resep::CliApktool => {
            let dir = tools_dir().join("apktool");
            if dir.exists() {
                hapus_folder_kuat(&dir)?;
                bagian.push(String::from("apktool.jar"));
            }
            let shim = tools_bin().join("apktool.cmd");
            if shim.is_file() && std::fs::remove_file(&shim).is_ok() {
                bagian.push(String::from("shim CLI"));
            }
            let fw = local_appdata().join("apktool");
            if fw.exists() {
                let _ = hapus_folder_kuat(&fw);
            }
            if hapus_jdk_kelolaan_jika_tidak_dipakai(id, cx) {
                bagian.push(String::from("JDK portabel"));
            }
            hapus_rev("cli-apktool");
        }
        Resep::CliGhidra => {
            let d = ghidra_dir();
            if d.exists() {
                (cx.progress)("Menghapus folder Ghidra…");
                hapus_folder_kuat(&d)?;
                bagian.push(String::from("Ghidra"));
            }
            let _ = std::fs::remove_file(tools_bin().join("ghidra.cmd"));
            let _ = std::fs::remove_file(tools_bin().join("ghidra-headless.cmd"));
            if get_env_user("GHIDRA_INSTALL_DIR").map(|v| PathBuf::from(v) == d).unwrap_or(false) {
                set_env_user("GHIDRA_INSTALL_DIR", None);
            }
            if hapus_jdk_kelolaan_jika_tidak_dipakai(id, cx) {
                bagian.push(String::from("JDK portabel"));
            }
            hapus_rev("cli-apktool");
        }
        Resep::Skills(pack) => {
            (cx.progress)(&format!("Menghapus {} skill…", pack.skills.len()));
            let n = hapus_skills(pack, cx)?;
            hapus_rev(&skill_rev_key(pack));
            return Ok(format!("{n} skill {} dihapus menyeluruh dari ~/.zcode/skills.", e.nama));
        }
    }

    if let Some(pack) = e.extra_skills {
        let n = hapus_skills(pack, cx)?;
        hapus_rev(&skill_rev_key(pack));
        if n > 0 {
            bagian.push(format!("{n} skill"));
        }
    }

    if bagian.is_empty() {
        Ok(format!("{} sudah bersih.", e.nama))
    } else {
        Ok(format!("{} di-uninstall menyeluruh ({}).", e.nama, bagian.join(" + ")))
    }
}

