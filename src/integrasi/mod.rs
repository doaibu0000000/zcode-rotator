// integrasi/mod.rs — Tipe katalog, lokasi/PATH, CLI & orkestrasi submodul integrasi
mod catalog;
mod installer;
mod sys;
mod toolchains;
mod updates;

pub use catalog::{cari, katalog};
use catalog::KATALOG;
pub use installer::{hapus, pasang, prasyarat_ringkas, status};
pub use sys::mcp_server;
#[allow(unused_imports)]
pub use updates::{cek_semua_update, cek_update};
#[allow(unused_imports)]
use installer::*;
#[allow(unused_imports)]
use sys::*;
#[allow(unused_imports)]
use toolchains::*;
#[allow(unused_imports)]
use updates::*;

use crate::cfg;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Mcp,
    Cli,
    Skill,
}

pub struct SkillPack {
    pub repo: &'static str,
    pub branch: &'static str,
    /// (folder sumber di repo, nama folder skill tujuan)
    pub skills: &'static [(&'static str, &'static str)],
    /// (nama skill, sumber di repo, tujuan relatif di dalam folder skill)
    pub extra: &'static [(&'static str, &'static str, &'static str)],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeReq {
    /// Minimum (major, minor) — mis. (22, 0) untuk Camofox.
    Min(u32, u32),
    /// chrome-devtools-mcp & reverse-api-engineer: ^20.19.0 || ^22.12.0 || >=23.
    ChromeDevtools,
    /// rea-agents 7.x: ^22.23.4 || ^24.22.1 || >=26.12.1.
    Rea,
}

impl NodeReq {
    pub fn label(self) -> &'static str {
        match self {
            Self::Min(22, 0) => "Node.js ≥ 22",
            Self::Min(_, _) => "Node.js LTS",
            Self::ChromeDevtools => "Node.js ≥ 20.19",
            Self::Rea => "Node.js ≥ 22.23",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PostNpm {
    None,
    /// Pastikan Google Chrome atau Chrome for Testing portabel terpasang.
    ChromeBrowser,
    /// Paket memakai better-sqlite3 prebuilt + wajib unduh biner browser Camoufox.
    CamoufoxBrowser,
}

pub enum Resep {
    /// Paket npm global + registrasi MCP `node <script bin> args...` + verifikasi biner CLI bawaan paket
    McpNpm {
        server: &'static str,
        pkg: &'static str,
        bin: &'static str,
        args: &'static [&'static str],
        cli_bins: &'static [&'static str],
        node_req: NodeReq,
        post: PostNpm,
    },
    /// Crate cargo + registrasi MCP ke exe di ~/.cargo/bin (otomatis pasang Rust & rust-analyzer)
    McpCargo {
        server: &'static str,
        krate: &'static str,
        exe: &'static str,
    },
    /// `rust-anything mcp` — unduh biner rilis resmi GitHub (fallback `cargo install`) + pastikan Rust/rustfmt/clippy
    McpRustAnything,
    /// `dart mcp-server` (Dart SDK ≥ 3.9 diunduh otomatis bila belum ada)
    McpDart,
    /// `uv tool install <pkg>`, biner di ~/.local/bin (otomatis pasang uv, Python, & prasyarat terkait)
    CliUv {
        pkg: &'static str,
        /// Spec install bila memakai extras (mis. `"reverse-api-engineer[manual]"`), kosong = `pkg`
        install_spec: &'static str,
        bins: &'static [&'static str],
        python_req: &'static str,
        need_node: Option<NodeReq>,
        ensure_python_cli: bool,
        playwright_chromium: bool,
        need_chrome: bool,
    },
    CliApktool,
    CliGhidra,
    Skills(&'static SkillPack),
}

