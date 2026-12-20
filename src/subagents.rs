// subagents.rs — Pengatur Built-in Subagents ZCode (general-purpose & Explore)
// serta orkestrasi auto-panggil & jumlah agent paralel.
//
// File yang dibaca & dipantau LIVE oleh ZCode Desktop:
//   ~/.zcode/v2/agents-state.json           → model & reasoning built-in subagents
//   ~/.zcode/v2/subagent-orchestration.json → setelan auto-panggil & jumlah agent paralel
//   ~/.zcode/AGENTS.md                      → instruksi global (blok terkelola ZCode Rotator)
//   ~/.zcode/cli/config.json                → hook UserPromptSubmit (type: "process")

use crate::cfg;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_PROVIDER_ID: &str = "account:zai-start-plan";
pub const MAX_AGENT_COUNT: u8 = 8;

const AGENTS_MD_START: &str = "<!-- ZCODE-ROTATOR:SUBAGENTS:START -->";
const AGENTS_MD_END: &str = "<!-- ZCODE-ROTATOR:SUBAGENTS:END -->";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrchestrationConfig {
    /// true = selalu panggil agent saat bertanya/mengerjakan tugas;
    /// false = panggil paralel penuh terutama pada proyek/tugas besar.
    pub always_call: bool,
    /// Jumlah agent `general-purpose` paralel (0 = nonaktif / bawaan ZCode, 1..=8).
    pub general_purpose_count: u8,
    /// Jumlah agent `Explore` paralel (0 = nonaktif / bawaan ZCode, 1..=8).
    pub explore_count: u8,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            always_call: true,
            general_purpose_count: 0,
            explore_count: 0,
        }
    }
}

impl OrchestrationConfig {
    pub fn clamp(mut self) -> Self {
        self.general_purpose_count = self.general_purpose_count.min(MAX_AGENT_COUNT);
        self.explore_count = self.explore_count.min(MAX_AGENT_COUNT);
        self
    }

    pub fn total_agents(&self) -> u8 {
        self.general_purpose_count.saturating_add(self.explore_count)
    }

    pub fn is_active(&self) -> bool {
        self.total_agents() > 0
    }

