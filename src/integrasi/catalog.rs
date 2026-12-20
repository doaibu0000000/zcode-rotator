// integrasi/catalog.rs — Katalog statis MCP Server, CLI & Skills ZCode
use super::*;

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

static PACK_RUST_ANYTHING: SkillPack = SkillPack {
    repo: "erkamyaman/rust-anything",
    branch: "main",
    skills: &[("skills/rust-anything", "rust-anything")],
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

pub(super) static KATALOG: &[Entri] = &[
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
        id: "mcp-rust-anything",
        tab: Tab::Mcp,
        nama: "Rust Anything",
        repo: "erkamyaman/rust-anything",
        desc: "Port & migrasi TS/JS, Python, Go, C, Java ke Rust terverifikasi — sepaket CLI & skill.",
        tag: "MCP · CLI · 1 skill",
        resep: Resep::McpRustAnything,
        extra_skills: Some(&PACK_RUST_ANYTHING),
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

