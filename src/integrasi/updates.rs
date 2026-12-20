// integrasi/updates.rs — Pengecekan update (npm, crates.io, PyPI, Dart, GitHub)
use super::*;

// ---------------------------------------------------------------------------
// Deteksi Pembaruan (npm, crates.io, Dart, PyPI, GitHub Releases & Commits Atom)
// ---------------------------------------------------------------------------

pub(super) static REV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn catalog_revs_path() -> PathBuf {
    tools_dir().join("catalog-revs.json")
}

pub(super) fn skill_rev_key(pack: &SkillPack) -> String {
    format!("skill:{}@{}", pack.repo, pack.branch)
}

pub(super) fn baca_rev(key: &str) -> Option<String> {
    let _g = REV_LOCK.lock().ok();
    let raw = std::fs::read_to_string(catalog_revs_path()).ok()?;
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    v.get(key)?.as_str().map(|s| s.to_string())
}

pub(super) fn simpan_rev(key: &str, val: &str) {
    let _g = REV_LOCK.lock().ok();
    let p = catalog_revs_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut v = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert(key.to_string(), Value::String(val.to_string()));
    }
    if let Ok(body) = serde_json::to_string_pretty(&v) {
        let _ = std::fs::write(&p, format!("{body}\n"));
    }
}

pub(super) fn hapus_rev(key: &str) {
    let _g = REV_LOCK.lock().ok();
    let p = catalog_revs_path();
    let Ok(raw) = std::fs::read_to_string(&p) else { return };
    let Ok(mut v) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) else { return };
    if v.as_object_mut().and_then(|o| o.remove(key)).is_some() {
        if let Ok(body) = serde_json::to_string_pretty(&v) {
            let _ = std::fs::write(&p, format!("{body}\n"));
        }
    }
}

pub(super) fn curl_teks_cepat(url: &str) -> Option<String> {
    let curl = system32("curl.exe");
    let mut cmd = siapkan(
        &curl,
        &["-sS", "-L", "--fail", "--max-time", "6", "-A", "zcode-rotator", url],
        None,
    );
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

pub(super) fn curl_head_cepat(url: &str) -> Option<String> {
    let curl = system32("curl.exe");
    let mut cmd = siapkan(&curl, &["-sS", "-I", "--max-time", "6", "-A", "zcode-rotator", url], None);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Ekstrak komponen angka versi pertama dari string (mis. "v3.0.3", "Ghidra_12.2_build", "14.13.2").
pub(super) fn ekstrak_versi_angka(s: &str) -> Option<Vec<u32>> {
    let mut start = None;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            start = Some(i);
            break;
        }
    }
    let i0 = start?;
    let mut end = i0;
    while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
        end += 1;
    }
    let slice = s[i0..end].trim_matches('.');
    let nums: Vec<u32> = slice.split('.').filter_map(|p| p.parse::<u32>().ok()).collect();
    (!nums.is_empty()).then_some(nums)
}

pub(super) fn versi_lebih_baru(lokal: &str, terbaru: &str) -> bool {
    let (Some(a), Some(b)) = (ekstrak_versi_angka(lokal), ekstrak_versi_angka(terbaru)) else {
        return false;
    };
    let n = a.len().max(b.len());
    for i in 0..n {
        let va = *a.get(i).unwrap_or(&0);
        let vb = *b.get(i).unwrap_or(&0);
        if vb > va {
            return true;
        }
        if vb < va {
            return false;
        }
    }
    false
}

pub(super) fn versi_pendek(s: &str) -> String {
    ekstrak_versi_angka(s)
        .map(|v| v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("."))
        .unwrap_or_else(|| s.trim().trim_start_matches(['v', 'V']).to_string())
}

pub(super) fn parse_github_release_tag(headers: &str) -> Option<String> {
    for line in headers.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("location") {
                if let Some(idx) = v.find("/releases/tag/") {
                    let tag = v[idx + "/releases/tag/".len()..].trim();
                    if !tag.is_empty() {
                        return Some(tag.to_string());
                    }
                }
            }
        }
    }
    None
}

pub(super) fn parse_github_atom_latest(xml: &str) -> Option<(String, Option<i64>)> {
    let marker = "Commit/";
    let idx = xml.find(marker)?;
    let rest = &xml[idx + marker.len()..];
    let sha: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    if sha.len() < 7 {
        return None;
    }
    let entry_start = xml.find("<entry>").unwrap_or(0);
    let ts = xml[entry_start..]
        .find("<updated>")
        .and_then(|u| {
            let after = &xml[entry_start + u + "<updated>".len()..];
            let end = after.find("</updated>")?;
            chrono::DateTime::parse_from_rfc3339(after[..end].trim())
                .ok()
                .map(|dt| dt.timestamp())
        });
    Some((sha, ts))
}