    pub fn count_for(&self, agent_name: &str) -> u8 {
        match agent_name {
            "general-purpose" => self.general_purpose_count,
            "Explore" => self.explore_count,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltInAgentInfo {
    pub name: String,
    pub description: String,
    pub tools_label: String,
    pub color: String,
    /// `"GLM-5.4"`, `"GLM-5.3-Flash"`, `"default"`, `"inherit"`, atau model kustom lainnya.
    pub model_mode: String,
    /// `"low"`, `"high"`, `"max"` (berlaku saat model spesifik dipilih).
    pub reasoning: String,
    /// Label ringkas untuk CLI / ringkasan status.
    pub summary: String,
    /// Jumlah agent paralel yang diatur user untuk subagent ini (0 = bawaan ZCode, 1..=8).
    pub auto_count: i32,
}

// ---------------------------------------------------------------------------
// Lokasi file (mengikuti resolveZCodeStorageRoot ZCode)
// ---------------------------------------------------------------------------

pub fn zcode_storage_root() -> PathBuf {
    let home = PathBuf::from(cfg::zcode_data_home());
    let cli_cfg = home.join(".zcode").join("cli").join("config.json");
    if let Ok(raw) = std::fs::read_to_string(&cli_cfg) {
        let trimmed = raw.trim_start_matches('\u{feff}');
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if let Some(dir) = v.get("storage").and_then(|s| s.get("dir")).and_then(|d| d.as_str()) {
                let d = dir.trim();
                if !d.is_empty() {
                    if let Some(rest) = d.strip_prefix("~/").or_else(|| d.strip_prefix("~\\")) {
                        return home.join(rest);
                    }
                    if d == "~" {
                        return home;
                    }
                    return PathBuf::from(d);
                }
            }
        }
    }
    home.join(".zcode")
}

pub fn state_file_path() -> PathBuf {
    zcode_storage_root().join("v2").join("agents-state.json")
}

pub fn orchestration_file_path() -> PathBuf {
    zcode_storage_root().join("v2").join("subagent-orchestration.json")
}

pub fn agents_md_path() -> PathBuf {
    zcode_storage_root().join("AGENTS.md")
}

pub fn cli_config_path() -> PathBuf {
    zcode_storage_root().join("cli").join("config.json")
}

fn canonical_zr_exe() -> PathBuf {
    cfg::app_dir().join(if cfg!(windows) { "zr.exe" } else { "zr" })
}

// ---------------------------------------------------------------------------
// Pembacaan & penulisan agents-state.json (atomik)
// ---------------------------------------------------------------------------

fn empty_state() -> Value {
    json!({
        "builtInModelDefaultsRevision": 1,
        "builtInModelSelectionOverrides": {},
        "builtInModelInheritParent": [],
        "pluginAgentModelSelectionOverrides": {},
        "disabledAgentIds": []
    })
}

fn read_state_at(path: &Path) -> Result<Value, String> {
    if !path.is_file() {
        return Ok(empty_state());
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("Gagal membaca {}: {e}", path.display()))?;
    let trimmed = raw.trim_start_matches('\u{feff}');
    if trimmed.trim().is_empty() {
        return Ok(empty_state());
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(mut m)) => {
            let rev = m
                .get("builtInModelDefaultsRevision")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if rev < 1 {
                m.insert("builtInModelDefaultsRevision".into(), json!(1));
            }
            if !m.get("builtInModelSelectionOverrides").map(|v| v.is_object()).unwrap_or(false) {
                m.insert("builtInModelSelectionOverrides".into(), json!({}));
            }
            if !m.get("builtInModelInheritParent").map(|v| v.is_array()).unwrap_or(false) {
                m.insert("builtInModelInheritParent".into(), json!([]));
            }
            if !m.get("pluginAgentModelSelectionOverrides").map(|v| v.is_object()).unwrap_or(false) {
                m.insert("pluginAgentModelSelectionOverrides".into(), json!({}));
            }
            if !m.get("disabledAgentIds").map(|v| v.is_array()).unwrap_or(false) {
                m.insert("disabledAgentIds".into(), json!([]));
            }
            Ok(Value::Object(m))
        }
        Ok(_) | Err(_) => Ok(empty_state()),
    }
}

fn write_state_at(path: &Path, val: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Gagal membuat folder {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    let tmp = path.with_file_name("agents-state.json.zr-tmp");
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| format!("Gagal menulis {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("Gagal menyimpan {}: {e}", path.display()))?;
    Ok(())
}

fn normalize_reasoning(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "low" => String::from("low"),
        "high" => String::from("high"),
        _ => String::from("max"),
    }
}

fn display_reasoning(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "low" => "Low",
        "high" => "High",
        _ => "Max",
    }
}

pub fn load_builtin_at(state_path: &Path) -> Result<Vec<BuiltInAgentInfo>, String> {
    let orch = state_path
        .parent()
        .map(|p| load_orchestration_at(&p.join("subagent-orchestration.json")))
        .unwrap_or_default();
    let state = read_state_at(state_path)?;
    let overrides = state.get("builtInModelSelectionOverrides").and_then(|v| v.as_object());
    let inherit_set: HashSet<String> = state
        .get("builtInModelInheritParent")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let defs = [
        (
            "general-purpose",
            "Agent serbaguna untuk riset, pencarian kode, dan eksekusi tugas multi-langkah.",
            "All tools",
            "blue",
        ),
        (
            "Explore",
            "Agent baca-saja untuk menelusuri codebase dan pencarian cepat.",
            "7 tools",
            "cyan",
        ),
    ];

    Ok(defs
        .into_iter()
        .map(|(name, desc, tools_label, color)| {
            if let Some(sel) = overrides.and_then(|m| m.get(name)).and_then(|v| v.as_object()) {
                let model_id = sel
                    .get("modelId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("GLM-5.4")
                    .trim()
                    .to_string();
                let reasoning = sel
                    .get("options")
                    .and_then(|o| o.get("reasoningLevel"))
                    .and_then(|v| v.as_str())
                    .map(normalize_reasoning)
                    .unwrap_or_else(|| String::from("max"));
                let summary = format!("{model_id} · {}", display_reasoning(&reasoning));
                BuiltInAgentInfo {
                    name: name.to_string(),
                    description: desc.to_string(),
                    tools_label: tools_label.to_string(),
                    color: color.to_string(),
                    model_mode: model_id,
                    reasoning,
                    summary,
                    auto_count: orch.count_for(name) as i32,
                }
            } else if inherit_set.contains(name) {
                BuiltInAgentInfo {
                    name: name.to_string(),
                    description: desc.to_string(),
                    tools_label: tools_label.to_string(),
                    color: color.to_string(),
                    model_mode: String::from("inherit"),
                    reasoning: String::from("max"),
                    summary: String::from("Follow main model"),
                    auto_count: orch.count_for(name) as i32,
                }
            } else {
                BuiltInAgentInfo {
                    name: name.to_string(),
                    description: desc.to_string(),
                    tools_label: tools_label.to_string(),
                    color: color.to_string(),
                    model_mode: String::from("default"),
                    reasoning: String::from("max"),
                    summary: String::from("Default"),
                    auto_count: orch.count_for(name) as i32,
                }
            }
        })
        .collect())
}

pub fn load_builtin() -> Result<Vec<BuiltInAgentInfo>, String> {
    load_builtin_at(&state_file_path())
}

pub fn set_builtin_model_at(
    state_path: &Path,
    agent_name: &str,
    model_mode: &str,
    reasoning: &str,
) -> Result<String, String> {
    if agent_name != "general-purpose" && agent_name != "Explore" {
        return Err(format!("Built-in subagent tidak dikenal: {agent_name}"));
    }
    let mut state = read_state_at(state_path)?;
    let root = state.as_object_mut().ok_or("agents-state.json bukan objek")?;
    root.insert("builtInModelDefaultsRevision".into(), json!(1));

    let mut inherit: Vec<String> = root
        .get("builtInModelInheritParent")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .filter(|s| s != agent_name)
                .collect()
        })
        .unwrap_or_default();

