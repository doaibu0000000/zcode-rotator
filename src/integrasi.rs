// integrasi.rs — Katalog & installer MCP Server / CLI / Skills untuk aplikasi ZCode.
//
// Lokasi yang dibaca ZCode (scope user, berlaku di semua workspace):
//   MCP    : ~/.zcode/cli/config.json → { "mcp": { "servers": { nama: { command, args, env } } } }
//   Skills : ~/.zcode/skills/<nama>/SKILL.md
//   CLI    : biner di PATH user (dipanggil agent lewat terminal ZCode)
//
// Semua proses eksternal (npm, uv, cargo, curl, tar) dijalankan tanpa jendela console
// dan keluarannya dialirkan ke callback log agar tampil di panel "Log Instalasi".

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
// Katalog
// ---------------------------------------------------------------------------

static PACK_ANTISLOP: SkillPack = SkillPack {
    repo: "miqdadbadjuber/anti-slop",
    branch: "main",
    skills: &[
        ("skills/antislop", "antislop"),
        ("skills/antislop-code", "antislop-code"),
        ("skills/antislop-copywriting", "antislop-copywriting"),
        ("skills/antislop-human", "antislop-human"),
        ("skills/antislop-layoutmobile", "antislop-layoutmobile"),
        ("skills/antislop-pixel", "antislop-pixel"),
        ("skills/antislop-ui", "antislop-ui"),
    ],
    extra: &[],
};

static PACK_REA: SkillPack = SkillPack {
    repo: "morluto/rea",
    branch: "main",
    skills: &[(".agents/skills/reverse-engineer-anything", "reverse-engineer-anything")],
    extra: &[],
};

static PACK_REVERSE_API: SkillPack = SkillPack {
    repo: "kalil0321/reverse-api-engineer",
    branch: "main",
    skills: &[("skills/reverse-api-engineer", "reverse-api-engineer")],
    extra: &[],
};

static PACK_CHROME: SkillPack = SkillPack {
    repo: "ChromeDevTools/chrome-devtools-mcp",
    branch: "main",
    skills: &[
        ("skills/chrome-devtools", "chrome-devtools"),
        ("skills/chrome-devtools-cli", "chrome-devtools-cli"),
        ("skills/a11y-debugging", "a11y-debugging"),
        ("skills/cookie-debugging", "cookie-debugging"),
        ("skills/debug-optimize-lcp", "debug-optimize-lcp"),
        ("skills/inspect-in-devtools", "inspect-in-devtools"),
        ("skills/memory-leak-debugging", "memory-leak-debugging"),
        ("skills/troubleshooting", "troubleshooting"),
    ],
    extra: &[],
};

static PACK_ARTCRAFT: SkillPack = SkillPack {
    repo: "midasmatterhorn/artcraft-skills",
    branch: "main",
    skills: &[
        ("anicraft", "anicraft"),
        ("cadcraft", "cadcraft"),
        ("craft-anything", "craft-anything"),
        ("deckcraft", "deckcraft"),
        ("designcraft", "designcraft"),
        ("effectcraft", "effectcraft"),
        ("figcraft", "figcraft"),
        ("filmcraft", "filmcraft"),
        ("gridcraft", "gridcraft"),
        ("lightcraft", "lightcraft"),
        ("mailcraft", "mailcraft"),
        ("materialcraft", "materialcraft"),
        ("pdfcraft", "pdfcraft"),
        ("photocraft", "photocraft"),
        ("solidcraft", "solidcraft"),
        ("soundcraft", "soundcraft"),
        ("texturecraft", "texturecraft"),
        ("vectorcraft", "vectorcraft"),
        ("wordcraft", "wordcraft"),
    ],
    extra: &[],
};

// Skill `cli-anything` meniru codex-skill/scripts/install.ps1: sumber metodologi
// dari cli-anything-plugin/ disalin ke dalam folder skill agar mandiri.
static PACK_CLI_ANYTHING: SkillPack = SkillPack {
    repo: "HKUDS/CLI-Anything",
    branch: "main",
    skills: &[("cli-hub-meta-skill", "cli-hub-meta-skill"), ("codex-skill", "cli-anything")],
    extra: &[
        ("cli-anything", "cli-anything-plugin/HARNESS.md", "references/HARNESS.md"),
        ("cli-anything", "cli-anything-plugin/commands", "references/commands"),
        ("cli-anything", "cli-anything-plugin/guides", "references/guides"),
        ("cli-anything", "docs/PREVIEW_PROTOCOL.md", "references/docs/PREVIEW_PROTOCOL.md"),
        ("cli-anything", "cli-anything-plugin/repl_skin.py", "scripts/repl_skin.py"),
        ("cli-anything", "cli-anything-plugin/preview_bundle.py", "scripts/preview_bundle.py"),
        ("cli-anything", "cli-anything-plugin/skill_generator.py", "scripts/skill_generator.py"),
        ("cli-anything", "cli-anything-plugin/templates", "scripts/templates"),
    ],
};