pub(super) fn github_commit_terbaru(repo: &str, branch: &str) -> Option<(String, Option<i64>)> {
    let url = format!("https://github.com/{repo}/commits/{branch}.atom");
    let xml = curl_teks_cepat(&url)?;
    parse_github_atom_latest(&xml)
}

pub(super) fn github_release_terbaru(repo: &str) -> Option<String> {
    let url = format!("https://github.com/{repo}/releases/latest");
    let hdr = curl_head_cepat(&url)?;
    parse_github_release_tag(&hdr)
}

pub(super) fn dart_versi_terbaru_remote() -> Option<String> {
    let body = curl_teks_cepat("https://storage.googleapis.com/dart-archive/channels/stable/release/latest/VERSION")?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["version"].as_str().map(|s| s.to_string())
}

pub(super) fn versi_npm_terpasang(pkg: &str) -> Option<String> {
    let dir = npm_pkg_dir(pkg)?;
    let raw = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v["version"].as_str().map(|s| s.to_string())
}

pub(super) fn versi_npm_terbaru(pkg: &str) -> Option<String> {
    let enc = pkg.replace('@', "%40").replace('/', "%2F");
    let body = curl_teks_cepat(&format!("https://registry.npmjs.org/{enc}/latest"))?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["version"].as_str().map(|s| s.to_string())
}

pub(super) fn versi_cargo_terpasang(krate: &str, exe: &str) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(cargo_home().join(".crates2.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(obj) = v.get("installs").and_then(|x| x.as_object()) {
                let prefix = format!("{krate} ");
                for key in obj.keys() {
                    if let Some(rest) = key.strip_prefix(&prefix) {
                        if let Some(ver) = rest.split_whitespace().next() {
                            return Some(ver.to_string());
                        }
                    }
                }
            }
        }
    }
    let exe_p = cargo_home().join("bin").join(exe);
    let out = keluaran(&exe_p, &["--version"])?;
    Some(versi_pendek(&out))
}

pub(super) fn versi_cargo_terbaru(krate: &str) -> Option<String> {
    let body = curl_teks_cepat(&format!("https://crates.io/api/v1/crates/{krate}"))?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["crate"]["max_stable_version"]
        .as_str()
        .or_else(|| v["crate"]["newest_version"].as_str())
        .map(|s| s.to_string())
}

pub(super) fn versi_uv_tool_terpasang(pkg: &str, bins: &[&str]) -> Option<String> {
    let uv = uv_exe();
    let tools_root = uv_tools_root(uv.as_deref());
    let sp = tools_root.join(pkg).join("Lib").join("site-packages");
    let norm = pkg.to_lowercase().replace('-', "_");
    if let Ok(rd) = std::fs::read_dir(&sp) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.ends_with(".dist-info") && name.starts_with(&format!("{norm}-")) {
                if let Ok(meta) = std::fs::read_to_string(entry.path().join("METADATA")) {
                    if let Some(line) = meta.lines().find(|l| l.starts_with("Version:")) {
                        let ver = line.trim_start_matches("Version:").trim();
                        if !ver.is_empty() {
                            return Some(ver.to_string());
                        }
                    }
                }
            }
        }
    }
    let first = bins.first()?;
    let bin = which(first)?;
    let out = keluaran(&bin, &["--version"])?;
    Some(versi_pendek(&out))
}

pub(super) fn versi_pypi_terbaru(pkg: &str) -> Option<String> {
    let body = curl_teks_cepat(&format!("https://pypi.org/pypi/{pkg}/json"))?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["info"]["version"].as_str().map(|s| s.to_string())
}

pub(super) fn skill_mtime_terbaru_utc(pack: &SkillPack) -> Option<i64> {
    let dir = skills_dir();
    let mut best: Option<i64> = None;
    for (_, name) in pack.skills {
        if let Ok(meta) = std::fs::metadata(dir.join(name).join("SKILL.md")) {
            if let Ok(mt) = meta.modified() {
                if let Ok(dur) = mt.duration_since(std::time::UNIX_EPOCH) {
                    let ts = dur.as_secs() as i64;
                    best = Some(best.map(|b| b.max(ts)).unwrap_or(ts));
                }
            }
        }
    }
    best
}

pub(super) fn buat_info_update(lokal: &str, terbaru: &str) -> InfoUpdate {
    let l = versi_pendek(lokal);
    let t = versi_pendek(terbaru);
    if versi_lebih_baru(&l, &t) {
        InfoUpdate {
            tersedia: true,
            label: format!("v{l} → v{t}"),
            lokal: l,
            terbaru: t,
        }
    } else {
        InfoUpdate { tersedia: false, lokal: l, terbaru: t, label: String::new() }
    }
}