    let overrides = root
        .entry("builtInModelSelectionOverrides")
        .or_insert_with(|| json!({}));
    if !overrides.is_object() {
        *overrides = json!({});
    }
    let ov_map = overrides.as_object_mut().unwrap();

    let existing_provider = ov_map
        .get(agent_name)
        .and_then(|v| v.get("providerId"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_PROVIDER_ID)
        .to_string();

    let mode = model_mode.trim();
    let msg = match mode {
        "" | "default" | "Default" => {
            ov_map.remove(agent_name);
            format!("{agent_name} diatur ke Default.")
        }
        "inherit" | "follow-main" | "Follow main model" => {
            ov_map.remove(agent_name);
            inherit.push(agent_name.to_string());
            format!("{agent_name} diatur ke Follow main model.")
        }
        model_id => {
            let (provider, mid) = if let Some((p, m)) = model_id.split_once('/') {
                (p.trim().to_string(), m.trim().to_string())
            } else {
                (existing_provider, model_id.to_string())
            };
            let lvl = normalize_reasoning(reasoning);
            let mut entry = Map::new();
            entry.insert("providerId".into(), Value::String(provider));
            entry.insert("modelId".into(), Value::String(mid.clone()));
            entry.insert("options".into(), json!({ "reasoningLevel": lvl }));
            ov_map.insert(agent_name.to_string(), Value::Object(entry));
            format!("{agent_name} diatur ke {mid} ({}).", display_reasoning(&lvl))
        }
    };

    root.insert(
        "builtInModelInheritParent".into(),
        Value::Array(inherit.into_iter().map(Value::String).collect()),
    );
    write_state_at(state_path, &state)?;
    Ok(msg)
}

pub fn set_builtin_model(agent_name: &str, model_mode: &str, reasoning: &str) -> Result<String, String> {
    set_builtin_model_at(&state_file_path(), agent_name, model_mode, reasoning)
}

// ---------------------------------------------------------------------------
// Orkestrasi Auto-Panggil & Jumlah Agent Paralel (AGENTS.md + UserPromptSubmit Hook)
// ---------------------------------------------------------------------------

pub fn load_orchestration_at(path: &Path) -> OrchestrationConfig {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return OrchestrationConfig::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) else {
        return OrchestrationConfig::default();
    };
    let always_call = v.get("alwaysCall").and_then(|x| x.as_bool()).unwrap_or(true);
    let gp = v
        .get("generalPurposeCount")
        .and_then(|x| x.as_u64())
        .map(|n| n.min(MAX_AGENT_COUNT as u64) as u8)
        .unwrap_or(0);
    let ex = v
        .get("exploreCount")
        .and_then(|x| x.as_u64())
        .map(|n| n.min(MAX_AGENT_COUNT as u64) as u8)
        .unwrap_or(0);
    OrchestrationConfig {
        always_call,
        general_purpose_count: gp,
        explore_count: ex,
    }
    .clamp()
}