static KATALOG: &[Entri] = &[
    // ----------------------------- MCP Server (bundel MCP + CLI + Skills) -----------------------------
    Entri {
        id: "mcp-rea",
        tab: Tab::Mcp,
        nama: "REA — Reverse Engineer Anything",
        repo: "morluto/rea",
        desc: "Reverse engineering native, Electron/JS, APK & firmware — sepaket CLI & skill.",
        tag: "MCP · CLI · 1 skill",
        resep: Resep::McpNpm {
            server: "rea",
            pkg: "rea-agents",
            bin: "rea",
            args: &["mcp"],
            cli_bins: &["rea"],
            node_req: NodeReq::Rea,
            post: PostNpm::None,
        },
        extra_skills: Some(&PACK_REA),
    },
    Entri {
        id: "mcp-chrome-devtools",
        tab: Tab::Mcp,
        nama: "Chrome DevTools MCP",
        repo: "ChromeDevTools/chrome-devtools-mcp",
        desc: "Otomasi & debug Chrome (DOM, network, console, LCP) — sepaket CLI & 8 skill.",
        tag: "MCP · CLI · 8 skill",
        resep: Resep::McpNpm {
            server: "chrome-devtools",
            pkg: "chrome-devtools-mcp",
            bin: "chrome-devtools-mcp",
            args: &[],
            cli_bins: &["chrome-devtools"],
            node_req: NodeReq::ChromeDevtools,
            post: PostNpm::ChromeBrowser,
        },
        extra_skills: Some(&PACK_CHROME),
    },
    Entri {
        id: "mcp-camofox",
        tab: Tab::Mcp,
        nama: "Camofox Browser MCP",
        repo: "jo-inc/camofox-browser",
        desc: "31 tool browser anti-deteksi Camoufox untuk agent — sepaket server CLI.",
        tag: "MCP · CLI · Node 22+",
        resep: Resep::McpNpm {
            server: "camofox-browser",
            pkg: "@askjo/camofox-browser",
            bin: "camofox-browser-mcp",
            args: &[],
            cli_bins: &["camofox-browser"],
            node_req: NodeReq::Min(22, 0),
            post: PostNpm::CamoufoxBrowser,
        },
        extra_skills: None,
    },
    Entri {
        id: "mcp-rust-analyzer",
        tab: Tab::Mcp,
        nama: "rust-analyzer MCP",
        repo: "zeenix/rust-analyzer-mcp",
        desc: "Navigasi definisi, referensi, simbol, dan diagnostik proyek Rust.",
        tag: "Rust · Cargo",
        resep: Resep::McpCargo { server: "rust-analyzer", krate: "rust-analyzer-mcp", exe: "rust-analyzer-mcp.exe" },
        extra_skills: None,
    },
    Entri {
        id: "mcp-dart",
        tab: Tab::Mcp,
        nama: "Dart & Flutter MCP",
        repo: "dart-lang/ai/tree/main/pkgs/dart_mcp_server",
        desc: "Analisis kode, test, pub, format, dan hot reload proyek Dart & Flutter.",
        tag: "Dart SDK",
        resep: Resep::McpDart,
        extra_skills: None,
    },
    // ----------------------------- CLI (bundel CLI + Skills) -----------------------------
    Entri {
        id: "cli-reverse-api",
        tab: Tab::Cli,
        nama: "Reverse API Engineer",
        repo: "kalil0321/reverse-api-engineer",
        desc: "Rekam trafik HTTP web lalu hasilkan klien API bertipe — sepaket skill.",
        tag: "CLI · 1 skill",
        resep: Resep::CliUv {
            pkg: "reverse-api-engineer",
            install_spec: "reverse-api-engineer[manual]",
            bins: &["reverse-api-engineer"],
            python_req: ">=3.11",
            need_node: Some(NodeReq::ChromeDevtools),
            ensure_python_cli: false,
            playwright_chromium: true,
            need_chrome: true,
        },
        extra_skills: Some(&PACK_REVERSE_API),
    },
    Entri {
        id: "cli-mitmproxy",
        tab: Tab::Cli,
        nama: "mitmproxy",
        repo: "mitmproxy/mitmproxy",
        desc: "Proxy HTTPS interaktif untuk inspeksi dan modifikasi trafik jaringan.",
        tag: "Python · uv",
        resep: Resep::CliUv {
            pkg: "mitmproxy",
            install_spec: "",
            bins: &["mitmdump", "mitmweb"],
            python_req: ">=3.12",
            need_node: None,
            ensure_python_cli: false,
            playwright_chromium: false,
            need_chrome: false,
        },
        extra_skills: None,
    },
    Entri {
        id: "cli-frida",
        tab: Tab::Cli,
        nama: "Frida",
        repo: "frida/frida",
        desc: "Instrumentasi dinamis untuk hook proses Android, iOS, dan desktop.",
        tag: "Python · uv",
        resep: Resep::CliUv {
            pkg: "frida-tools",
            install_spec: "",
            bins: &["frida", "frida-ps"],
            python_req: ">=3.10",
            need_node: None,
            ensure_python_cli: false,
            playwright_chromium: false,
            need_chrome: false,
        },
        extra_skills: None,
    },
    Entri {
        id: "cli-apktool",
        tab: Tab::Cli,
        nama: "Apktool",
        repo: "iBotPeaches/Apktool",
        desc: "Decode dan rebuild paket APK Android beserta resource-nya.",
        tag: "Java · GitHub",
        resep: Resep::CliApktool,
        extra_skills: None,
    },
    Entri {
        id: "cli-ghidra",
        tab: Tab::Cli,
        nama: "Ghidra",
        repo: "NationalSecurityAgency/ghidra",
        desc: "Suite reverse engineering & decompiler biner NSA (unduhan ±570 MB).",
        tag: "Java · GitHub",
        resep: Resep::CliGhidra,
        extra_skills: None,
    },
    Entri {
        id: "cli-anything-hub",
        tab: Tab::Cli,
        nama: "CLI-Anything",
        repo: "HKUDS/CLI-Anything",
        desc: "Pengelola CLI-Hub & harness CLI untuk software apa pun — sepaket 2 skill.",
        tag: "CLI · 2 skill",
        resep: Resep::CliUv {
            pkg: "cli-anything-hub",
            install_spec: "",
            bins: &["cli-hub"],
            python_req: ">=3.10",
            need_node: None,
            ensure_python_cli: true,
            playwright_chromium: false,
            need_chrome: false,
        },
        extra_skills: Some(&PACK_CLI_ANYTHING),
    },
    // ----------------------------- Skills (murni paket skill) -----------------------------
    Entri {
        id: "skill-antislop",
        tab: Tab::Skill,
        nama: "Anti-Slop",
        repo: "miqdadbadjuber/anti-slop",
        desc: "Filter kualitas UI, copywriting, aksesibilitas, layout mobile, dan kode.",
        tag: "7 skill",
        resep: Resep::Skills(&PACK_ANTISLOP),
        extra_skills: None,
    },
    Entri {
        id: "skill-artcraft",
        tab: Tab::Skill,
        nama: "ArtCraft Skills",
        repo: "midasmatterhorn/artcraft-skills",
        desc: "Kendalikan suite kreatif ArtCraft untuk foto, vektor, desain, video, dan CAD.",
        tag: "19 skill",
        resep: Resep::Skills(&PACK_ARTCRAFT),
        extra_skills: None,
    },
];