/// Cek apakah item katalog yang sudah terpasang memiliki pembaruan resmi terbaru.
pub fn cek_update(e: &Entri) -> InfoUpdate {
    if status(e).state != 1 {
        return InfoUpdate::default();
    }
    match &e.resep {
        Resep::McpNpm { pkg, .. } => {
            if let (Some(l), Some(t)) = (versi_npm_terpasang(pkg), versi_npm_terbaru(pkg)) {
                return buat_info_update(&l, &t);
            }
        }
        Resep::McpCargo { krate, exe, .. } => {
            if let (Some(l), Some(t)) = (versi_cargo_terpasang(krate, exe), versi_cargo_terbaru(krate)) {
                return buat_info_update(&l, &t);
            }
        }
        Resep::McpRustAnything => {
            let exe = mcp_server("rust-anything")
                .and_then(|v| v["command"].as_str().map(PathBuf::from))
                .filter(|p| p.is_file())
                .or_else(|| {
                    let p = tools_bin().join("rust-anything.exe");
                    p.is_file().then_some(p)
                })
                .or_else(|| which("rust-anything"));
            let lokal = exe
                .and_then(|p| keluaran(&p, &["--version"]))
                .map(|s| versi_pendek(&s))
                .filter(|s| !s.is_empty())
                .or_else(|| baca_rev("mcp-rust-anything"));
            if let (Some(l), Some(t)) = (lokal, github_release_terbaru("erkamyaman/rust-anything")) {
                return buat_info_update(&l, &t);
            }
        }
        Resep::McpDart => {
            let dart = mcp_server("dart")
                .and_then(|v| v["command"].as_str().map(PathBuf::from))
                .filter(|p| p.is_file())
                .or_else(dart_exe);
            if let (Some(d), Some(t)) = (dart, dart_versi_terbaru_remote()) {
                if let Some(l) = versi_dart_lengkap(&d) {
                    return buat_info_update(&l, &t);
                }
            }
        }
        Resep::CliUv { pkg, bins, .. } => {
            if let (Some(l), Some(t)) = (versi_uv_tool_terpasang(pkg, bins), versi_pypi_terbaru(pkg)) {
                return buat_info_update(&l, &t);
            }
        }
        Resep::CliApktool => {
            let lokal = baca_rev("cli-apktool").or_else(|| {
                which("apktool")
                    .and_then(|p| keluaran(&p, &["--version"]))
                    .map(|s| versi_pendek(&s))
            });
            if let (Some(l), Some(t)) = (lokal, github_release_terbaru("iBotPeaches/Apktool")) {
                return buat_info_update(&l, &t);
            }
        }
        Resep::CliGhidra => {
            let lokal = versi_ghidra(&ghidra_dir()).or_else(|| {
                get_env_user("GHIDRA_INSTALL_DIR").and_then(|v| versi_ghidra(Path::new(&v)))
            });
            if let (Some(l), Some(t)) = (lokal, github_release_terbaru("NationalSecurityAgency/ghidra")) {
                return buat_info_update(&l, &t);
            }
        }
        Resep::Skills(pack) => {
            let key = skill_rev_key(pack);
            let Some((remote_sha, remote_ts)) = github_commit_terbaru(pack.repo, pack.branch) else {
                return InfoUpdate::default();
            };
            let short_remote: String = remote_sha.chars().take(7).collect();
            if let Some(saved_sha) = baca_rev(&key) {
                let short_local: String = saved_sha.chars().take(7).collect();
                if !saved_sha.eq_ignore_ascii_case(&remote_sha) {
                    return InfoUpdate {
                        tersedia: true,
                        label: format!("{short_local} → {short_remote}"),
                        lokal: short_local,
                        terbaru: short_remote,
                    };
                }
                return InfoUpdate { tersedia: false, lokal: short_local, terbaru: short_remote, label: String::new() };
            }
            // Instalasi sebelum tracking commit SHA: bandingkan timestamp commit terbaru vs mtime SKILL.md lokal.
            if let (Some(rts), Some(lts)) = (remote_ts, skill_mtime_terbaru_utc(pack)) {
                if rts > lts + 5 {
                    return InfoUpdate {
                        tersedia: true,
                        lokal: String::new(),
                        terbaru: short_remote.clone(),
                        label: format!("Data baru ({short_remote})"),
                    };
                }
                // Sudah terbaru — simpan SHA sekarang agar pengecekan selanjutnya instan & eksak.
                simpan_rev(&key, &remote_sha);
            }
            return InfoUpdate { tersedia: false, lokal: short_remote.clone(), terbaru: short_remote, label: String::new() };
        }
    }
    InfoUpdate::default()
}

/// Cek pembaruan seluruh item terpasang secara paralel (cepat, ~1 detik).
pub fn cek_semua_update() -> Vec<(String, InfoUpdate)> {
    let entries: Vec<&'static Entri> = KATALOG.iter().filter(|e| status(e).state == 1).collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = entries
            .into_iter()
            .map(|e| s.spawn(move || (e.id.to_string(), cek_update(e))))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    })
}