pub fn load_orchestration() -> OrchestrationConfig {
    load_orchestration_at(&orchestration_file_path())
}

fn write_orchestration_at(path: &Path, cfg: &OrchestrationConfig) -> Result<(), String> {
    let c = cfg.clone().clamp();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Gagal membuat folder {}: {e}", parent.display()))?;
    }
    let val = json!({
        "alwaysCall": c.always_call,
        "generalPurposeCount": c.general_purpose_count,
        "exploreCount": c.explore_count,
    });
    let body = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?;
    let tmp = path.with_file_name("subagent-orchestration.json.zr-tmp");
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| format!("Gagal menulis {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("Gagal menyimpan {}: {e}", path.display()))?;
    Ok(())
}

fn render_agents_md_block(cfg: &OrchestrationConfig) -> String {
    let gp = cfg.general_purpose_count;
    let ex = cfg.explore_count;
    let total = cfg.total_agents();
    let mut lines: Vec<String> = Vec::new();
    lines.push(AGENTS_MD_START.to_string());
    lines.push(String::from("# Auto Parallel Subagents (managed by ZCode Rotator)"));
    lines.push(String::new());
    if cfg.always_call {
        lines.push(format!(
            "Mode: **ALWAYS DELEGATE** — For every user question or engineering task (except trivial one-word greetings), immediately invoke ZCode's `Agent` tool in parallel in your **very first turn** without asking for permission first (target total: **{total} parallel subagents**)."
        ));
    } else {
        lines.push(format!(
            "Mode: **LARGE PROJECT PARALLEL** — Whenever a request involves multiple files, investigation, architecture, refactoring, debugging, or building features, immediately fan out using ZCode's `Agent` tool in parallel in a single turn (target total: **{total} parallel subagents**)."
        ));
    }
    lines.push(String::new());
    lines.push(String::from("## Configured Parallel Agent Counts"));
    if gp > 0 {
        lines.push(format!(
            "- `general-purpose` (`subagent_type: \"general-purpose\"`): launch **{gp}** parallel agent(s) for implementation, code edits, debugging, verification, and multi-step execution."
        ));
    }
    if ex > 0 {
        lines.push(format!(
            "- `Explore` (`subagent_type: \"Explore\"`): launch **{ex}** parallel read-only agent(s) for fast codebase search, file inspection, and answering questions rapidly."
        ));
    }
    lines.push(String::new());
    lines.push(String::from("## Mandatory Execution Rules"));
    lines.push(String::from("1. **Launch in one parallel turn**: emit all planned `Agent` tool calls together in the same turn so they execute concurrently rather than sequentially."));
    if ex > 0 && gp > 0 {
        lines.push(format!(
            "2. **Match agent roles to the request**: for questions, code analysis, or research, immediately launch **{ex}× `Explore`** splitting different files/directories/angles; for coding, debugging, or large projects, immediately launch **{ex}× `Explore`** (for rapid context mapping) and **{gp}× `general-purpose`** (each owning a distinct, non-overlapping set of files or modules)."
        ));
    } else if ex > 0 {
        lines.push(format!(
            "2. **Divide search scope cleanly**: split files, folders, symbols, or question facets across all **{ex}× `Explore`** calls so every agent investigates a non-overlapping slice and reports back fast."
        ));
    } else {
        lines.push(format!(
            "2. **Divide task ownership cleanly**: split the request into **{gp}** independent, non-overlapping work slices (separate modules, files, tests, or analysis angles) and dispatch all **{gp}× `general-purpose`** calls in one turn."
        ));
    }
    lines.push(String::from("3. **Synthesize concisely**: once subagents finish, merge their findings or edits directly into a fast, clear answer or completed implementation."));
    lines.push(AGENTS_MD_END.to_string());
    lines.join("\n")
}