pub fn katalog() -> &'static [Entri] {
    KATALOG
}

pub fn cari(id: &str) -> Option<&'static Entri> {
    KATALOG.iter().find(|e| e.id == id)
}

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
// Menjalankan proses
// ---------------------------------------------------------------------------

fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn siapkan_ext(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    path_prefix: &[&Path],
    extra_env: &[(&str, &str)],
) -> Command {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let path_val = if path_prefix.is_empty() {
        path_segar()
    } else {
        let mut parts: Vec<String> = path_prefix.iter().map(|p| p.to_string_lossy().to_string()).collect();
        parts.push(path_segar());
        parts.join(sep)
    };
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .env("PATH", path_val)
        .env("NO_COLOR", "1")
        .env("FORCE_COLOR", "0")
        .env("npm_config_fund", "false")
        .env("npm_config_audit", "false")
        .env("npm_config_update_notifier", "false")
        .env("PYTHONIOENCODING", "utf-8")
        .env("UV_NO_PROGRESS", "1")
        .env("CARGO_TERM_COLOR", "never");
    for (k, v) in extra_env {
        if v.is_empty() {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    cmd.current_dir(cwd.map(|p| p.to_path_buf()).unwrap_or_else(home));
    hide_window(&mut cmd);
    cmd
}

fn siapkan(exe: &Path, args: &[&str], cwd: Option<&Path>) -> Command {
    siapkan_ext(exe, args, cwd, &[], &[])
}

fn strip_ansi(s: &str) -> String {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07").unwrap());
    re.replace_all(s, "").to_string()
}

fn alirkan<R: Read + Send + 'static>(r: R, tx: std::sync::mpsc::Sender<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut br = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let s = String::from_utf8_lossy(&buf).to_string();
                    // Progress bar memakai \r: ambil segmen terakhir yang berisi.
                    let seg = s.split('\r').map(|x| x.trim_end_matches('\n')).filter(|x| !x.trim().is_empty()).last();
                    if let Some(seg) = seg {
                        if tx.send(seg.to_string()).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    })
}

fn nama_exe(exe: &Path) -> String {
    exe.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| exe.display().to_string())
}

/// Jalankan proses, alirkan stdout+stderr ke log, kembalikan Err bila exit code ≠ 0.
fn jalankan_ext(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    path_prefix: &[&Path],
    extra_env: &[(&str, &str)],
    cx: &Ctx,
) -> Hasil {
    (cx.log)(&format!("$ {} {}", nama_exe(exe), args.join(" ")));
    let mut cmd = siapkan_ext(exe, args, cwd, path_prefix, extra_env);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Gagal menjalankan {}: {}", nama_exe(exe), e))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let t1 = alirkan(child.stdout.take().expect("stdout"), tx.clone());
    let t2 = alirkan(child.stderr.take().expect("stderr"), tx);
    let mut tail: VecDeque<String> = VecDeque::new();
    for line in rx {
        let l = strip_ansi(&line);
        let l = l.trim_end();
        if l.trim().is_empty() {
            continue;
        }
        (cx.log)(l);
        let short: String = l.chars().take(140).collect();
        (cx.progress)(&short);
        tail.push_back(l.to_string());
        if tail.len() > 10 {
            tail.pop_front();
        }
    }
    let _ = t1.join();
    let _ = t2.join();
    let st = child.wait().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(tail.into_iter().collect::<Vec<_>>().join("\n"))
    } else {
        let last = tail.back().cloned().unwrap_or_default();
        Err(format!(
            "{} gagal (kode {}){}",
            nama_exe(exe),
            st.code().unwrap_or(-1),
            if last.is_empty() { String::new() } else { format!(": {last}") }
        ))
    }
}

fn jalankan(exe: &Path, args: &[&str], cwd: Option<&Path>, cx: &Ctx) -> Hasil {
    jalankan_ext(exe, args, cwd, &[], &[], cx)
}

/// Jalankan cepat & tangkap stdout (untuk cek versi). None bila gagal.
fn keluaran_ext(exe: &Path, args: &[&str], cwd: Option<&Path>, path_prefix: &[&Path]) -> Option<String> {
    let mut cmd = siapkan_ext(exe, args, cwd, path_prefix, &[]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    if s.trim().is_empty() {
        s = String::from_utf8_lossy(&out.stderr).to_string();
    }
    Some(s.trim().to_string())
}

fn keluaran(exe: &Path, args: &[&str]) -> Option<String> {
    keluaran_ext(exe, args, None, &[])
}

// ---------------------------------------------------------------------------
// Unduh & ekstrak
// ---------------------------------------------------------------------------

fn fmt_mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

fn parse_content_length_terakhir(raw: &str) -> Option<u64> {
    let mut current: Option<u64> = None;
    let mut in_2xx = false;
    for line in raw.lines() {
        let l = line.trim();
        if l.starts_with("HTTP/") {
            in_2xx = l
                .split_whitespace()
                .nth(1)
                .and_then(|c| c.parse::<u16>().ok())
                .map(|c| (200..300).contains(&c))
                .unwrap_or(false);
            if in_2xx {
                current = None;
            }
            continue;
        }
        if in_2xx {
            if let Some((k, v)) = l.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    if let Ok(n) = v.trim().parse::<u64>() {
                        if n > 0 {
                            current = Some(n);
                        }
                    }
                }
            }
        }
    }
    current
}

