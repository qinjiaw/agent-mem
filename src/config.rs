use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const DATA_FORMAT_VERSION: &str = "1.0";
pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_PINNED_CARDS: usize = 12;
pub const MAX_INDEX_CHARS: usize = 3500;
pub const DEFAULT_HANDOFF_TTL_DAYS: i64 = 7;
pub const DEFAULT_PIN_DORMANCY_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingConfig {
    /// "none" | "openai-compat" (Phase 2 pluggable endpoint)
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub dims: usize,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            provider: "none".to_string(),
            base_url: String::new(),
            model: String::new(),
            dims: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupConfig {
    pub daily_retention: usize,
    pub weekly_retention: usize,
    pub include_sessions_by_default: bool,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            daily_retention: 7,
            weekly_retention: 4,
            include_sessions_by_default: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GovernanceConfig {
    pub max_pinned_cards: usize,
    pub max_index_chars: usize,
    pub handoff_ttl_days: i64,
    pub pin_dormancy_days: i64,
    pub max_summary_chars: usize,
    pub max_turn_chars: usize,
}

impl Default for GovernanceConfig {
    fn default() -> Self {
        Self {
            max_pinned_cards: MAX_PINNED_CARDS,
            max_index_chars: MAX_INDEX_CHARS,
            handoff_ttl_days: DEFAULT_HANDOFF_TTL_DAYS,
            pin_dormancy_days: DEFAULT_PIN_DORMANCY_DAYS,
            max_summary_chars: 80,
            max_turn_chars: 16000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourcesConfig {
    pub antigravity_brain_dir: String,
    pub antigravity_projects_dir: String,
    pub antigravity_summaries_db: String,
    pub antigravity_obsidian_memory_dir: String,
    pub codex_sessions_dir: String,
    pub codex_archived_dir: String,
    pub codex_memories_dirs: Vec<String>,
    pub claude_projects_dir: String,
    pub claude_mem_db: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub schema_version: u32,
    pub user: String,
    pub root_dir: String,
    pub canonical_dir: String,
    pub index_dir: String,
    pub backups_dir: String,
    pub runtime_dir: String,
    pub logs_dir: String,
    pub exclude_path_substrings: Vec<String>,
    pub exclude_title_prefixes: Vec<String>,
    pub sources: SourcesConfig,
    pub governance: GovernanceConfig,
    pub embedding: EmbeddingConfig,
    pub backup: BackupConfig,
}

impl Config {
    pub fn default_for_home() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let h = |rel: &str| home.join(rel).to_string_lossy().to_string();
        let root = std::env::var("AGENT_MEM_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join(".agent-mem"));
        let r = |rel: &str| root.join(rel).to_string_lossy().to_string();
        let user = std::env::var("USER").unwrap_or_else(|_| "default".to_string());

        Self {
            schema_version: SCHEMA_VERSION,
            user,
            root_dir: root.to_string_lossy().to_string(),
            canonical_dir: r("canonical"),
            index_dir: r("index"),
            backups_dir: r("backups"),
            runtime_dir: r("runtime"),
            logs_dir: r("logs"),
            exclude_path_substrings: vec![
                "-claude-mem-observer-sessions".to_string(),
                ".claude-mem/observer-sessions".to_string(),
            ],
            exclude_title_prefixes: vec![
                "[Memory Sync]".to_string(),
                "[Memory Review]".to_string(),
            ],
            sources: SourcesConfig {
                antigravity_brain_dir: h(".gemini/antigravity/brain"),
                antigravity_projects_dir: h(".gemini/config/projects"),
                antigravity_summaries_db: h(".gemini/antigravity/conversation_summaries.db"),
                // Optional: legacy Obsidian-based memory folder to import read-only (empty = disabled)
                antigravity_obsidian_memory_dir: String::new(),
                codex_sessions_dir: h(".codex/sessions"),
                codex_archived_dir: h(".codex/archived_sessions"),
                codex_memories_dirs: vec![h(".codex/memories"), h(".codex/memories_v2")],
                claude_projects_dir: h(".claude/projects"),
                claude_mem_db: h(".claude-mem/claude-mem.db"),
            },
            governance: GovernanceConfig::default(),
            embedding: EmbeddingConfig::default(),
            backup: BackupConfig::default(),
        }
    }

    pub fn config_path() -> PathBuf {
        if let Ok(p) = std::env::var("AGENT_MEM_CONFIG") {
            return PathBuf::from(p);
        }
        let root = std::env::var("AGENT_MEM_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".agent-mem")
            });
        root.join("config.json")
    }

    pub fn load_or_init() -> Result<Self> {
        let path = Self::config_path();
        if path.is_file() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("read config {}", path.display()))?;
            let cfg: Config = serde_json::from_str(&raw)
                .with_context(|| format!("parse config {}", path.display()))?;
            cfg.ensure_dirs()?;
            return Ok(cfg);
        }
        let cfg = Self::default_for_home();
        cfg.ensure_dirs()?;
        cfg.save()?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_string_pretty(self)? + "\n";
        fs::write(&tmp, data)?;
        fs::rename(&tmp, &path)?;
        let version_path = Path::new(&self.root_dir).join("VERSION");
        if !version_path.exists() {
            let _ = fs::write(&version_path, format!("{}\n", DATA_FORMAT_VERSION));
        }
        Ok(())
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for d in [
            &self.root_dir,
            &self.canonical_dir,
            &self.index_dir,
            &self.backups_dir,
            &self.runtime_dir,
            &self.logs_dir,
        ] {
            fs::create_dir_all(d)?;
        }
        let c = Path::new(&self.canonical_dir);
        for sub in [
            "cards/profile",
            "cards/decisions",
            "cards/projects",
            "cards/patterns",
            "handoffs",
            "imports",
        ] {
            fs::create_dir_all(c.join(sub))?;
        }
        fs::create_dir_all(Path::new(&self.backups_dir).join("daily"))?;
        fs::create_dir_all(Path::new(&self.backups_dir).join("weekly"))?;
        fs::create_dir_all(self.tantivy_dir())?;
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        Path::new(&self.index_dir).join("mem.db")
    }

    pub fn tantivy_dir(&self) -> PathBuf {
        Path::new(&self.index_dir).join("tantivy")
    }

    pub fn socket_path(&self) -> PathBuf {
        Path::new(&self.runtime_dir).join("agent-memd.sock")
    }

    pub fn pid_path(&self) -> PathBuf {
        Path::new(&self.runtime_dir).join("agent-memd.pid")
    }

    pub fn lock_path(&self) -> PathBuf {
        Path::new(&self.runtime_dir).join("sync.lock")
    }

    pub fn is_excluded_path(&self, path: &str) -> bool {
        let low = path.to_lowercase();
        self.exclude_path_substrings
            .iter()
            .any(|s| !s.is_empty() && low.contains(&s.to_lowercase()))
    }

    pub fn is_excluded_title(&self, title: &str) -> bool {
        let trimmed = title.trim();
        self.exclude_title_prefixes
            .iter()
            .any(|p| !p.is_empty() && trimmed.starts_with(p))
    }
}

/// Normalize heterogeneous workspace paths across agents into a short project name.
///
/// Rules (generic, no user-specific heuristics):
/// - empty input -> `global`
/// - `file://` prefix is stripped
/// - Claude Code encoded folders (`-Users-alice-code-foo`) -> last segment (`foo`)
/// - otherwise the basename of the path (supports both `/` and `\\` separators)
pub fn normalize_project(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches("file://").trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return "global".to_string();
    }
    if trimmed.starts_with('-') && !trimmed.contains('/') && !trimmed.contains('\\') {
        if let Some(last) = trimmed.split('-').filter(|s| !s.is_empty()).last() {
            return last.to_string();
        }
    }
    trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::normalize_project;

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize_project(""), "global");
        assert_eq!(normalize_project("/Users/alice/code/my-app"), "my-app");
        assert_eq!(normalize_project("file:///Users/alice/notes/"), "notes");
        assert_eq!(normalize_project("-Users-alice-code-demo"), "demo");
        assert_eq!(normalize_project("C:\\Users\\bob\\proj"), "proj");
    }
}