fn sync_agents_md_at(path: &Path, cfg: &OrchestrationConfig) -> Result<(), String> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let existing = existing.trim_start_matches('\u{feff}');

    // Hapus blok lama milik ZCode Rotator sambil mempertahankan 100% isi user lainnya (mis. Anti-slop).
    let cleaned = if let Some(start) = existing.find(AGENTS_MD_START) {
        if let Some(end_rel) = existing[start..].find(AGENTS_MD_END) {
            let after = start + end_rel + AGENTS_MD_END.len();
            let before_part = existing[..start].trim_end();
            let after_part = existing[after..].trim_start();
            match (before_part.is_empty(), after_part.is_empty()) {
                (true, true) => String::new(),
                (true, false) => after_part.to_string(),
                (false, true) => before_part.to_string(),
                (false, false) => format!("{before_part}\n\n{after_part}"),
            }
        } else {
            existing.trim().to_string()
        }
    } else {
        existing.trim().to_string()
    };

    if !cfg.is_active() {
        if path.is_file() {
            let final_text = if cleaned.is_empty() {
                String::new()
            } else {
                format!("{cleaned}\n")
            };
            std::fs::write(path, final_text)
                .map_err(|e| format!("Gagal memperbarui {}: {e}", path.display()))?;
        }
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Gagal membuat folder {}: {e}", parent.display()))?;
    }
    let block = render_agents_md_block(cfg);
    let final_text = if cleaned.is_empty() {
        format!("{block}\n")
    } else {
        format!("{cleaned}\n\n{block}\n")
    };
    std::fs::write(path, final_text)
        .map_err(|e| format!("Gagal menulis {}: {e}", path.display()))?;
    Ok(())
}

fn is_our_hook_item(h: &Value) -> bool {
    if h.get("type").and_then(|v| v.as_str()) != Some("process") {
        return false;
    }
    let Some(args) = h.get("args").and_then(|v| v.as_array()) else {
        return false;
    };
    args.len() >= 2
        && args[0].as_str() == Some("subagents")
        && args[1].as_str() == Some("hook-prompt")
}

fn sync_cli_hook_at(cli_cfg_path: &Path, hook_exe: &Path, cfg: &OrchestrationConfig) -> Result<(), String> {
    let mut root_val = if cli_cfg_path.is_file() {
        let raw = std::fs::read_to_string(cli_cfg_path)
            .map_err(|e| format!("Gagal membaca {}: {e}", cli_cfg_path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}');
        if trimmed.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str::<Value>(trimmed)
                .map_err(|e| format!("config.json ZCode tidak valid: {e}"))?
        }
    } else {
        json!({})
    };
    if !root_val.is_object() {
        root_val = json!({});
    }
    let root = root_val.as_object_mut().unwrap();

    // Bersihkan entri hook lama milik ZCode Rotator dari hooks.events.UserPromptSubmit
    let mut other_events_exist = false;
    if let Some(hooks_obj) = root.get_mut("hooks").and_then(|v| v.as_object_mut()) {
        if let Some(events_obj) = hooks_obj.get_mut("events").and_then(|v| v.as_object_mut()) {
            if let Some(ups) = events_obj.get_mut("UserPromptSubmit").and_then(|v| v.as_array_mut()) {
                for group in ups.iter_mut() {
                    if let Some(arr) = group.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                        arr.retain(|h| !is_our_hook_item(h));
                    }
                }
                ups.retain(|g| {
                    g.get("hooks")
                        .and_then(|v| v.as_array())
                        .map(|a| !a.is_empty())
                        .unwrap_or(false)
                });
                if ups.is_empty() {
                    events_obj.remove("UserPromptSubmit");
                }
            }
            other_events_exist = !events_obj.is_empty();
        }
    }

    if cfg.is_active() {
        let hooks_val = root.entry("hooks").or_insert_with(|| json!({}));
        if !hooks_val.is_object() {
            *hooks_val = json!({});
        }
        let hooks_obj = hooks_val.as_object_mut().unwrap();
        hooks_obj.insert("enabled".into(), Value::Bool(true));
        let events_val = hooks_obj.entry("events").or_insert_with(|| json!({}));
        if !events_val.is_object() {
            *events_val = json!({});
        }
        let events_obj = events_val.as_object_mut().unwrap();
        let ups_val = events_obj.entry("UserPromptSubmit").or_insert_with(|| json!([]));
        if !ups_val.is_array() {
            *ups_val = json!([]);
        }
        ups_val.as_array_mut().unwrap().push(json!({
            "hooks": [
                {
                    "type": "process",
                    "command": hook_exe.to_string_lossy().to_string(),
                    "args": ["subagents", "hook-prompt"],
                    "timeoutMs": 5000
                }
            ]
        }));
    } else if !other_events_exist {
        root.remove("hooks");
    }

    if let Some(parent) = cli_cfg_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Gagal membuat folder {}: {e}", parent.display()))?;
    }
    if cli_cfg_path.is_file() {
        let _ = std::fs::copy(cli_cfg_path, cli_cfg_path.with_file_name("config.json.zr-backup"));
    }
    let body = serde_json::to_string_pretty(&root_val).map_err(|e| e.to_string())?;
    let tmp = cli_cfg_path.with_file_name("config.json.zr-tmp");
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| format!("Gagal menulis {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, cli_cfg_path)
        .map_err(|e| format!("Gagal menyimpan {}: {e}", cli_cfg_path.display()))?;
    Ok(())
}