fn unduh(url: &str, dest: &Path, label: &str, total: Option<u64>, cx: &Ctx) -> Result<(), String> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("Gagal membuat folder {}: {e}", p.display()))?;
    }
    let _ = std::fs::remove_file(dest);
    let hdr_path = dest.with_extension("zr-hdr");
    let _ = std::fs::remove_file(&hdr_path);
    (cx.log)(&format!(
        "Mengunduh {label}{} …",
        total.map(|t| format!(" ({})", fmt_mb(t))).unwrap_or_default()
    ));
    let curl = system32("curl.exe");
    let dest_s = dest.to_string_lossy().to_string();
    let hdr_s = hdr_path.to_string_lossy().to_string();
    let mut cmd = siapkan(
        &curl,
        &["-L", "--fail", "--retry", "3", "--retry-delay", "2", "-sS", "-D", &hdr_s, "-o", &dest_s, url],
        None,
    );
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Gagal menjalankan curl: {e}"))?;
    let mut err_pipe = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    let mut total_eff = total;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if total_eff.is_none() {
                    if let Ok(raw) = std::fs::read_to_string(&hdr_path) {
                        total_eff = parse_content_length_terakhir(&raw);
                    }
                }
                let got = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
                let msg = match total_eff {
                    Some(t) if t > 0 => format!(
                        "Mengunduh {label}: {} / {} ({:.0}%)",
                        fmt_mb(got),
                        fmt_mb(t),
                        (got as f64 / t as f64 * 100.0).min(100.0)
                    ),
                    _ => format!("Mengunduh {label}: {}", fmt_mb(got)),
                };
                (cx.progress)(&msg);
                std::thread::sleep(Duration::from_millis(220));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&hdr_path);
                return Err(e.to_string());
            }
        }
    };
    let _ = std::fs::remove_file(&hdr_path);
    let err_s = err_thread.join().unwrap_or_default();
    if !status.success() {
        let _ = std::fs::remove_file(dest);
        return Err(format!("Unduhan {label} gagal: {}", err_s.trim()));
    }
    let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    (cx.progress)(&format!("Mengunduh {label}: {} (100%)", fmt_mb(size)));
    (cx.log)(&format!("Selesai mengunduh {label} ({}).", fmt_mb(size)));
    Ok(())
}

fn ekstrak(arsip: &Path, ke: &Path, cx: &Ctx) -> Result<(), String> {
    std::fs::create_dir_all(ke).map_err(|e| e.to_string())?;
    (cx.progress)("Mengekstrak arsip…");
    let tar = system32("tar.exe");
    let a = arsip.to_string_lossy().to_string();
    let k = ke.to_string_lossy().to_string();
    let mut cmd = siapkan(&tar, &["-xf", &a, "-C", &k], None);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Gagal menjalankan tar: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let tar_err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    // Fallback PowerShell Expand-Archive bila tar gagal pada arsip .zip tertentu.
    if arsip.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("zip")).unwrap_or(false) {
        let ps = system32("WindowsPowerShell\\v1.0\\powershell.exe");
        let a_esc = a.replace('\'', "''");
        let k_esc = k.replace('\'', "''");
        let script = format!("Expand-Archive -LiteralPath '{a_esc}' -DestinationPath '{k_esc}' -Force");
        let mut pcmd = siapkan(&ps, &["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script], None);
        pcmd.stdout(Stdio::null()).stderr(Stdio::piped());
        if let Ok(pout) = pcmd.output() {
            if pout.status.success() {
                return Ok(());
            }
        }
    }
    Err(format!("Ekstrak gagal: {tar_err}"))
}

fn fetch_json(url: &str, label: &str, cx: &Ctx) -> Result<Value, String> {
    (cx.progress)(&format!("Memeriksa metadata {label}…"));
    let curl = system32("curl.exe");
    let mut cmd = siapkan(
        &curl,
        &["-L", "--fail", "--retry", "3", "--retry-delay", "2", "-sS", "-A", "zcode-rotator", url],
        None,
    );
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Gagal menjalankan curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Gagal membaca {label}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("Respons {label} tidak valid: {e}"))
}

/// Satu-satunya subfolder di `dir` (akar arsip GitHub/rilis).
fn akar_tunggal(dir: &Path) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if dirs.len() == 1 {
        dirs.into_iter().next()
    } else {
        None
    }
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder_kerja(tag: &str) -> TempDir {
    let ts = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
    TempDir(std::env::temp_dir().join(format!("zr-integrasi-{tag}-{ts}")))
}

fn salin_rek(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_file() {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let p = e.path();
        let t = dst.join(e.file_name());
        if p.is_dir() {
            salin_rek(&p, &t)?;
        } else {
            std::fs::copy(&p, &t)?;
        }
    }
    Ok(())
}

fn hapus_folder(p: &Path) -> Result<(), String> {
    if p.exists() {
        std::fs::remove_dir_all(p).map_err(|e| format!("Gagal menghapus {}: {e}", p.display()))?;
    }
    Ok(())
}

/// Info aset rilis terbaru GitHub: (tag, nama aset, url, ukuran).
fn github_rilis(repo: &str, cocok: &dyn Fn(&str) -> bool, cx: &Ctx) -> Result<(String, String, String, u64), String> {
    (cx.progress)("Memeriksa rilis terbaru di GitHub…");
    let curl = system32("curl.exe");
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut cmd = siapkan(
        &curl,
        &["-L", "--fail", "-sS", "-H", "Accept: application/vnd.github+json", "-A", "zcode-rotator", &url],
        None,
    );
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("Gagal menjalankan curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Gagal membaca rilis {repo}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("Respons GitHub tidak valid: {e}"))?;
    let tag = v["tag_name"].as_str().unwrap_or("").to_string();
    for a in v["assets"].as_array().cloned().unwrap_or_default() {
        let name = a["name"].as_str().unwrap_or("");
        if cocok(name) {
            return Ok((
                tag,
                name.to_string(),
                a["browser_download_url"].as_str().unwrap_or("").to_string(),
                a["size"].as_u64().unwrap_or(0),
            ));
        }
    }
    Err(format!("Aset rilis {repo} ({tag}) tidak ditemukan."))
}

// ---------------------------------------------------------------------------
// Variabel lingkungan user (Windows)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn siarkan_env() {
    use windows::core::w;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    unsafe {
        let s = w!("Environment");
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(s.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            None,
        );
    }
}