pub struct Entri {
    pub id: &'static str,
    pub tab: Tab,
    pub nama: &'static str,
    pub repo: &'static str,
    pub desc: &'static str,
    pub tag: &'static str,
    pub resep: Resep,
    /// Paket skill pendamping yang ikut dipasang/dihapus dalam satu bundel bersama MCP atau CLI.
    pub extra_skills: Option<&'static SkillPack>,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// 0 = belum terpasang, 1 = terpasang, 2 = perlu perbaikan / sebagian
    pub state: i32,
    pub text: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InfoUpdate {
    pub tersedia: bool,
    pub lokal: String,
    pub terbaru: String,
    pub label: String,
}

/// Konteks job: `log` untuk baris riwayat, `progress` untuk teks status baris yang sedang berjalan.
pub struct Ctx<'a> {
    pub log: &'a dyn Fn(&str),
    pub progress: &'a dyn Fn(&str),
}

type Hasil = Result<String, String>;


// ---------------------------------------------------------------------------
// Lokasi
// ---------------------------------------------------------------------------

pub fn zcode_dir() -> PathBuf {
    Path::new(&cfg::zcode_data_home()).join(".zcode")
}

pub fn skills_dir() -> PathBuf {
    zcode_dir().join("skills")
}

pub fn mcp_config_path() -> PathBuf {
    zcode_dir().join("cli").join("config.json")
}

fn home() -> PathBuf {
    PathBuf::from(cfg::home())
}

fn local_appdata() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join("AppData").join("Local"))
}

fn appdata() -> PathBuf {
    std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join("AppData").join("Roaming"))
}

/// Folder tool hasil unduhan (Ghidra, Apktool, JDK) + shim di `bin`.
pub fn tools_dir() -> PathBuf {
    local_appdata().join("zr-tools")
}

pub fn tools_bin() -> PathBuf {
    tools_dir().join("bin")
}

fn cargo_home() -> PathBuf {
    std::env::var("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".cargo"))
}

fn system32(exe: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| String::from("C:\\Windows"));
    let p = Path::new(&root).join("System32").join(exe);
    if p.is_file() {
        p
    } else {
        PathBuf::from(exe)
    }
}

// ---------------------------------------------------------------------------
// PATH & pencarian biner
// ---------------------------------------------------------------------------

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) => {
                let name = &after[..b];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[b + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn registry_paths() -> Vec<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;
    let mut v = Vec::new();
    if let Ok(k) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment")
    {
        if let Ok(s) = k.get_value::<String, _>("Path") {
            v.push(s);
        }
    }
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Environment") {
        if let Ok(s) = k.get_value::<String, _>("Path") {
            v.push(s);
        }
    }
    v
}

#[cfg(not(windows))]
fn registry_paths() -> Vec<String> {
    Vec::new()
}

/// PATH terkini: registry (mesin + user) + PATH proses + folder tool yang dikenal.
/// Dibaca ulang tiap kali agar instalasi baru langsung terdeteksi tanpa restart zr.
pub fn path_segar() -> String {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let mut raw: Vec<String> = Vec::new();
    for s in registry_paths() {
        raw.extend(s.split(sep).map(|x| x.to_string()));
    }
    if let Ok(p) = std::env::var("PATH") {
        raw.extend(p.split(sep).map(|x| x.to_string()));
    }
    for d in [
        tools_bin(),
        tools_dir().join("nodejs"),
        home().join(".local").join("bin"),
        appdata().join("npm"),
        cargo_home().join("bin"),
        local_appdata().join("Microsoft").join("WinGet").join("Links"),
        PathBuf::from("C:\\Program Files\\nodejs"),
        local_appdata().join("dart-sdk").join("bin"),
    ] {
        raw.push(d.to_string_lossy().to_string());
    }
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for p in raw {
        let e = expand_env(p.trim());
        if e.is_empty() {
            continue;
        }
        let key = e.trim_end_matches(['\\', '/']).to_lowercase();
        if seen.insert(key) {
            out.push(e);
        }
    }
    out.join(&sep.to_string())
}

fn which_all(name: &str) -> Vec<PathBuf> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let has_ext = Path::new(name).extension().is_some();
    let exts: &[&str] = if cfg!(windows) && !has_ext { &[".exe", ".cmd", ".bat"] } else { &[""] };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in path_segar().split(sep) {
        for ext in exts {
            let p = Path::new(dir).join(format!("{name}{ext}"));
            if p.is_file() {
                let key = p.to_string_lossy().to_lowercase();
                if seen.insert(key) {
                    out.push(p);
                }
            }
        }
    }
    out
}