pub fn save_orchestration_at(
    orch_path: &Path,
    agents_md: &Path,
    cli_cfg: &Path,
    hook_exe: &Path,
    cfg: &OrchestrationConfig,
) -> Result<OrchestrationConfig, String> {
    let clean = cfg.clone().clamp();
    write_orchestration_at(orch_path, &clean)?;
    sync_agents_md_at(agents_md, &clean)?;
    sync_cli_hook_at(cli_cfg, hook_exe, &clean)?;
    Ok(clean)
}

pub fn save_orchestration(cfg: &OrchestrationConfig) -> Result<OrchestrationConfig, String> {
    save_orchestration_at(
        &orchestration_file_path(),
        &agents_md_path(),
        &cli_config_path(),
        &canonical_zr_exe(),
        cfg,
    )
}

pub fn set_agent_count(agent_name: &str, count: i32) -> Result<String, String> {
    let n = count.clamp(0, MAX_AGENT_COUNT as i32) as u8;
    let mut cfg = load_orchestration();
    match agent_name {
        "general-purpose" => cfg.general_purpose_count = n,
        "Explore" => cfg.explore_count = n,
        _ => return Err(format!("Built-in subagent tidak dikenal: {agent_name}")),
    }
    let saved = save_orchestration(&cfg)?;
    if n == 0 {
        if saved.is_active() {
            Ok(format!("{agent_name} dimatikan dari auto-panggil (total aktif: {} agent).", saved.total_agents()))
        } else {
            Ok(String::from("Auto-panggil subagent dimatikan (kembali ke mode bawaan ZCode)."))
        }
    } else {
        Ok(format!(
            "{agent_name} diatur ke {n} agent paralel — tersinkron ke ZCode (total {} agent).",
            saved.total_agents()
        ))
    }
}

pub fn apply_preset(gp_count: i32, ex_count: i32, always_call: bool) -> Result<String, String> {
    let cfg = OrchestrationConfig {
        always_call,
        general_purpose_count: gp_count.clamp(0, MAX_AGENT_COUNT as i32) as u8,
        explore_count: ex_count.clamp(0, MAX_AGENT_COUNT as i32) as u8,
    };
    let saved = save_orchestration(&cfg)?;
    if !saved.is_active() {
        Ok(String::from("Auto-panggil subagent dimatikan (mode bawaan ZCode)."))
    } else {
        Ok(format!(
            "Subagent aktif: {}× general-purpose + {}× Explore (total {} agent paralel) — tersinkron ke ZCode.",
            saved.general_purpose_count,
            saved.explore_count,
            saved.total_agents()
        ))
    }
}