#[cfg(windows)]
fn tambah_path_user(dir: &Path, cx: &Ctx) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ};
    use winreg::{RegKey, RegValue};
    let d = dir.to_string_lossy().to_string();
    let Ok(env) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
    else {
        (cx.log)("Peringatan: gagal membuka registry Environment user.");
        return;
    };
    let cur: String = env.get_value("Path").unwrap_or_default();
    let norm = |s: &str| expand_env(s.trim()).trim_end_matches('\\').to_lowercase();
    if cur.split(';').any(|p| norm(p) == norm(&d)) {
        return;
    }
    let baru = if cur.trim().is_empty() {
        d.clone()
    } else if cur.ends_with(';') {
        format!("{cur}{d}")
    } else {
        format!("{cur};{d}")
    };
    let mut wide: Vec<u16> = baru.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.iter().flat_map(|c| c.to_le_bytes()).collect();
    match env.set_raw_value("Path", &RegValue { bytes, vtype: REG_EXPAND_SZ }) {
        Ok(_) => {
            siarkan_env();
            (cx.log)(&format!("Ditambahkan ke PATH user: {d}"));
        }
        Err(e) => (cx.log)(&format!("Peringatan: gagal menambah PATH user: {e}")),
    }
}

#[cfg(not(windows))]
fn tambah_path_user(_dir: &Path, _cx: &Ctx) {}

fn hapus_entry_dari_path(cur: &str, target: &str) -> Option<String> {
    let norm = |s: &str| expand_env(s.trim()).trim_end_matches('\\').to_lowercase();
    let target_norm = norm(target);
    let mut removed = false;
    let kept: Vec<&str> = cur
        .split(';')
        .filter(|p| {
            let t = p.trim();
            if t.is_empty() {
                return false;
            }
            if norm(t) == target_norm {
                removed = true;
                false
            } else {
                true
            }
        })
        .collect();
    removed.then(|| kept.join(";"))
}

#[cfg(windows)]
fn hapus_path_user(dir: &Path, cx: &Ctx) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ};
    use winreg::{RegKey, RegValue};
    let d = dir.to_string_lossy().to_string();
    let Ok(env) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
    else {
        return;
    };
    let cur: String = env.get_value("Path").unwrap_or_default();
    let Some(baru) = hapus_entry_dari_path(&cur, &d) else {
        return;
    };
    let mut wide: Vec<u16> = baru.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.iter().flat_map(|c| c.to_le_bytes()).collect();
    if env.set_raw_value("Path", &RegValue { bytes, vtype: REG_EXPAND_SZ }).is_ok() {
        siarkan_env();
        (cx.log)(&format!("Dihapus dari PATH user: {d}"));
    }
}

#[cfg(not(windows))]
fn hapus_path_user(_dir: &Path, _cx: &Ctx) {}

#[cfg(windows)]
fn set_env_user(name: &str, val: Option<&str>) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;
    if let Ok(env) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE) {
        let _ = match val {
            Some(v) => env.set_value(name, &v.to_string()),
            None => env.delete_value(name),
        };
        siarkan_env();
    }
}

#[cfg(not(windows))]
fn set_env_user(_name: &str, _val: Option<&str>) {}

#[cfg(windows)]
fn get_env_user(name: &str) -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER).open_subkey("Environment").ok()?.get_value::<String, _>(name).ok()
}

#[cfg(not(windows))]
fn get_env_user(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

// ---------------------------------------------------------------------------
// Konfigurasi MCP ZCode (~/.zcode/cli/config.json)
// ---------------------------------------------------------------------------

fn baca_config() -> Result<Value, String> {
    let p = mcp_config_path();
    if !p.is_file() {
        return Ok(json!({}));
    }
    let s = std::fs::read_to_string(&p).map_err(|e| format!("Gagal membaca {}: {e}", p.display()))?;
    let s = s.trim_start_matches('\u{feff}');
    if s.trim().is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(s).map_err(|e| format!("config.json ZCode tidak valid: {e}"))?;
    Ok(if v.is_object() { v } else { json!({}) })
}

fn tulis_config(v: &Value) -> Result<(), String> {
    let p = mcp_config_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    if p.is_file() {
        let _ = std::fs::copy(&p, p.with_file_name("config.json.zr-backup"));
    }
    let s = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    let tmp = p.with_file_name("config.json.zr-tmp");
    std::fs::write(&tmp, format!("{s}\n")).map_err(|e| format!("Gagal menulis config: {e}"))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("Gagal menyimpan config: {e}"))?;
    Ok(())
}

pub fn mcp_server(name: &str) -> Option<Value> {
    baca_config().ok()?.get("mcp")?.get("servers")?.get(name).cloned()
}

fn mcp_set(name: &str, command: &Path, args: &[String], cx: &Ctx) -> Result<(), String> {
    let mut v = baca_config()?;
    let root = v.as_object_mut().ok_or("config.json bukan objek")?;
    let mcp = root.entry("mcp").or_insert_with(|| json!({}));
    if !mcp.is_object() {
        *mcp = json!({});
    }
    let servers = mcp.as_object_mut().unwrap().entry("servers").or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    let mut entry = Map::new();
    entry.insert("command".into(), Value::String(command.to_string_lossy().to_string()));
    entry.insert("args".into(), Value::Array(args.iter().map(|a| Value::String(a.clone())).collect()));
    // Pertahankan env/opsi tambahan buatan user bila server sudah ada.
    if let Some(Value::Object(old)) = servers.get(name) {
        for (k, val) in old {
            if k != "command" && k != "args" {
                entry.insert(k.clone(), val.clone());
            }
        }
    }
    servers.as_object_mut().unwrap().insert(name.to_string(), Value::Object(entry));
    tulis_config(&v)?;
    (cx.log)(&format!("MCP \"{name}\" didaftarkan di {}", mcp_config_path().display()));
    Ok(())
}

