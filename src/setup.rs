use crate::canonical::atomic_write;
use crate::config::Config;
use crate::daemon;
use crate::db::MemoryDb;
use crate::lint_gc;
use crate::tantivy_idx::TantivyStore;
use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const LAUNCHAGENT_LABEL: &str = "io.github.agent-mem.daemon";
const RULE_START_MARKER: &str = "<!-- agent-mem:start -->";
const RULE_END_MARKER: &str = "<!-- agent-mem:end -->";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEndpoint {
    pub name: String,
    pub kind: String, // "APP" | "CLI"
    pub installed: bool,
    pub path: String,
    pub config_path: String,
    pub mcp_supported: bool,
    pub mcp_registered: bool,
    pub note: String,
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn mcp_binary_path(cfg: &Config) -> String {
    Path::new(&cfg.root_dir)
        .join("bin/agent-mem")
        .to_string_lossy()
        .to_string()
}

fn backup_file(path: &Path) -> Result<Option<PathBuf>> {
    if !path.is_file() {
        return Ok(None);
    }
    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let bak = PathBuf::from(format!("{}.bak-agent-mem-{}", path.display(), ts));
    fs::copy(path, &bak)?;
    Ok(Some(bak))
}

fn find_cli(cmd: &str) -> Option<String> {
    let candidates = [
        format!("/opt/homebrew/bin/{}", cmd),
        format!("/usr/local/bin/{}", cmd),
        home().join(format!(".local/bin/{}", cmd)).to_string_lossy().to_string(),
        home().join(format!(".gemini/antigravity/bin/{}", cmd)).to_string_lossy().to_string(),
    ];
    for c in candidates {
        if Path::new(&c).is_file() {
            return Some(c);
        }
    }
    Command::new("which")
        .arg(cmd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn find_app(app_name: &str) -> Option<String> {
    for base in [PathBuf::from("/Applications"), home().join("Applications")] {
        let p = base.join(app_name);
        if p.exists() {
            return Some(p.to_string_lossy().to_string());
        }
    }
    None
}

fn config_has_agent_mem(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|s| s.contains("\"agent-mem\"") || s.contains("[mcp_servers.agent-mem]"))
        .unwrap_or(false)
}

pub fn discover_endpoints() -> (Vec<AgentEndpoint>, Vec<AgentEndpoint>) {
    let ag_cfg = home().join(".gemini/config/mcp_config.json");
    let claude_desktop_cfg = home().join("Library/Application Support/Claude/claude_desktop_config.json");
    let claude_cli_cfg = home().join(".claude.json");
    let codex_cfg = home().join(".codex/config.toml");
    let gemini_cli_cfg = home().join(".gemini/settings.json");

    let ag_app_path = find_app("Antigravity.app");
    let claude_app_path = find_app("Claude.app");
    let codex_app_path = find_app("Codex.app");
    let gemini_app_path = find_app("Gemini.app");

    let apps = vec![
        AgentEndpoint {
            name: "Antigravity APP".to_string(),
            kind: "APP".to_string(),
            installed: ag_app_path.is_some(),
            path: ag_app_path.unwrap_or_else(|| "未安装".to_string()),
            config_path: ag_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&ag_cfg),
            note: "与 agy CLI 共用 ~/.gemini/config/mcp_config.json".to_string(),
        },
        AgentEndpoint {
            name: "Claude Desktop APP".to_string(),
            kind: "APP".to_string(),
            installed: claude_app_path.is_some(),
            path: claude_app_path.unwrap_or_else(|| "未安装".to_string()),
            config_path: claude_desktop_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&claude_desktop_cfg),
            note: "独立于 Claude Code CLI，读 claude_desktop_config.json".to_string(),
        },
        AgentEndpoint {
            name: "Codex Desktop APP".to_string(),
            kind: "APP".to_string(),
            installed: codex_app_path.is_some(),
            path: codex_app_path.unwrap_or_else(|| "未检测到独立 .app".to_string()),
            config_path: codex_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&codex_cfg),
            note: "若安装，自动与 codex CLI 共用 ~/.codex/config.toml".to_string(),
        },
        AgentEndpoint {
            name: "Gemini APP".to_string(),
            kind: "APP".to_string(),
            installed: gemini_app_path.is_some(),
            path: gemini_app_path.unwrap_or_else(|| "未安装".to_string()),
            config_path: "-".to_string(),
            mcp_supported: false,
            mcp_registered: false,
            note: "官方消费端桌面应用，不支持本地 stdio MCP".to_string(),
        },
    ];

    let agy_cli = find_cli("agy");
    let codex_cli = find_cli("codex");
    let claude_cli = find_cli("claude");
    let gemini_cli = find_cli("gemini");

    let clis = vec![
        AgentEndpoint {
            name: "Antigravity CLI (agy)".to_string(),
            kind: "CLI".to_string(),
            installed: agy_cli.is_some(),
            path: agy_cli.unwrap_or_else(|| "未安装".to_string()),
            config_path: ag_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&ag_cfg),
            note: "与 Antigravity APP 共用 mcp_config.json".to_string(),
        },
        AgentEndpoint {
            name: "Codex CLI (codex)".to_string(),
            kind: "CLI".to_string(),
            installed: codex_cli.is_some(),
            path: codex_cli.unwrap_or_else(|| "未安装".to_string()),
            config_path: codex_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&codex_cfg),
            note: "通过 ~/.codex/config.toml [mcp_servers.agent-mem] 接入".to_string(),
        },
        AgentEndpoint {
            name: "Claude Code CLI (claude)".to_string(),
            kind: "CLI".to_string(),
            installed: claude_cli.is_some(),
            path: claude_cli.unwrap_or_else(|| "未安装".to_string()),
            config_path: claude_cli_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&claude_cli_cfg),
            note: "通过 ~/.claude.json mcpServers.agent-mem 接入".to_string(),
        },
        AgentEndpoint {
            name: "Gemini CLI (gemini)".to_string(),
            kind: "CLI".to_string(),
            installed: gemini_cli.is_some(),
            path: gemini_cli.unwrap_or_else(|| "未安装".to_string()),
            config_path: gemini_cli_cfg.to_string_lossy().to_string(),
            mcp_supported: true,
            mcp_registered: config_has_agent_mem(&gemini_cli_cfg),
            note: "通过 ~/.gemini/settings.json mcpServers.agent-mem 接入".to_string(),
        },
    ];

    (apps, clis)
}