/// Hasilkan payload JSON ketat untuk hook `UserPromptSubmit` ZCode.
pub fn build_hook_prompt_json(cfg: &OrchestrationConfig) -> Option<String> {
    if !cfg.is_active() {
        return None;
    }
    let gp = cfg.general_purpose_count;
    let ex = cfg.explore_count;
    let total = cfg.total_agents();
    let mut spec = Vec::new();
    if gp > 0 {
        spec.push(format!("{gp}x `general-purpose`"));
    }
    if ex > 0 {
        spec.push(format!("{ex}x `Explore`"));
    }
    let spec_s = spec.join(" + ");
    let ctx = if cfg.always_call {
        format!(
            "[ZCode Subagent Auto-Orchestration: ALWAYS ACTIVE] Target parallel subagents: {spec_s} (total {total}). \
             Unless this message is a trivial 1-word greeting, immediately call the `Agent` tool in parallel in this very first turn (no permission needed). \
             Split independent files, modules, search scopes, or subtasks cleanly across the configured number of agents so questions are answered and large projects are completed rapidly. \
             Use `subagent_type: \"Explore\"` for fast parallel reading/research and `subagent_type: \"general-purpose\"` for parallel editing/implementation/multi-step work."
        )
    } else {
        format!(
            "[ZCode Subagent Parallel Orchestration: LARGE PROJECT MODE] Target parallel subagents: {spec_s} (total {total}). \
             For any multi-file, research, debugging, refactoring, or project-scale task, immediately launch all configured parallel `Agent` tool calls in a single turn with non-overlapping scopes/file ownership to maximize speed. \
             Use `subagent_type: \"Explore\"` for parallel exploration and `subagent_type: \"general-purpose\"` for parallel implementation."
        )
    };
    let payload = json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": ctx
        }
    });
    serde_json::to_string(&payload).ok()
}