fn mcp_hapus(name: &str, cx: &Ctx) -> Result<bool, String> {
    let mut v = baca_config()?;
    let removed = v
        .get_mut("mcp")
        .and_then(|m| m.get_mut("servers"))
        .and_then(|s| s.as_object_mut())
        .map(|s| s.remove(name).is_some())
        .unwrap_or(false);
    if removed {
        tulis_config(&v)?;
        (cx.log)(&format!("MCP \"{name}\" dihapus dari config ZCode."));
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Node.js / npm (otomatis unduh LTS portabel tanpa UAC bila belum ada / lama)
// ---------------------------------------------------------------------------

fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let clean = s.trim().trim_start_matches('v');
    let core = clean.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let maj: u32 = it.next()?.parse().ok()?;
    let min: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let pat: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    Some((maj, min, pat))
}

fn node_memenuhi(v: (u32, u32, u32), req: NodeReq) -> bool {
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

fn versi_node(node: &Path) -> Option<(u32, u32, u32)> {
    let s = keluaran(node, &["-v"])?;
    parse_semver(&s)
}

fn npm_for_node(node: &Path) -> Option<PathBuf> {
    let p = node.with_file_name(if cfg!(windows) { "npm.cmd" } else { "npm" });
    p.is_file().then_some(p)
}

fn node_kandidat() -> Vec<PathBuf> {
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

fn cari_node(req: NodeReq) -> Option<(PathBuf, (u32, u32, u32))> {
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

fn node_exe() -> Option<PathBuf> {
    node_kandidat().into_iter().next()
}

fn npm_cmd() -> Option<PathBuf> {
    for n in node_kandidat() {
        if let Some(p) = npm_for_node(&n) {
            return Some(p);
        }
    }
    which("npm")
}

fn winget_install(id: &str, label: &str, cx: &Ctx) -> Result<(), String> {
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
fn pilih_rilis_node_lts(index: &Value, arch_zip: &str, req: NodeReq) -> Option<String> {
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

fn pasang_node_portabel(req: NodeReq, cx: &Ctx) -> Result<PathBuf, String> {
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

fn pastikan_node(req: NodeReq, cx: &Ctx) -> Result<PathBuf, String> {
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

fn npm_pkg_dir(pkg: &str) -> Option<PathBuf> {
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
fn npm_bin_script(pkg: &str, bin: &str) -> Option<PathBuf> {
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

fn npm_install_spec(node: &Path, spec: &str, ignore_scripts: bool, cx: &Ctx) -> Result<(), String> {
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

fn npm_install_for_node(node: &Path, pkg: &str, ignore_scripts: bool, cx: &Ctx) -> Result<(), String> {
    let spec = format!("{pkg}@latest");
    npm_install_spec(node, &spec, ignore_scripts, cx)
}

/// Jika `node` default di PATH sistem lebih tua dari syarat (mis. HKLM punya Node lama),
/// buat shim CLI di `zr-tools\bin` yang langsung memanggil `node` portabel yang sesuai.
fn pastikan_shim_node_cli(node: &Path, req: NodeReq, pkg: &str, cli_bins: &[&str], cx: &Ctx) {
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

fn npm_uninstall(pkg: &str, cx: &Ctx) -> Result<(), String> {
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

fn chrome_portabel_exe() -> PathBuf {
    tools_dir().join("chrome").join("chrome.exe")
}

fn cari_chrome_sistem() -> Option<PathBuf> {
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
fn cari_chrome() -> Option<(PathBuf, bool)> {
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
fn pastikan_chrome_junction(portabel_dir: &Path, cx: &Ctx) -> Option<PathBuf> {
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

fn tulis_cd4a_config(chrome_exe: &Path, cx: &Ctx) {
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

fn pastikan_chrome(cx: &Ctx) -> Result<(PathBuf, bool), String> {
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

fn camoufox_cache_dir() -> PathBuf {
    local_appdata().join("camoufox").join("camoufox").join("Cache")
}

fn camoufox_ready() -> bool {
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
fn camofox_playwright_ok(pkg_dir: &Path) -> bool {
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

fn pastikan_camoufox_browser(node: &Path, pkg_dir: &Path, cx: &Ctx) -> Result<(), String> {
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

fn camofox_launcher_path() -> PathBuf {
    tools_dir().join("camofox-mcp-launcher.mjs")
}

/// Tulis wrapper MCP untuk Camofox yang otomatis menyalakan server REST lokal
/// (`server.js` di port 9377) saat MCP dipanggil agent sehingga langsung terkoneksi.
fn tulis_camofox_launcher(pkg_dir: &Path, mcp_script: &Path, cx: &Ctx) -> Result<PathBuf, String> {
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

const PKG_DIR = {pkg_json};
const SERVER_JS = {srv_json};
const MCP_JS = {mcp_json};
const PORT = Number(process.env.CAMOFOX_PORT || process.env.PORT || 9377);
const BASE_URL = (process.env.CAMOFOX_BASE_URL || `http://127.0.0.1:${{PORT}}`).replace(/\/$/, '');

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

fn cargo_exe() -> Option<PathBuf> {
    which("cargo").or_else(|| {
        let p = cargo_home().join("bin").join("cargo.exe");
        p.is_file().then_some(p)
    })
}

fn rustup_exe() -> Option<PathBuf> {
    which("rustup").or_else(|| {
        let p = cargo_home().join("bin").join("rustup.exe");
        p.is_file().then_some(p)
    })
}

fn msvc_tersedia() -> bool {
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

fn rust_analyzer_tersedia() -> bool {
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

fn pastikan_rust(cx: &Ctx) -> Result<(PathBuf, Option<PathBuf>), String> {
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

fn uv_exe() -> Option<PathBuf> {
    which("uv").or_else(|| {
        [
            home().join(".local").join("bin").join("uv.exe"),
            tools_bin().join("uv.exe"),
        ]
        .into_iter()
        .find(|p| p.is_file())
    })
}

fn cari_file_rek(dir: &Path, nama_lower: &str) -> Option<PathBuf> {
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

fn pasang_uv_github(cx: &Ctx) -> Result<PathBuf, String> {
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

fn pastikan_uv(cx: &Ctx) -> Result<PathBuf, String> {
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
fn cari_python_nyata() -> Option<PathBuf> {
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

fn pastikan_python_cli(uv: &Path, cx: &Ctx) -> Result<(), String> {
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

fn playwright_chromium_ready() -> bool {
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

fn pastikan_playwright_chromium(uv: &Path, pkg: &str, cx: &Ctx) -> Result<(), String> {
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

fn reverse_api_config_path() -> PathBuf {
    home().join(".reverse-api").join("config.json")
}

fn opencode_siap() -> bool {
    npm_pkg_dir("opencode-ai").is_some()
        && which("opencode")
            .and_then(|p| keluaran(&p, &["--version"]))
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
}

fn reverse_api_config_siap() -> bool {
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

fn pastikan_reverse_api_siap(node: &Path, cx: &Ctx) -> Result<(), String> {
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
fn verifikasi_mcp_hidup(server: &str, command: &Path, args: &[String], cx: &Ctx) -> Result<usize, String> {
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

fn verifikasi_cli_hidup(bin: &str, cx: &Ctx) {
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

fn versi_jdk(home: &Path) -> Option<u32> {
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

fn kandidat_jdk() -> Vec<PathBuf> {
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

fn cari_jdk(min: u32) -> Option<(PathBuf, u32)> {
    kandidat_jdk()
        .into_iter()
        .filter_map(|h| versi_jdk(&h).map(|m| (h, m)))
        .filter(|(_, m)| *m >= min)
        .max_by_key(|(_, m)| *m)
}

fn pastikan_java_home_env(jdk: &Path, cx: &Ctx) {
    let existing_ok = get_env_user("JAVA_HOME")
        .map(|v| PathBuf::from(v).join("bin").join("java.exe").is_file())
        .unwrap_or(false);
    if !existing_ok {
        let s = jdk.to_string_lossy().to_string();
        set_env_user("JAVA_HOME", Some(&s));
        (cx.log)(&format!("JAVA_HOME disetel ke {s}"));
    }
}

fn pastikan_jdk(min: u32, cx: &Ctx) -> Result<PathBuf, String> {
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

fn tulis_shim(nama: &str, isi: &str, cx: &Ctx) -> Result<PathBuf, String> {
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

fn dart_exe() -> Option<PathBuf> {
    let cand = [
        local_appdata().join("dart-sdk").join("bin").join("dart.exe"),
        zcode_dir().join("tools").join("flutter").join("bin").join("cache").join("dart-sdk").join("bin").join("dart.exe"),
        PathBuf::from("C:\\src\\flutter\\bin\\cache\\dart-sdk\\bin\\dart.exe"),
        PathBuf::from("C:\\flutter\\bin\\cache\\dart-sdk\\bin\\dart.exe"),
        local_appdata().join("flutter").join("bin").join("cache").join("dart-sdk").join("bin").join("dart.exe"),
    ];
    which("dart.exe").or_else(|| cand.into_iter().find(|p| p.is_file()))
}

fn versi_dart_lengkap(dart: &Path) -> Option<String> {
    let s = keluaran(dart, &["--version"])?;
    let idx = s.find("version:")?;
    let v = s[idx + 8..].trim();
    let tok = v.split_whitespace().next()?;
    let clean = tok.split(['-', '+']).next()?;
    (!clean.is_empty()).then(|| clean.to_string())
}

fn versi_dart(dart: &Path) -> Option<(u32, u32)> {
    let v = versi_dart_lengkap(dart)?;
    let mut it = v.split(|c: char| !c.is_ascii_digit());
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

fn pasang_dart_sdk(cx: &Ctx) -> Result<PathBuf, String> {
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

// ---------------------------------------------------------------------------
// Ringkasan Prasyarat (untuk modal detail & CLI)
// ---------------------------------------------------------------------------

fn label_node_status(req: NodeReq) -> String {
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

fn st(state: i32, text: &str, detail: String) -> Status {
    Status { state, text: text.to_string(), detail }
}

fn mcp_exec_path_arg(args: &[String]) -> Option<String> {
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

fn status_mcp(server: &str) -> Status {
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

fn status_bins(bins: &[&str]) -> Status {
    let found: Vec<PathBuf> = bins.iter().filter_map(|b| which(b)).collect();
    if found.len() == bins.len() {
        st(1, "Terpasang", found[0].display().to_string())
    } else if !found.is_empty() {
        st(2, "Sebagian", format!("{} dari {} perintah ditemukan", found.len(), bins.len()))
    } else {
        st(0, "Belum terpasang", String::new())
    }
}

fn ghidra_dir() -> PathBuf {
    tools_dir().join("ghidra")
}

fn versi_ghidra(dir: &Path) -> Option<String> {
    let s = std::fs::read_to_string(dir.join("Ghidra").join("application.properties")).ok()?;
    s.lines()
        .find(|l| l.starts_with("application.version="))
        .map(|l| l.trim_start_matches("application.version=").trim().to_string())
}

fn status_ghidra() -> Status {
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

fn status_apktool() -> Status {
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

fn status_skills(pack: &SkillPack) -> Status {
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

fn status_mcp_npm(server: &str, cli_bins: &[&str], node_req: NodeReq, post: PostNpm) -> Status {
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

fn gabung_status_skill(primary: Status, primary_label: &str, sk: Status, skill_count: usize) -> Status {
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

fn cek_bins(bins: &[&str]) -> Result<(), String> {
    let hilang: Vec<&str> = bins.iter().copied().filter(|b| which(b).is_none()).collect();
    if hilang.is_empty() {
        Ok(())
    } else {
        Err(format!("Instalasi selesai tetapi perintah {} tidak ditemukan di PATH.", hilang.join(", ")))
    }
}

fn pasang_apktool(cx: &Ctx) -> Hasil {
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

fn pasang_ghidra(cx: &Ctx) -> Hasil {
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

fn pasang_skills(pack: &SkillPack, cx: &Ctx) -> Hasil {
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
fn hapus_folder_kuat(p: &Path) -> Result<(), String> {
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
fn hentikan_proses_cocok(exe_allow: &[&str], pola: &[&str], cx: &Ctx) {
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
fn hentikan_proses_cocok(_exe_allow: &[&str], _pola: &[&str], _cx: &Ctx) {}

fn npm_semua_bin(pkg: &str) -> Vec<String> {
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

fn hapus_npm_menyeluruh(pkg: &str, extra_bins: &[&str], cx: &Ctx) -> Result<bool, String> {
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

fn uv_tools_root(uv: Option<&Path>) -> PathBuf {
    uv.and_then(|u| keluaran(u, &["tool", "dir"]))
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or_else(|| appdata().join("uv").join("tools"))
}

fn hapus_cli_uv_menyeluruh(pkg: &str, bins: &[&str], cx: &Ctx) -> Result<bool, String> {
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

fn masih_butuh_chrome(exclude_id: &str) -> bool {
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

fn hapus_chrome_portabel_jika_tidak_dipakai(exclude_id: &str, cx: &Ctx) -> Result<bool, String> {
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

fn masih_butuh_jdk(exclude_id: &str) -> bool {
    KATALOG.iter().any(|e| {
        if e.id == exclude_id {
            return false;
        }
        matches!(e.resep, Resep::CliApktool | Resep::CliGhidra) && status(e).state != 0
    })
}

fn hapus_jdk_kelolaan_jika_tidak_dipakai(exclude_id: &str, cx: &Ctx) -> bool {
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

fn hapus_skills(pack: &SkillPack, cx: &Ctx) -> Result<usize, String> {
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

// ---------------------------------------------------------------------------
// Deteksi Pembaruan (npm, crates.io, Dart, PyPI, GitHub Releases & Commits Atom)
// ---------------------------------------------------------------------------

static REV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn catalog_revs_path() -> PathBuf {
    tools_dir().join("catalog-revs.json")
}

fn skill_rev_key(pack: &SkillPack) -> String {
    format!("skill:{}@{}", pack.repo, pack.branch)
}

fn baca_rev(key: &str) -> Option<String> {
    let _g = REV_LOCK.lock().ok();
    let raw = std::fs::read_to_string(catalog_revs_path()).ok()?;
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    v.get(key)?.as_str().map(|s| s.to_string())
}

fn simpan_rev(key: &str, val: &str) {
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

fn hapus_rev(key: &str) {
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

fn curl_teks_cepat(url: &str) -> Option<String> {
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

fn curl_head_cepat(url: &str) -> Option<String> {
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
fn ekstrak_versi_angka(s: &str) -> Option<Vec<u32>> {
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

fn versi_lebih_baru(lokal: &str, terbaru: &str) -> bool {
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

fn versi_pendek(s: &str) -> String {
    ekstrak_versi_angka(s)
        .map(|v| v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("."))
        .unwrap_or_else(|| s.trim().trim_start_matches(['v', 'V']).to_string())
}

fn parse_github_release_tag(headers: &str) -> Option<String> {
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

fn parse_github_atom_latest(xml: &str) -> Option<(String, Option<i64>)> {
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

fn github_commit_terbaru(repo: &str, branch: &str) -> Option<(String, Option<i64>)> {
    let url = format!("https://github.com/{repo}/commits/{branch}.atom");
    let xml = curl_teks_cepat(&url)?;
    parse_github_atom_latest(&xml)
}

fn github_release_terbaru(repo: &str) -> Option<String> {
    let url = format!("https://github.com/{repo}/releases/latest");
    let hdr = curl_head_cepat(&url)?;
    parse_github_release_tag(&hdr)
}

fn dart_versi_terbaru_remote() -> Option<String> {
    let body = curl_teks_cepat("https://storage.googleapis.com/dart-archive/channels/stable/release/latest/VERSION")?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["version"].as_str().map(|s| s.to_string())
}

fn versi_npm_terpasang(pkg: &str) -> Option<String> {
    let dir = npm_pkg_dir(pkg)?;
    let raw = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v["version"].as_str().map(|s| s.to_string())
}

fn versi_npm_terbaru(pkg: &str) -> Option<String> {
    let enc = pkg.replace('@', "%40").replace('/', "%2F");
    let body = curl_teks_cepat(&format!("https://registry.npmjs.org/{enc}/latest"))?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["version"].as_str().map(|s| s.to_string())
}

fn versi_cargo_terpasang(krate: &str, exe: &str) -> Option<String> {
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

fn versi_cargo_terbaru(krate: &str) -> Option<String> {
    let body = curl_teks_cepat(&format!("https://crates.io/api/v1/crates/{krate}"))?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["crate"]["max_stable_version"]
        .as_str()
        .or_else(|| v["crate"]["newest_version"].as_str())
        .map(|s| s.to_string())
}

fn versi_uv_tool_terpasang(pkg: &str, bins: &[&str]) -> Option<String> {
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

fn versi_pypi_terbaru(pkg: &str) -> Option<String> {
    let body = curl_teks_cepat(&format!("https://pypi.org/pypi/{pkg}/json"))?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v["info"]["version"].as_str().map(|s| s.to_string())
}

fn skill_mtime_terbaru_utc(pack: &SkillPack) -> Option<i64> {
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

fn buat_info_update(lokal: &str, terbaru: &str) -> InfoUpdate {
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
        assert_eq!(katalog().iter().filter(|e| e.tab == Tab::Mcp).count(), 5);
        assert_eq!(katalog().iter().filter(|e| e.tab == Tab::Cli).count(), 6);
        assert_eq!(katalog().iter().filter(|e| e.tab == Tab::Skill).count(), 2);
        // Bundel MCP & CLI membawa skill pendampingnya masing-masing
        assert!(cari("mcp-rea").unwrap().extra_skills.is_some());
        assert!(cari("mcp-chrome-devtools").unwrap().extra_skills.is_some());
        assert!(cari("cli-reverse-api").unwrap().extra_skills.is_some());
        assert!(cari("cli-anything-hub").unwrap().extra_skills.is_some());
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