pub fn which(name: &str) -> Option<PathBuf> {
    which_all(name).into_iter().next()
}

fn is_windows_store_stub(p: &Path) -> bool {
    let low = p.to_string_lossy().replace('/', "\\").to_lowercase();
    low.contains("\\microsoft\\windowsapps\\")
}


// ---------------------------------------------------------------------------
// Buka repo / folder
// ---------------------------------------------------------------------------

fn buka(target: &str) {
    let mut cmd = Command::new(if cfg!(windows) { "explorer.exe" } else { "xdg-open" });
    cmd.arg(target);
    let _ = cmd.spawn();
}

pub fn buka_repo(id: &str) {
    if let Some(e) = cari(id) {
        buka(&format!("https://github.com/{}", e.repo));
    }
}

/// 0 = config MCP (folder), 1 = folder tool CLI, 2 = folder skills.
pub fn buka_folder(tab: i32) {
    let p = match tab {
        0 => mcp_config_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(zcode_dir),
        1 => {
            let _ = std::fs::create_dir_all(tools_bin());
            tools_dir()
        }
        _ => {
            let _ = std::fs::create_dir_all(skills_dir());
            skills_dir()
        }
    };
    buka(&p.to_string_lossy());
}

// ---------------------------------------------------------------------------
// Subcommand CLI: `zr integrasi [pasang|hapus <id>]`
// ---------------------------------------------------------------------------