/// Fast-path eksekusi hook `UserPromptSubmit`: baca konfigurasi lokal, cetak JSON valid, keluar 0.
pub fn run_hook_prompt() {
    let cfg = load_orchestration();
    if let Some(line) = build_hook_prompt_json(&cfg) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

pub fn open_state_folder() {
    let dir = state_file_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(zcode_storage_root);
    let _ = std::fs::create_dir_all(&dir);
    let mut cmd = std::process::Command::new(if cfg!(windows) { "explorer.exe" } else { "xdg-open" });
    cmd.arg(&dir);
    let _ = cmd.spawn();
}

// ---------------------------------------------------------------------------
// Subcommand CLI: `zr subagents`
// ---------------------------------------------------------------------------

pub fn cmd_subagents(rest: &[String]) {
    use crate::logging::outln;
    let sub = rest.first().map(|s| s.as_str()).unwrap_or("");
    if sub == "hook-prompt" {
        run_hook_prompt();
        return;
    }
    if sub == "auto" {
        let gp: i32 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let ex: i32 = rest.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
        let always = !rest.iter().any(|a| a == "--large" || a == "--proyek");
        match apply_preset(gp, ex, always) {
            Ok(msg) => outln(&format!("[ok] {msg}")),
            Err(e) => {
                outln(&format!("[x] {e}"));
                crate::logging::set_exit_code(1);
            }
        }
        return;
    }
    match load_builtin() {
        Ok(list) => {
            let orch = load_orchestration();
            outln(&format!("State     : {}", state_file_path().display()));
            outln(&format!("Orkestrasi: {}", orchestration_file_path().display()));
            outln(&format!("AGENTS.md : {}", agents_md_path().display()));
            outln(&format!("CLI Hook  : {}", cli_config_path().display()));
            outln("\n== Built-in Subagents ==");
            for b in &list {
                let cnt = if b.auto_count > 0 {
                    format!("{} agent", b.auto_count)
                } else {
                    String::from("Off")
                };
                outln(&format!("  {:<18} [{:<9}]  {:<10}  {}", b.name, b.tools_label, cnt, b.summary));
            }
            outln(&format!(
                "\nMode Auto-Panggil: {} (total {} agent paralel)",
                if !orch.is_active() {
                    "Nonaktif (bawaan ZCode)"
                } else if orch.always_call {
                    "Selalu panggil"
                } else {
                    "Proyek besar saja"
                },
                orch.total_agents()
            ));
        }
        Err(e) => {
            outln(&format!("[x] {e}"));
            crate::logging::set_exit_code(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "zr-subagents-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn builtin_override_inherit_dan_preserve_field_lain() {
        let dir = temp_dir("builtin");
        let st = dir.join("agents-state.json");
        std::fs::write(
            &st,
            r#"{"builtInModelDefaultsRevision":1,"disabledAgentIds":["user:user:demo"],"pluginAgentModelSelectionOverrides":{}}"#,
        )
        .unwrap();

        set_builtin_model_at(&st, "general-purpose", "GLM-5.4", "max").unwrap();
        set_builtin_model_at(&st, "Explore", "inherit", "").unwrap();

        let list = load_builtin_at(&st).unwrap();
        assert_eq!(list[0].model_mode, "GLM-5.4");
        assert_eq!(list[0].reasoning, "max");
        assert_eq!(list[1].model_mode, "inherit");

        set_builtin_model_at(&st, "Explore", "GLM-5.3-Flash", "high").unwrap();
        let list2 = load_builtin_at(&st).unwrap();
        assert_eq!(list2[1].model_mode, "GLM-5.3-Flash");
        assert_eq!(list2[1].reasoning, "high");

        set_builtin_model_at(&st, "Explore", "default", "").unwrap();
        let list3 = load_builtin_at(&st).unwrap();
        assert_eq!(list3[1].model_mode, "default");

        // Pastikan disabledAgentIds tetap utuh
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(&st).unwrap()).unwrap();
        assert_eq!(raw["disabledAgentIds"], json!(["user:user:demo"]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn orkestrasi_sinkron_agents_md_dan_hook_tanpa_merusak_config_lain() {
        let dir = temp_dir("orch");
        let orch_path = dir.join("subagent-orchestration.json");
        let agents_md = dir.join("AGENTS.md");
        let cli_cfg = dir.join("config.json");
        let exe = PathBuf::from("C:\\Tools\\zr.exe");

        // Isi awal: Anti-slop di AGENTS.md + MCP server & user hook di config.json
        std::fs::write(&agents_md, "# Anti-slop\nKeep UI clean.\n").unwrap();
        std::fs::write(
            &cli_cfg,
            r#"{"mcp":{"servers":{"rea":{"command":"node","args":["rea.mjs"]}}},"hooks":{"enabled":true,"events":{"Stop":[{"hooks":[{"type":"command","command":"echo ok"}]}]}}}"#,
        )
        .unwrap();

        // 1. Aktifkan 3x general-purpose + 2x Explore (alwaysCall=true)
        let cfg = OrchestrationConfig {
            always_call: true,
            general_purpose_count: 3,
            explore_count: 2,
        };
        save_orchestration_at(&orch_path, &agents_md, &cli_cfg, &exe, &cfg).unwrap();

        let md = std::fs::read_to_string(&agents_md).unwrap();
        assert!(md.contains("# Anti-slop"), "isi user AGENTS.md harus utuh");
        assert!(md.contains(AGENTS_MD_START));
        assert!(md.contains("3** parallel agent"));
        assert!(md.contains("2** parallel read-only agent"));

        let c: Value = serde_json::from_str(&std::fs::read_to_string(&cli_cfg).unwrap()).unwrap();
        assert_eq!(c["mcp"]["servers"]["rea"]["command"], "node");
        assert_eq!(c["hooks"]["enabled"], true);
        assert_eq!(c["hooks"]["events"]["Stop"].as_array().unwrap().len(), 1);
        let ups = c["hooks"]["events"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(ups.len(), 1);
        assert_eq!(ups[0]["hooks"][0]["type"], "process");
        assert_eq!(ups[0]["hooks"][0]["args"], json!(["subagents", "hook-prompt"]));

        // 2. Uji JSON output hook-prompt sesuai skema ketat ZCode
        let payload = build_hook_prompt_json(&cfg).unwrap();
        let pv: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(pv["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        let ctx = pv["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(ctx.contains("3x `general-purpose`"));
        assert!(ctx.contains("2x `Explore`"));

        // 3. Matikan (0 / 0) -> blok & hook kita hilang, Anti-slop + MCP + Stop hook tetap utuh!
        let off = OrchestrationConfig::default();
        save_orchestration_at(&orch_path, &agents_md, &cli_cfg, &exe, &off).unwrap();
        let md_off = std::fs::read_to_string(&agents_md).unwrap();
        assert!(md_off.contains("# Anti-slop"));
        assert!(!md_off.contains(AGENTS_MD_START));

        let c_off: Value = serde_json::from_str(&std::fs::read_to_string(&cli_cfg).unwrap()).unwrap();
        assert_eq!(c_off["mcp"]["servers"]["rea"]["command"], "node");
        assert!(c_off["hooks"]["events"].get("UserPromptSubmit").is_none());
        assert_eq!(c_off["hooks"]["events"]["Stop"].as_array().unwrap().len(), 1);
        assert!(build_hook_prompt_json(&off).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