fn upsert_json_mcp_server(path: &Path, bin: &str, include_type_stdio: bool) -> Result<Option<PathBuf>> {
    if let Some(par) = path.parent() {
        fs::create_dir_all(par)?;
    }
    let bak = backup_file(path)?;
    let mut root: Value = if path.is_file() {
        serde_json::from_str(&fs::read_to_string(path)?)
            .with_context(|| format!("parse {}", path.display()))?
    } else {
        json!({})
    };
    if root.get("mcpServers").and_then(|v| v.as_object()).is_none() {
        root["mcpServers"] = json!({});
    }
    root["mcpServers"]["agent-mem"] = if include_type_stdio {
        json!({ "type": "stdio", "command": bin, "args": ["mcp"] })
    } else {
        json!({ "command": bin, "args": ["mcp"] })
    };
    atomic_write(path, &(serde_json::to_string_pretty(&root)? + "\n"))?;
    Ok(bak)
}

fn remove_json_mcp_server(path: &Path) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let raw = fs::read_to_string(path)?;
    if let Ok(mut root) = serde_json::from_str::<Value>(&raw) {
        if let Some(ms) = root.get_mut("mcpServers").and_then(|v| v.as_object_mut()) {
            if ms.remove("agent-mem").is_some() {
                let _ = backup_file(path)?;
                atomic_write(path, &(serde_json::to_string_pretty(&root)? + "\n"))?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn install_mcp(cfg: &Config, with_rules: bool) -> Result<Vec<String>> {
    let bin = mcp_binary_path(cfg);
    let mut log = Vec::new();

    // 1. Codex CLI & Desktop: ~/.codex/config.toml (lossless comment-preserving via toml_edit)
    let codex_cfg = home().join(".codex/config.toml");
    if codex_cfg.is_file() {
        if let Some(b) = backup_file(&codex_cfg)? {
            log.push(format!("backup: {}", b.display()));
        }
        let raw = fs::read_to_string(&codex_cfg)?;
        let mut doc = raw
            .parse::<toml_edit::DocumentMut>()
            .context("parse ~/.codex/config.toml")?;
        if !doc.contains_key("mcp_servers") {
            doc["mcp_servers"] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        let mut tbl = toml_edit::Table::new();
        tbl["command"] = toml_edit::value(bin.clone());
        let mut arr = toml_edit::Array::new();
        arr.push("mcp");
        tbl["args"] = toml_edit::value(arr);
        doc["mcp_servers"]["agent-mem"] = toml_edit::Item::Table(tbl);
        atomic_write(&codex_cfg, &doc.to_string())?;
        log.push(format!("codex CLI/APP MCP registered: {}", codex_cfg.display()));
    } else {
        log.push("codex config.toml not found (skipped)".to_string());
    }

    // 2. Claude Code CLI: ~/.claude.json
    let claude_cfg = home().join(".claude.json");
    if claude_cfg.is_file() {
        if let Some(b) = upsert_json_mcp_server(&claude_cfg, &bin, true)? {
            log.push(format!("backup: {}", b.display()));
        }
        log.push(format!("claude Code CLI MCP registered: {}", claude_cfg.display()));
    }

    // 3. Claude Desktop APP: ~/Library/Application Support/Claude/claude_desktop_config.json
    let claude_desktop_cfg =
        home().join("Library/Application Support/Claude/claude_desktop_config.json");
    if claude_desktop_cfg.is_file() || find_app("Claude.app").is_some() {
        if let Some(b) = upsert_json_mcp_server(&claude_desktop_cfg, &bin, false)? {
            log.push(format!("backup: {}", b.display()));
        }
        log.push(format!(
            "claude Desktop APP MCP registered: {}",
            claude_desktop_cfg.display()
        ));
    }

    // 4. Antigravity APP + agy CLI: ~/.gemini/config/mcp_config.json
    let ag_cfg = home().join(".gemini/config/mcp_config.json");
    if let Some(b) = upsert_json_mcp_server(&ag_cfg, &bin, false)? {
        log.push(format!("backup: {}", b.display()));
    }
    log.push(format!(
        "antigravity APP + agy CLI MCP registered: {}",
        ag_cfg.display()
    ));

    // 5. Gemini CLI: ~/.gemini/settings.json
    let gemini_cli_cfg = home().join(".gemini/settings.json");
    if gemini_cli_cfg.is_file() || find_cli("gemini").is_some() {
        if let Some(b) = upsert_json_mcp_server(&gemini_cli_cfg, &bin, false)? {
            log.push(format!("backup: {}", b.display()));
        }
        log.push(format!(
            "gemini CLI MCP registered: {}",
            gemini_cli_cfg.display()
        ));
    }

    if with_rules {
        let snippet = format!(
            "\n{}\n## Unified Multi-Agent Memory (`agent-mem` MCP)\n\n- 跨项目或跨工具（Codex / Claude Code / Antigravity / Gemini CLI）继续任务、涉及历史决策或用户提及“之前/上次/换工具交接”时，先调 `agent-mem` 的 `mem_overview` 或 `mem_search`，再按需 `mem_get` 展开详情。\n- 明确需要沉淀跨端长期决策/偏好/避坑时，调 `mem_save`（必须带 `projects` 或 `global_scope=true`，默认 `pinned=false`）。\n- 额度耗尽或需切换另一个 Agent 接力时，调 `mem_handoff(action=\"create\")` 写交接单；接力完成后 `close`。\n{}\n",
            RULE_START_MARKER, RULE_END_MARKER
        );
        for rule_path in [home().join(".codex/AGENTS.md"), home().join(".claude/CLAUDE.md")] {
            if rule_path.is_file() {
                let raw = fs::read_to_string(&rule_path)?;
                if !raw.contains(RULE_START_MARKER) {
                    let _ = backup_file(&rule_path)?;
                    atomic_write(&rule_path, &(raw.trim_end().to_string() + "\n" + &snippet))?;
                    log.push(format!("appended lightweight recall rule: {}", rule_path.display()));
                } else {
                    log.push(format!("recall rule already present: {}", rule_path.display()));
                }
            }
        }
    }

    Ok(log)
}

pub fn uninstall_mcp() -> Result<Vec<String>> {
    let mut log = Vec::new();

    // 1. Codex
    let codex_cfg = home().join(".codex/config.toml");
    if codex_cfg.is_file() {
        let raw = fs::read_to_string(&codex_cfg)?;
        if let Ok(mut doc) = raw.parse::<toml_edit::DocumentMut>() {
            if let Some(tbl) = doc.get_mut("mcp_servers").and_then(|v| v.as_table_mut()) {
                if tbl.remove("agent-mem").is_some() {
                    let _ = backup_file(&codex_cfg)?;
                    atomic_write(&codex_cfg, &doc.to_string())?;
                    log.push("removed agent-mem from ~/.codex/config.toml".to_string());
                }
            }
        }
    }

    // 2..5 JSON configs
    for (label, path) in [
        ("~/.claude.json", home().join(".claude.json")),
        (
            "claude_desktop_config.json",
            home().join("Library/Application Support/Claude/claude_desktop_config.json"),
        ),
        ("~/.gemini/config/mcp_config.json", home().join(".gemini/config/mcp_config.json")),
        ("~/.gemini/settings.json", home().join(".gemini/settings.json")),
    ] {
        if remove_json_mcp_server(&path)? {
            log.push(format!("removed agent-mem from {}", label));
        }
    }

    for rule_path in [home().join(".codex/AGENTS.md"), home().join(".claude/CLAUDE.md")] {
        if rule_path.is_file() {
            let raw = fs::read_to_string(&rule_path)?;
            if let (Some(s), Some(e)) = (raw.find(RULE_START_MARKER), raw.find(RULE_END_MARKER)) {
                let end_idx = e + RULE_END_MARKER.len();
                let cleaned = format!("{}{}", raw[..s].trim_end(), &raw[end_idx..]);
                atomic_write(&rule_path, &(cleaned.trim_end().to_string() + "\n"))?;
                log.push(format!("removed recall rule from {}", rule_path.display()));
            }
        }
    }

    Ok(log)
}

#[cfg(target_os = "macos")]
pub fn install_launchagent(cfg: &Config) -> Result<PathBuf> {
    let plist_dir = home().join("Library/LaunchAgents");
    fs::create_dir_all(&plist_dir)?;
    let plist_path = plist_dir.join(format!("{}.plist", LAUNCHAGENT_LABEL));
    let bin = mcp_binary_path(cfg);
    let log_out = Path::new(&cfg.logs_dir).join("launchd.stdout.log");
    let log_err = Path::new(&cfg.logs_dir).join("launchd.stderr.log");

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>daemon</string>
    <string>run</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ProcessType</key>
  <string>Background</string>
  <key>LowPriorityIO</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{out}</string>
  <key>StandardErrorPath</key>
  <string>{err}</string>
</dict>
</plist>
"#,
        label = LAUNCHAGENT_LABEL,
        bin = bin,
        out = log_out.display(),
        err = log_err.display()
    );
    atomic_write(&plist_path, &plist)?;

    let uid = Command::new("id").arg("-u").output()?;
    let uid_s = String::from_utf8_lossy(&uid.stdout).trim().to_string();
    let domain = format!("gui/{}", uid_s);
    let _ = Command::new("launchctl")
        .args(["bootout", &domain, &plist_path.to_string_lossy()])
        .status();
    let st = Command::new("launchctl")
        .args(["bootstrap", &domain, &plist_path.to_string_lossy()])
        .status()?;
    if !st.success() {
        let _ = Command::new("launchctl")
            .args(["load", "-w", &plist_path.to_string_lossy()])
            .status();
    }
    Ok(plist_path)
}

#[cfg(not(target_os = "macos"))]
pub fn install_launchagent(_cfg: &Config) -> Result<PathBuf> {
    Err(anyhow::anyhow!(
        "LaunchAgent is macOS-only; on Linux use a systemd user service"
    ))
}

#[cfg(target_os = "macos")]
pub fn uninstall_launchagent() -> Result<bool> {
    let plist_path = home()
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", LAUNCHAGENT_LABEL));
    if !plist_path.is_file() {
        return Ok(false);
    }
    let uid = Command::new("id").arg("-u").output()?;
    let uid_s = String::from_utf8_lossy(&uid.stdout).trim().to_string();
    let domain = format!("gui/{}", uid_s);
    let _ = Command::new("launchctl")
        .args(["bootout", &domain, &plist_path.to_string_lossy()])
        .status();
    fs::remove_file(&plist_path)?;
    Ok(true)
}

#[cfg(not(target_os = "macos"))]
pub fn uninstall_launchagent() -> Result<bool> {
    Err(anyhow::anyhow!(
        "LaunchAgent is macOS-only; on Linux use a systemd user service"
    ))
}

pub fn run_doctor(cfg: &Config) -> Result<Value> {
    let db = MemoryDb::open(&cfg.db_path())?;
    let integrity = db.integrity_check()?;
    let stats = db.stats()?;
    let tantivy_docs = TantivyStore::open(&cfg.tantivy_dir())
        .and_then(|t| t.doc_count())
        .unwrap_or(0);
    let lint = lint_gc::run_lint(cfg, false)?;
    let daemon_alive = daemon::is_daemon_alive(cfg);
    let (agent_apps, agent_clis) = discover_endpoints();

    let launchagent = home()
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", LAUNCHAGENT_LABEL))
        .is_file();

    let latest_backup = fs::read_dir(Path::new(&cfg.backups_dir).join("daily"))
        .ok()
        .and_then(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_file())
                .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
                .map(|e| e.path().to_string_lossy().to_string())
        })
        .unwrap_or_else(|| "none".to_string());

    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "canonical_vault_dir": cfg.canonical_dir,
        "sqlite_path": cfg.db_path().to_string_lossy(),
        "sqlite_integrity": integrity,
        "tantivy_docs": tantivy_docs,
        "stats": stats,
        "lint_health_score": lint.health_score,
        "lint_issue_count": lint.issues.len(),
        "daemon_running": daemon_alive,
        "launchagent_installed": launchagent,
        "agent_apps": agent_apps,
        "agent_clis": agent_clis,
        "sources_readable": {
            "antigravity_brain": Path::new(&cfg.sources.antigravity_brain_dir).is_dir(),
            "codex_sessions": Path::new(&cfg.sources.codex_sessions_dir).is_dir(),
            "claude_projects": Path::new(&cfg.sources.claude_projects_dir).is_dir(),
            "claude_mem_db": Path::new(&cfg.sources.claude_mem_db).is_file(),
            "obsidian_antigravity_memory": Path::new(&cfg.sources.antigravity_obsidian_memory_dir).is_dir(),
        },
        "latest_backup": latest_backup,
    }))
}