pub fn cmd_integrasi(rest: &[String]) {
    use crate::logging::outln;
    let aksi = rest.first().map(|s| s.as_str()).unwrap_or("");
    if aksi == "cek-update" || aksi == "update-check" {
        outln("Memeriksa pembaruan item terpasang…");
        let hasil = cek_semua_update();
        if hasil.is_empty() {
            outln("Tidak ada item terpasang.");
            return;
        }
        for (id, u) in hasil {
            if u.tersedia {
                outln(&format!("  [UPDATE] {:<22} {}", id, u.label));
            } else if !u.lokal.is_empty() {
                outln(&format!("  [OK]     {:<22} terbaru ({})", id, u.lokal));
            } else {
                outln(&format!("  [OK]     {:<22} terbaru", id));
            }
        }
        return;
    }
    if aksi == "pasang" || aksi == "install" || aksi == "update" || aksi == "hapus" || aksi == "uninstall" {
        let Some(id) = rest.get(1) else {
            outln("Pemakaian: zr integrasi pasang|update|hapus <id>");
            return;
        };
        let log = |s: &str| outln(&format!("  {s}"));
        let progress = |_s: &str| {};
        let cx = Ctx { log: &log, progress: &progress };
        let res = if aksi == "hapus" || aksi == "uninstall" { hapus(id, &cx) } else { pasang(id, &cx) };
        match res {
            Ok(m) => outln(&format!("[ok] {m}")),
            Err(e) => {
                outln(&format!("[x] {e}"));
                crate::logging::set_exit_code(1);
            }
        }
        return;
    }
    for (tab, judul) in [(Tab::Mcp, "MCP Server"), (Tab::Cli, "CLI"), (Tab::Skill, "Skills")] {
        outln(&format!("\n== {judul} =="));
        for e in katalog().iter().filter(|e| e.tab == tab) {
            let s = status(e);
            let tanda = match s.state {
                1 => "[v]",
                2 => "[!]",
                _ => "[ ]",
            };
            outln(&format!("{tanda} {:<22} {:<18} {}", e.id, s.text, s.detail));
            outln(&format!("    Prasyarat: {}", prasyarat_ringkas(e)));
        }
    }
    outln("\nPasang: zr integrasi pasang <id>   ·   Hapus: zr integrasi hapus <id>");
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn katalog_id_dan_repo_unik_tanpa_duplikat_lintas_tab() {
        let mut ids = std::collections::HashSet::new();
        let mut repos = std::collections::HashSet::new();
        for e in katalog() {
            assert!(ids.insert(e.id), "id ganda: {}", e.id);
            assert!(repos.insert(e.repo), "repo tampil ganda lintas tab: {}", e.repo);
        }
        assert_eq!(katalog().iter().filter(|e| e.tab == Tab::Mcp).count(), 6);
        assert_eq!(katalog().iter().filter(|e| e.tab == Tab::Cli).count(), 6);
        assert_eq!(katalog().iter().filter(|e| e.tab == Tab::Skill).count(), 2);
        // Bundel MCP & CLI membawa skill pendampingnya masing-masing
        assert!(cari("mcp-rea").unwrap().extra_skills.is_some());
        assert!(cari("mcp-rust-anything").unwrap().extra_skills.is_some());
        assert!(cari("mcp-chrome-devtools").unwrap().extra_skills.is_some());
        assert!(cari("cli-reverse-api").unwrap().extra_skills.is_some());
        assert!(cari("cli-anything-hub").unwrap().extra_skills.is_some());
    }

    #[test]
    fn rust_anything_asset_matcher_presisi() {
        assert!(rust_anything_asset_cocok("rust-anything-v6.3.0-x86_64-pc-windows-msvc.zip"));
        assert!(rust_anything_asset_cocok("rust-anything-v7.0.1-x86_64-pc-windows-msvc.zip"));
        assert!(!rust_anything_asset_cocok("rust-anything-v6.3.0-x86_64-unknown-linux-gnu.tar.gz"));
        assert!(!rust_anything_asset_cocok("rust-anything-v6.3.0-aarch64-apple-darwin.tar.gz"));
        assert!(!rust_anything_asset_cocok("rust-anything_6.3.0-1_amd64.deb"));
        assert!(!rust_anything_asset_cocok("SHA256SUMS"));

        let entri = cari("mcp-rust-anything").expect("mcp-rust-anything harus ada di katalog");
        assert_eq!(entri.tab, Tab::Mcp);
        assert_eq!(entri.repo, "erkamyaman/rust-anything");
        let pack = entri.extra_skills.expect("harus membawa skill rust-anything");
        assert_eq!(pack.skills, &[("skills/rust-anything", "rust-anything")]);
    }

    #[test]
    fn gabung_status_bundel_mendeteksi_lengkap_sebagian_dan_kosong() {
        let ok = gabung_status_skill(
            st(1, "Terpasang", "server \"rea\" · CLI rea".into()),
            "MCP & CLI",
            st(1, "Terpasang", "reverse-engineer-anything".into()),
            1,
        );
        assert_eq!(ok.state, 1);
        assert!(ok.detail.contains("1 skill"));

        let kurang_skill = gabung_status_skill(
            st(1, "Terpasang", "server \"chrome-devtools\" · CLI chrome-devtools".into()),
            "MCP & CLI",
            st(0, "Belum terpasang", "chrome-devtools, ...".into()),
            8,
        );
        assert_eq!(kurang_skill.state, 2);
        assert_eq!(kurang_skill.text, "Perlu lengkapi");

        let baru_skill = gabung_status_skill(
            st(0, "Belum terpasang", String::new()),
            "CLI",
            st(1, "Terpasang", "reverse-api-engineer".into()),
            1,
        );
        assert_eq!(baru_skill.state, 2);
        assert_eq!(baru_skill.text, "Sebagian");

        let kosong = gabung_status_skill(
            st(0, "Belum terpasang", "MCP \"rea\" · CLI rea".into()),
            "MCP & CLI",
            st(0, "Belum terpasang", "reverse-engineer-anything".into()),
            1,
        );
        assert_eq!(kosong.state, 0);
        assert!(kosong.detail.contains("Mencakup:"));
    }

    #[test]
    #[ignore = "membaca lingkungan mesin nyata"]
    fn cetak_status_mesin_ini() {
        for e in katalog() {
            let s = status(e);
            println!("{:<22} state={} {:<16} {}", e.id, s.state, s.text, s.detail);
        }
    }

    #[test]
    fn expand_env_aman() {
        std::env::set_var("ZR_TES_VAR", "abc");
        assert_eq!(expand_env("%ZR_TES_VAR%\\bin"), "abc\\bin");
        assert_eq!(expand_env("%TIDAK_ADA_XYZ%\\x"), "%TIDAK_ADA_XYZ%\\x");
        assert_eq!(expand_env("50%"), "50%");
    }

    #[test]
    fn semver_dan_syarat_node_akurat() {
        assert_eq!(parse_semver("v26.13.1"), Some((26, 13, 1)));
        assert_eq!(parse_semver("22.23.4-rc.1"), Some((22, 23, 4)));
        assert_eq!(parse_semver("v20.19"), Some((20, 19, 0)));
        assert_eq!(parse_semver("bukan-versi"), None);

        // REA: ^22.23.4 || ^24.22.1 || >=26.12.1
        assert!(!node_memenuhi((20, 19, 0), NodeReq::Rea));
        assert!(!node_memenuhi((22, 23, 3), NodeReq::Rea));
        assert!(node_memenuhi((22, 23, 4), NodeReq::Rea));
        assert!(!node_memenuhi((23, 5, 0), NodeReq::Rea));
        assert!(!node_memenuhi((24, 22, 0), NodeReq::Rea));
        assert!(node_memenuhi((24, 22, 1), NodeReq::Rea));
        assert!(!node_memenuhi((25, 1, 0), NodeReq::Rea));
        assert!(node_memenuhi((26, 12, 1), NodeReq::Rea));
        assert!(node_memenuhi((26, 13, 1), NodeReq::Rea));

        // Chrome DevTools & Reverse API: ^20.19.0 || ^22.12.0 || >=23
        assert!(!node_memenuhi((20, 18, 9), NodeReq::ChromeDevtools));
        assert!(node_memenuhi((20, 19, 0), NodeReq::ChromeDevtools));
        assert!(!node_memenuhi((21, 7, 3), NodeReq::ChromeDevtools));
        assert!(!node_memenuhi((22, 11, 0), NodeReq::ChromeDevtools));
        assert!(node_memenuhi((22, 12, 0), NodeReq::ChromeDevtools));
        assert!(node_memenuhi((24, 0, 0), NodeReq::ChromeDevtools));

        // Camofox: >=22.0
        assert!(!node_memenuhi((20, 19, 0), NodeReq::Min(22, 0)));
        assert!(node_memenuhi((22, 0, 0), NodeReq::Min(22, 0)));
    }

    #[test]
    fn pilih_rilis_node_prioritas_lts_dan_arsitektur() {
        let index = json!([
            { "version": "v27.1.0", "lts": false, "files": ["win-x64-zip"] },
            { "version": "v26.14.0", "lts": "Lithium", "files": ["linux-x64"] },
            { "version": "v26.13.1", "lts": "Lithium", "files": ["win-x64-zip", "win-arm64-zip"] },
            { "version": "v22.23.4", "lts": "Jod", "files": ["win-x64-zip"] }
        ]);
        assert_eq!(
            pilih_rilis_node_lts(&index, "win-x64-zip", NodeReq::Rea).as_deref(),
            Some("v26.13.1")
        );
        // Bila tidak ada LTS yang punya win-arm64-zip memenuhi >=27, fallback non-LTS.
        let hanya_non_lts = json!([
            { "version": "v27.0.0", "lts": false, "files": ["win-x64-zip"] },
            { "version": "v20.18.0", "lts": "Iron", "files": ["win-x64-zip"] }
        ]);
        assert_eq!(
            pilih_rilis_node_lts(&hanya_non_lts, "win-x64-zip", NodeReq::Rea).as_deref(),
            Some("v27.0.0")
        );
    }

    #[test]
    fn deteksi_stub_windowsapps_dan_arg_executable_path() {
        assert!(is_windows_store_stub(Path::new(
            "C:\\Users\\agung\\AppData\\Local\\Microsoft\\WindowsApps\\python.exe"
        )));
        assert!(!is_windows_store_stub(Path::new("C:\\Users\\agung\\.local\\bin\\python.exe")));

        let args1 = vec!["script.js".into(), "--executablePath".into(), "C:\\chrome\\chrome.exe".into()];
        assert_eq!(mcp_exec_path_arg(&args1).as_deref(), Some("C:\\chrome\\chrome.exe"));
        let args2 = vec!["script.js".into(), "--executablePath=D:\\c.exe".into()];
        assert_eq!(mcp_exec_path_arg(&args2).as_deref(), Some("D:\\c.exe"));
        let args3 = vec!["script.js".into(), "-e".into(), "E:\\c.exe".into()];
        assert_eq!(mcp_exec_path_arg(&args3).as_deref(), Some("E:\\c.exe"));
        assert_eq!(mcp_exec_path_arg(&["script.js".into()]), None);
    }

    #[test]
    fn cari_file_rek_menemukan_biner_bersarang() {
        let dir = folder_kerja("test-rek");
        let nested = dir.0.join("uv-x86_64").join("uv.exe");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, b"stub").unwrap();
        assert_eq!(cari_file_rek(&dir.0, "uv.exe"), Some(nested));
        assert_eq!(cari_file_rek(&dir.0, "tidak-ada.exe"), None);
    }

    #[test]
    fn semua_entri_punya_ringkasan_prasyarat() {
        for e in katalog() {
            let p = prasyarat_ringkas(e);
            assert!(!p.trim().is_empty(), "prasyarat kosong untuk {}", e.id);
        }
    }

    #[test]
    fn parse_content_length_melewati_redirect() {
        let hdr = "HTTP/1.1 307 Temporary Redirect\r\nContent-Length: 0\r\nLocation: https://cdn.example/a.zip\r\n\r\nHTTP/2 200 \r\ncontent-type: application/zip\r\nContent-Length: 158432100\r\n\r\n";
        assert_eq!(parse_content_length_terakhir(hdr), Some(158_432_100));
        assert_eq!(parse_content_length_terakhir("HTTP/1.1 302 Found\r\nContent-Length: 120\r\n"), None);
    }

    #[test]
    fn hapus_entry_path_presisi_case_insensitive() {
        let cur = "C:\\Users\\a\\.local\\bin;C:\\Users\\a\\AppData\\Local\\dart-sdk\\bin\\;C:\\Windows";
        let res = hapus_entry_dari_path(cur, "c:\\users\\a\\appdata\\local\\dart-sdk\\bin").unwrap();
        assert_eq!(res, "C:\\Users\\a\\.local\\bin;C:\\Windows");
        assert_eq!(hapus_entry_dari_path(cur, "C:\\tidak\\ada"), None);
    }

    #[test]
    fn banding_versi_dan_parser_github_akurat() {
        assert!(versi_lebih_baru("3.14.1", "3.14.2"));
        assert!(versi_lebih_baru("12.1.2", "Ghidra_12.2_build"));
        assert!(versi_lebih_baru("v3.0.2", "v3.0.3"));
        assert!(!versi_lebih_baru("3.14.2", "3.14.2"));
        assert!(!versi_lebih_baru("3.15.0", "3.14.9"));

        let hdr = "HTTP/2 302 \r\nLocation: https://github.com/iBotPeaches/Apktool/releases/tag/v3.0.3\r\n";
        assert_eq!(parse_github_release_tag(hdr).as_deref(), Some("v3.0.3"));

        let atom = r#"<feed><entry><id>tag:github.com,2008:Commit/80ff9f6b59470c45bc1766d00e32c941449c97b8</id><updated>2026-12-04T14:32:21Z</updated></entry></feed>"#;
        let (sha, ts) = parse_github_atom_latest(atom).unwrap();
        assert_eq!(sha, "80ff9f6b59470c45bc1766d00e32c941449c97b8");
        assert!(ts.is_some());
    }
}
