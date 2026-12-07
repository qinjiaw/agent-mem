use crate::config::{Config, DATA_FORMAT_VERSION, SCHEMA_VERSION};
use crate::db::{EdgeRecord, HandoffRecord, MemoryRecord};
use crate::redact::{redact_text, truncate_single_line};
use anyhow::{anyhow, Result};
use chrono::{Duration, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

static FM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)\A\u{feff}?---\r?\n(.*?)\r?\n---\r?\n?(.*)\z").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardScope {
    pub user: String,
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardFrontmatter {
    pub schema_version: u32,
    pub memory_id: String,
    pub title: String,
    pub category: String,
    pub scope: CardScope,
    pub origin_agent: String,
    #[serde(default)]
    pub agents_seen: Vec<String>,
    pub confidence: String,
    pub memory_state: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub valid_from: String,
    #[serde(default)]
    pub valid_until: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub superseded_by: String,
    #[serde(default)]
    pub replaces_external: Vec<String>,
    pub summary: String,
    #[serde(default)]
    pub session_refs: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffFrontmatter {
    pub schema_version: u32,
    pub handoff_id: String,
    pub title: String,
    pub project: String,
    pub from_agent: String,
    #[serde(default)]
    pub claimed_by: String,
    pub status: String, // open | claimed | closed | expired
    #[serde(default)]
    pub touched_files: Vec<String>,
    #[serde(default)]
    pub session_ref: String,
    pub created_at: String,
    pub updated_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalManifest {
    pub format_version: String,
    pub schema_version: u32,
    pub created_at: String,
    pub machine: String,
    pub vault_role: String,
}

pub fn sha256_hex(text: &str) -> String {
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    hex::encode(h.finalize())[..16].to_string()
}

pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.chars().count() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("mem-{}", &uuid::Uuid::new_v4().to_string()[..8])
    } else {
        trimmed
    }
}

pub fn atomic_write(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "tmp.{}",
        &uuid::Uuid::new_v4().to_string()[..8]
    ));
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Ensure Obsidian-ready independent vault files exist inside canonical_dir.
pub fn init_canonical_vault(cfg: &Config) -> Result<()> {
    let root = Path::new(&cfg.canonical_dir);
    let manifest_path = root.join("manifest.json");
    if !manifest_path.is_file() {
        let host = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("HOST"))
            .unwrap_or_else(|_| "local-host".to_string());
        let manifest = CanonicalManifest {
            format_version: DATA_FORMAT_VERSION.to_string(),
            schema_version: SCHEMA_VERSION,
            created_at: Utc::now().to_rfc3339(),
            machine: host,
            vault_role: "agent-mem-canonical-source-of-truth".to_string(),
        };
        atomic_write(&manifest_path, &(serde_json::to_string_pretty(&manifest)? + "\n"))?;
    }

    let gitignore = root.join(".gitignore");
    if !gitignore.is_file() {
        atomic_write(
            &gitignore,
            ".DS_Store\n.obsidian/workspace.json\n.obsidian/workspace-mobile.json\n.trash/\n*.tmp.*\n",
        )?;
    }

    let edges_path = root.join("edges.jsonl");
    if !edges_path.is_file() {
        atomic_write(&edges_path, "")?;
    }

    let base_path = root.join("记忆控制台.base");
    if !base_path.is_file() {
        let base_yaml = r#"filters:
  and:
    - file.ext == "md"
    - '!file.name.startsWith("INDEX")'
properties:
  title:
    displayName: 标题
  category:
    displayName: 分类
  memory_state:
    displayName: 状态
  pinned:
    displayName: 常驻Pin
  confidence:
    displayName: 置信度
  origin_agent:
    displayName: 来源端
  updated_at:
    displayName: 更新时间
  summary:
    displayName: 摘要
views:
  - type: table
    name: 活跃长期记忆
    filters:
      and:
        - file.inFolder("cards")
        - memory_state == "active"
    order:
      - pinned
      - category
      - title
      - confidence
      - origin_agent
      - updated_at
      - summary
  - type: table
    name: 进行中跨端交接 (Handoffs)
    filters:
      and:
        - file.inFolder("handoffs")
        - or:
            - status == "open"
            - status == "claimed"
    order:
      - status
      - project
      - from_agent
      - claimed_by
      - title
      - expires_at
  - type: table
    name: 已替代与归档历史
    filters:
      and:
        - file.inFolder("cards")
        - memory_state != "active"
    order:
      - category
      - title
      - memory_state
      - superseded_by
      - updated_at
"#;
        atomic_write(&base_path, base_yaml)?;
    }

    let readme_path = root.join("README.md");
    if !readme_path.is_file() {
        let readme = r#"# Agent-Mem 独立记忆库（Canonical Vault）

本目录是本机多 Agent（Codex / Claude Code / Antigravity）共享记忆系统的**唯一纯文本事实源**，可直接用 **Obsidian** 作为独立 Vault 打开浏览与编辑。

- **主入口**：[[INDEX|INDEX.md]] · [[记忆控制台.base|记忆控制台]]
- **卡片区**：`cards/{profile,decisions,projects,patterns}/`
- **跨端任务交接区**：`handoffs/`（带 `open → claimed → closed/expired` 7天状态机）
- **演化关系边**：`edges.jsonl`（双时态 `supersedes / derived_from / relates_to`）
- **衍生索引与运行态**：全部隔离在 `~/.agent-mem/index/`，绝不混入本 Vault。你在 Obsidian 中的任意编辑都会通过 FSEvents 在 1~2 秒内同步到三端 Agent。
"#;
        atomic_write(&readme_path, readme)?;
    }

    Ok(())
}

pub fn parse_frontmatter(raw: &str) -> Option<(String, String)> {
    let caps = FM_RE.captures(raw)?;
    Some((caps[1].to_string(), caps[2].to_string()))
}

pub fn load_all_cards(cfg: &Config) -> Result<Vec<(PathBuf, CardFrontmatter, String)>> {
    let cards_dir = Path::new(&cfg.canonical_dir).join("cards");
    let mut out = Vec::new();
    if !cards_dir.is_dir() {
        return Ok(out);
    }
    for entry in WalkDir::new(&cards_dir).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let Some((fm_str, body)) = parse_frontmatter(&raw) {
            if let Ok(fm) = serde_yaml::from_str::<CardFrontmatter>(&fm_str) {
                out.push((path.to_path_buf(), fm, body));
            }
        }
    }
    Ok(out)
}

pub fn card_to_memory_record(path: &Path, fm: &CardFrontmatter, body: &str) -> MemoryRecord {
    let full = format!("{}\n{}", fm.title, body);
    MemoryRecord {
        memory_uid: format!("card:{}", fm.memory_id),
        layer: "L2_card".to_string(),
        origin_agent: fm.origin_agent.clone(),
        category: fm.category.clone(),
        scope_user: fm.scope.user.clone(),
        scope_projects: fm.scope.projects.clone(),
        title: fm.title.clone(),
        summary: fm.summary.clone(),
        content: body.trim().to_string(),
        confidence: fm.confidence.clone(),
        memory_state: fm.memory_state.clone(),
        pinned: fm.pinned,
        valid_from: fm.valid_from.clone(),
        valid_until: fm.valid_until.clone(),
        superseded_by: fm.superseded_by.clone(),
        replaces_external: fm.replaces_external.clone(),
        tags: fm.tags.clone(),
        session_refs: fm.session_refs.clone(),
        source_path: path.to_string_lossy().to_string(),
        created_at: fm.created_at.clone(),
        updated_at: fm.updated_at.clone(),
        last_accessed_at: fm.updated_at.clone(),
        content_hash: sha256_hex(&full),
    }
}

pub struct SaveCardInput {
    pub title: String,
    pub category: String,
    pub summary: String,
    pub content: String,
    pub origin_agent: String,
    pub projects: Vec<String>,
    pub global_scope: bool,
    pub confidence: String,
    pub pinned: bool,
    pub session_refs: Vec<String>,
    pub tags: Vec<String>,
    pub supersede_id: Option<String>,
    pub replaces_external: Vec<String>,
}

pub struct SaveCardResult {
    pub memory_record: MemoryRecord,
    pub path: PathBuf,
    pub was_redacted: bool,
    pub edges_added: Vec<EdgeRecord>,
}

/// Write-time schema gate: enforces category, scope attribution, summary length, pin budget, and secret redaction.
pub fn save_card(
    cfg: &Config,
    existing_pinned_count: usize,
    input: SaveCardInput,
) -> Result<SaveCardResult> {
    let valid_cats = ["profile", "decision", "project", "pattern"];
    if !valid_cats.contains(&input.category.as_str()) {
        return Err(anyhow!(
            "invalid category '{}': must be one of profile | decision | project | pattern",
            input.category
        ));
    }
    let valid_conf = ["verified", "observed", "inferred"];
    let confidence = if input.confidence.is_empty() {
        "observed".to_string()
    } else if valid_conf.contains(&input.confidence.as_str()) {
        input.confidence
    } else {
        return Err(anyhow!(
            "invalid confidence '{}': must be verified | observed | inferred",
            input.confidence
        ));
    };

    if input.title.trim().is_empty() {
        return Err(anyhow!("title cannot be empty"));
    }
    if input.summary.trim().is_empty() {
        return Err(anyhow!("summary cannot be empty (<= 80 chars required)"));
    }
    // Scope gate: prevent unscoped noise (learned from co-memory-system 72% unscoped failure!)
    if input.projects.is_empty() && !input.global_scope && input.category != "profile" {
        return Err(anyhow!(
            "scope attribution required: pass at least one project, or explicitly set global_scope=true"
        ));
    }
    // Pin budget gate
    if input.pinned && existing_pinned_count >= cfg.governance.max_pinned_cards {
        return Err(anyhow!(
            "pin budget exceeded ({}/{}): unpin or deprecate an older card before pinning a new one",
            existing_pinned_count,
            cfg.governance.max_pinned_cards
        ));
    }

    let (clean_content, r1) = redact_text(input.content.trim());
    let (clean_summary_raw, r2) = redact_text(input.summary.trim());
    let clean_summary = truncate_single_line(&clean_summary_raw, cfg.governance.max_summary_chars);
    let was_redacted = r1 || r2;

    let folder = match input.category.as_str() {
        "profile" => "profile",
        "decision" => "decisions",
        "project" => "projects",
        "pattern" => "patterns",
        _ => "patterns",
    };

    let slug = slugify(&input.title);
    let memory_id = if slug.starts_with("mem-") {
        slug.clone()
    } else {
        format!("mem-{}-{}", input.category, slug)
    };
    let card_path = Path::new(&cfg.canonical_dir)
        .join("cards")
        .join(folder)
        .join(format!("{}.md", memory_id));

    let now = Utc::now();
    let now_iso = now.to_rfc3339();
    let today = now.format("%Y-%m-%d").to_string();

    let (created_at, valid_from, mut agents_seen) = if card_path.is_file() {
        let raw = fs::read_to_string(&card_path)?;
        if let Some((fm_s, _)) = parse_frontmatter(&raw) {
            if let Ok(old) = serde_yaml::from_str::<CardFrontmatter>(&fm_s) {
                (old.created_at, old.valid_from, old.agents_seen)
            } else {
                (now_iso.clone(), today.clone(), Vec::new())
            }
        } else {
            (now_iso.clone(), today.clone(), Vec::new())
        }
    } else {
        (now_iso.clone(), today.clone(), Vec::new())
    };
    if !agents_seen.contains(&input.origin_agent) {
        agents_seen.push(input.origin_agent.clone());
    }

    let mut tags = input.tags;
    if !tags.iter().any(|t| t == "agent-mem") {
        tags.insert(0, "agent-mem".to_string());
    }

    let fm = CardFrontmatter {
        schema_version: SCHEMA_VERSION,
        memory_id: memory_id.clone(),
        title: input.title.trim().to_string(),
        category: input.category.clone(),
        scope: CardScope {
            user: cfg.user.clone(),
            projects: input.projects,
        },
        origin_agent: input.origin_agent.clone(),
        agents_seen,
        confidence,
        memory_state: "active".to_string(),
        pinned: input.pinned,
        valid_from,
        valid_until: String::new(),
        created_at,
        updated_at: now_iso.clone(),
        superseded_by: String::new(),
        replaces_external: input.replaces_external.clone(),
        summary: clean_summary,
        session_refs: input.session_refs,
        tags,
    };

    let yaml = serde_yaml::to_string(&fm)?;
    let md = format!("---\n{}---\n\n# {}\n\n{}\n", yaml, fm.title, clean_content);
    atomic_write(&card_path, &md)?;

    let mut edges_added = Vec::new();
    let new_uid = format!("card:{}", memory_id);
    if let Some(old_id) = input.supersede_id {
        if !old_id.trim().is_empty() {
            let old_norm = old_id.trim().trim_start_matches("card:").to_string();
            let _ = deprecate_card_file(cfg, &old_norm, "superseded", Some(&memory_id));
            let edge = EdgeRecord {
                edge_id: format!("e_{}", &uuid::Uuid::new_v4().to_string()[..12]),
                src_uid: new_uid.clone(),
                rel_type: "supersedes".to_string(),
                dst_uid: format!("card:{}", old_norm),
                valid_from: now_iso.clone(),
                valid_until: String::new(),
                origin_agent: input.origin_agent.clone(),
                note: format!("superseded by {}", memory_id),
                created_at: now_iso.clone(),
            };
            append_edge(cfg, &edge)?;
            edges_added.push(edge);
        }
    }
    for ext in &input.replaces_external {
        let edge = EdgeRecord {
            edge_id: format!("e_{}", &uuid::Uuid::new_v4().to_string()[..12]),
            src_uid: new_uid.clone(),
            rel_type: "replaces_external".to_string(),
            dst_uid: ext.clone(),
            valid_from: now_iso.clone(),
            valid_until: String::new(),
            origin_agent: input.origin_agent.clone(),
            note: "promoted to canonical card".to_string(),
            created_at: now_iso.clone(),
        };
        append_edge(cfg, &edge)?;
        edges_added.push(edge);
    }

    let rec = card_to_memory_record(&card_path, &fm, &clean_content);
    Ok(SaveCardResult {
        memory_record: rec,
        path: card_path,
        was_redacted,
        edges_added,
    })
}

pub fn deprecate_card_file(
    cfg: &Config,
    memory_id: &str,
    new_state: &str,
    superseded_by: Option<&str>,
) -> Result<Option<(PathBuf, MemoryRecord)>> {
    let target = memory_id.trim().trim_start_matches("card:");
    for (path, mut fm, body) in load_all_cards(cfg)? {
        if fm.memory_id == target {
            fm.memory_state = new_state.to_string();
            fm.pinned = false;
            fm.updated_at = Utc::now().to_rfc3339();
            if fm.valid_until.is_empty() {
                fm.valid_until = Utc::now().format("%Y-%m-%d").to_string();
            }
            if let Some(sb) = superseded_by {
                let clean = sb.trim().trim_start_matches("card:");
                fm.superseded_by = format!("[[{}]]", clean);
            }
            let yaml = serde_yaml::to_string(&fm)?;
            let md = format!("---\n{}---\n{}", yaml, body);
            atomic_write(&path, &md)?;
            let rec = card_to_memory_record(&path, &fm, &body);
            return Ok(Some((path, rec)));
        }
    }
    Ok(None)
}

pub fn set_card_pinned(cfg: &Config, memory_id: &str, pinned: bool) -> Result<Option<MemoryRecord>> {
    let target = memory_id.trim().trim_start_matches("card:");
    for (path, mut fm, body) in load_all_cards(cfg)? {
        if fm.memory_id == target {
            fm.pinned = pinned;
            fm.updated_at = Utc::now().to_rfc3339();
            let yaml = serde_yaml::to_string(&fm)?;
            let md = format!("---\n{}---\n{}", yaml, body);
            atomic_write(&path, &md)?;
            return Ok(Some(card_to_memory_record(&path, &fm, &body)));
        }
    }
    Ok(None)
}

pub fn append_edge(cfg: &Config, edge: &EdgeRecord) -> Result<()> {
    let path = Path::new(&cfg.canonical_dir).join("edges.jsonl");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(f, "{}", serde_json::to_string(edge)?)?;
    Ok(())
}

pub fn load_all_edges(cfg: &Config) -> Result<Vec<EdgeRecord>> {
    let path = Path::new(&cfg.canonical_dir).join("edges.jsonl");
    let mut out = Vec::new();
    if !path.is_file() {
        return Ok(out);
    }
    let raw = fs::read_to_string(&path)?;
    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Ok(edge) = serde_json::from_str::<EdgeRecord>(l) {
            out.push(edge);
        }
    }
    Ok(out)
}

pub struct SaveHandoffInput {
    pub handoff_id: Option<String>,
    pub title: String,
    pub project: String,
    pub from_agent: String,
    pub claimed_by: Option<String>,
    pub status: Option<String>,
    pub goal: String,
    pub done_summary: String,
    pub blockers: String,
    pub next_steps: String,
    pub touched_files: Vec<String>,
    pub session_ref: String,
    pub ttl_days: Option<i64>,
}

pub fn save_handoff(cfg: &Config, input: SaveHandoffInput) -> Result<HandoffRecord> {
    let now = Utc::now();
    let now_iso = now.to_rfc3339();
    let ttl = input.ttl_days.unwrap_or(cfg.governance.handoff_ttl_days).max(1);
    let expires_at = (now + Duration::days(ttl)).to_rfc3339();

    let handoff_id = input.handoff_id.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        let short_slug: String = slugify(&input.title).chars().take(16).collect();
        format!("ho-{}-{}", now.format("%Y%m%d-%H%M"), short_slug)
    });
    let status = input.status.unwrap_or_else(|| "open".to_string());
    if !["open", "claimed", "closed", "expired"].contains(&status.as_str()) {
        return Err(anyhow!("invalid handoff status '{}'", status));
    }

    let path = Path::new(&cfg.canonical_dir)
        .join("handoffs")
        .join(format!("{}.md", handoff_id));

    let created_at = if path.is_file() {
        fs::read_to_string(&path)
            .ok()
            .and_then(|s| parse_frontmatter(&s))
            .and_then(|(fm, _)| serde_yaml::from_str::<HandoffFrontmatter>(&fm).ok())
            .map(|h| h.created_at)
            .unwrap_or_else(|| now_iso.clone())
    } else {
        now_iso.clone()
    };

    let (goal, _) = redact_text(input.goal.trim());
    let (done_summary, _) = redact_text(input.done_summary.trim());
    let (blockers, _) = redact_text(input.blockers.trim());
    let (next_steps, _) = redact_text(input.next_steps.trim());

    let fm = HandoffFrontmatter {
        schema_version: SCHEMA_VERSION,
        handoff_id: handoff_id.clone(),
        title: input.title.trim().to_string(),
        project: if input.project.trim().is_empty() {
            "workspace".to_string()
        } else {
            input.project.trim().to_string()
        },
        from_agent: input.from_agent.clone(),
        claimed_by: input.claimed_by.unwrap_or_default(),
        status: status.clone(),
        touched_files: input.touched_files.clone(),
        session_ref: input.session_ref.clone(),
        created_at: created_at.clone(),
        updated_at: now_iso.clone(),
        expires_at: expires_at.clone(),
    };

    let yaml = serde_yaml::to_string(&fm)?;
    let body = format!(
        "# {}\n\n## Goal\n{}\n\n## Done\n{}\n\n## Blockers\n{}\n\n## Next Steps\n{}\n",
        fm.title, goal, done_summary, blockers, next_steps
    );
    let md = format!("---\n{}---\n\n{}", yaml, body);
    atomic_write(&path, &md)?;

    Ok(HandoffRecord {
        handoff_id,
        title: fm.title,
        project: fm.project,
        from_agent: fm.from_agent,
        claimed_by: fm.claimed_by,
        status,
        goal,
        done_summary,
        blockers,
        next_steps,
        touched_files: fm.touched_files,
        session_ref: fm.session_ref,
        source_path: path.to_string_lossy().to_string(),
        created_at,
        updated_at: now_iso,
        expires_at,
    })
}

pub fn load_all_handoffs(cfg: &Config) -> Result<Vec<HandoffRecord>> {
    let dir = Path::new(&cfg.canonical_dir).join("handoffs");
    let mut out = Vec::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    for entry in WalkDir::new(&dir).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let Some((fm_s, body)) = parse_frontmatter(&raw) {
            if let Ok(fm) = serde_yaml::from_str::<HandoffFrontmatter>(&fm_s) {
                let extract_sec = |heading: &str| -> String {
                    let marker = format!("## {}", heading);
                    if let Some(pos) = body.find(&marker) {
                        let tail = &body[pos + marker.len()..];
                        let end = tail.find("\n## ").unwrap_or(tail.len());
                        tail[..end].trim().to_string()
                    } else {
                        String::new()
                    }
                };
                out.push(HandoffRecord {
                    handoff_id: fm.handoff_id,
                    title: fm.title,
                    project: fm.project,
                    from_agent: fm.from_agent,
                    claimed_by: fm.claimed_by,
                    status: fm.status,
                    goal: extract_sec("Goal"),
                    done_summary: extract_sec("Done"),
                    blockers: extract_sec("Blockers"),
                    next_steps: extract_sec("Next Steps"),
                    touched_files: fm.touched_files,
                    session_ref: fm.session_ref,
                    source_path: path.to_string_lossy().to_string(),
                    created_at: fm.created_at,
                    updated_at: fm.updated_at,
                    expires_at: fm.expires_at,
                });
            }
        }
    }
    Ok(out)
}

pub fn update_handoff_status(
    cfg: &Config,
    handoff_id: &str,
    status: &str,
    claimed_by: Option<&str>,
) -> Result<Option<HandoffRecord>> {
    for h in load_all_handoffs(cfg)? {
        if h.handoff_id == handoff_id {
            let updated = save_handoff(
                cfg,
                SaveHandoffInput {
                    handoff_id: Some(h.handoff_id),
                    title: h.title,
                    project: h.project,
                    from_agent: h.from_agent,
                    claimed_by: claimed_by
                        .map(|s| s.to_string())
                        .or_else(|| if h.claimed_by.is_empty() { None } else { Some(h.claimed_by) }),
                    status: Some(status.to_string()),
                    goal: h.goal,
                    done_summary: h.done_summary,
                    blockers: h.blockers,
                    next_steps: h.next_steps,
                    touched_files: h.touched_files,
                    session_ref: h.session_ref,
                    ttl_days: None,
                },
            )?;
            return Ok(Some(updated));
        }
    }
    Ok(None)
}

/// Rebuild compact Obsidian INDEX.md enforcing hard Pin & char budget caps (<= 3,500 chars).
pub fn rebuild_index_md(
    cfg: &Config,
    cards: &[MemoryRecord],
    open_handoffs: &[HandoffRecord],
) -> Result<String> {
    let active_cards: Vec<&MemoryRecord> = cards
        .iter()
        .filter(|c| c.layer == "L2_card" && c.memory_state == "active")
        .collect();
    let archived_cnt = cards
        .iter()
        .filter(|c| c.layer == "L2_card" && c.memory_state != "active")
        .count();

    let mut pinned: Vec<&MemoryRecord> = active_cards
        .iter()
        .copied()
        .filter(|c| c.pinned || c.category == "profile")
        .collect();
    pinned.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let mut archival: Vec<&MemoryRecord> = active_cards
        .iter()
        .copied()
        .filter(|c| !(c.pinned || c.category == "profile"))
        .collect();
    archival.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let today = Utc::now().format("%Y-%m-%d").to_string();
    let mut md = format!(
        "---\ntitle: Agent-Mem 跨端统一记忆索引\nupdated: {}\ntags: [agent-mem, index]\nstatus: active\n---\n\n# Agent-Mem 跨端统一记忆索引\n\n> 自动生成 Core 轻索引（活跃卡片: {} | 常驻Pin: {}/{} | 归档/替代: {} | 进行中交接: {}）。控制台：[[记忆控制台.base|记忆控制台]]\n\n",
        today,
        active_cards.len(),
        pinned.len(),
        cfg.governance.max_pinned_cards,
        archived_cnt,
        open_handoffs.len(),
    );

    if !open_handoffs.is_empty() {
        md.push_str("## 0. 进行中跨端任务交接 (`handoffs/`, 最多展示 3 条)\n");
        for h in open_handoffs.iter().take(3) {
            let line = format!(
                "- [[handoffs/{}|{}]] `[{} · from:{} · {}]` — {}\n",
                h.handoff_id,
                h.title,
                h.project,
                h.from_agent,
                h.status,
                truncate_single_line(&h.next_steps, 70)
            );
            md.push_str(&line);
        }
        md.push('\n');
    }

    md.push_str("## 1. 常驻核心记忆（Pinned & Profile）\n");
    if pinned.is_empty() {
        md.push_str("- （暂无常驻卡片；通过 `mem_save` 沉淀跨端共识）\n");
    } else {
        for c in pinned.iter().take(cfg.governance.max_pinned_cards) {
            let folder = match c.category.as_str() {
                "profile" => "profile",
                "decision" => "decisions",
                "project" => "projects",
                _ => "patterns",
            };
            let id = c.memory_uid.trim_start_matches("card:");
            let projs = if c.scope_projects.is_empty() {
                "global".to_string()
            } else {
                c.scope_projects.join("/")
            };
            let line = format!(
                "- [[cards/{}/{}|{}]] `[{} · {} · {}]` — {}\n",
                folder,
                id,
                c.title,
                c.category,
                projs,
                c.confidence,
                truncate_single_line(&c.summary, 64)
            );
            if md.chars().count() + line.chars().count() > cfg.governance.max_index_chars - 400 {
                break;
            }
            md.push_str(&line);
        }
    }

    if !archival.is_empty() {
        md.push_str("\n## 2. 近期活跃归档卡片（按需通过 `mem_search` 召回）\n");
        for c in archival.iter().take(12) {
            let folder = match c.category.as_str() {
                "profile" => "profile",
                "decision" => "decisions",
                "project" => "projects",
                _ => "patterns",
            };
            let id = c.memory_uid.trim_start_matches("card:");
            let line = format!(
                "- [[cards/{}/{}|{}]] `[{} · {}]` — {}\n",
                folder,
                id,
                c.title,
                c.category,
                &c.updated_at[..c.updated_at.len().min(10)],
                truncate_single_line(&c.summary, 56)
            );
            if md.chars().count() + line.chars().count() > cfg.governance.max_index_chars {
                md.push_str("- ...（其余活跃卡片请用 `mem_search` 按需检索）\n");
                break;
            }
            md.push_str(&line);
        }
    }

    let index_path = Path::new(&cfg.canonical_dir).join("INDEX.md");
    atomic_write(&index_path, &md)?;
    Ok(md)
}

/// Auto-generate human-readable Obsidian Ledger (`台账总览.md`) listing full system counts,
/// L2 cards, open handoffs, recent cross-agent sessions, and complete CLI/MCP command directory.
pub fn rebuild_ledger_md(
    cfg: &Config,
    stats: &crate::db::DbStats,
    cards: &[MemoryRecord],
    open_handoffs: &[HandoffRecord],
    recent_sessions: &[crate::db::SessionRecord],
) -> Result<()> {
    let now = Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
    let by_agent: Vec<String> = stats
        .sessions_by_agent
        .iter()
        .map(|(a, n)| format!("{}: **{}**", a, n))
        .collect();

    let mut md = format!(
        "---\ntitle: Agent-Mem 全量台账与功能总览\nupdated: {}\ntags: [agent-mem, ledger]\nstatus: active\n---\n\n# Agent-Mem 全量台账与功能总览\n\n> **实时 Web 交互台账**：[http://127.0.0.1:17821](http://127.0.0.1:17821)（终端执行 `agent-mem ui` 可一键打开）  \n> **Obsidian 交互表**：[[记忆控制台.base|记忆控制台]] | **Core 轻索引**：[[INDEX|INDEX.md]]  \n> **更新时间**：{}\n\n## 1. 全库盘点统计\n\n| 指标 | 当前数值 |\n|---|---|\n| 跨端总会话（{}） | **{}** 条（共 **{}** 轮对话） |\n| 统一记忆总条目 | **{}** 条（L2 活跃卡片 **{}** / 常驻 Pin **{}/{}** / 只读导入 **{}**） |\n| 进行中跨端交接 | **{}** 条（累计 {} 条） |\n| 双时态演化关系边 | **{}** 条 |\n",
        Utc::now().format("%Y-%m-%d"),
        now,
        by_agent.join(" · "),
        stats.sessions_total,
        stats.turns_total,
        stats.memories_total,
        stats.memories_l2_active,
        stats.memories_pinned,
        cfg.governance.max_pinned_cards,
        stats.memories_imported,
        stats.handoffs_open,
        stats.handoffs_total,
        stats.edges_total,
    );

    let (apps, clis) = crate::setup::discover_endpoints();
    md.push_str("\n## 2. 本机 Agent APP 与 Agent CLI 适配台账\n\n");
    md.push_str("### 2.1 Agent APP（桌面应用）\n\n| 应用 | 安装状态 | MCP 适配 | 配置文件 | 说明 |\n|---|---|---|---|---|\n");
    for a in &apps {
        let st = if !a.mcp_supported {
            "不支持本地MCP"
        } else if a.mcp_registered {
            "已接入"
        } else {
            "待接入"
        };
        md.push_str(&format!(
            "| {} | {} | **{}** | `{}` | {} |\n",
            a.name,
            if a.installed { "已安装" } else { "未安装" },
            st,
            a.config_path,
            a.note
        ));
    }
    md.push_str("\n### 2.2 Agent CLI（命令行工具）\n\n| CLI 工具 | 安装路径 | MCP 适配 | 配置文件 | 说明 |\n|---|---|---|---|---|\n");
    for c in &clis {
        let st = if c.mcp_registered { "已接入" } else { "待接入" };
        md.push_str(&format!(
            "| {} | `{}` | **{}** | `{}` | {} |\n",
            c.name, c.path, st, c.config_path, c.note
        ));
    }
    md.push_str("\n## 3. 活跃 L2 共识卡片清单\n\n");

    let active_l2: Vec<&MemoryRecord> = cards
        .iter()
        .filter(|c| c.layer == "L2_card" && c.memory_state == "active")
        .collect();
    if active_l2.is_empty() {
        md.push_str("- （暂无活跃 L2 卡片）\n");
    } else {
        md.push_str("| 卡片 | 分类 | 项目 | Pin | 置信度 | 更新时间 | 摘要 |\n|---|---|---|---|---|---|---|\n");
        for c in active_l2 {
            let folder = match c.category.as_str() {
                "profile" => "profile",
                "decision" => "decisions",
                "project" => "projects",
                _ => "patterns",
            };
            let id = c.memory_uid.trim_start_matches("card:");
            let projs = if c.scope_projects.is_empty() {
                "global".to_string()
            } else {
                c.scope_projects.join(", ")
            };
            md.push_str(&format!(
                "| [[cards/{}/{}|{}]] | `{}` | `{}` | {} | `{}` | `{}` | {} |\n",
                folder,
                id,
                c.title,
                c.category,
                projs,
                if c.pinned { "PIN" } else { "-" },
                c.confidence,
                &c.updated_at[..c.updated_at.len().min(10)],
                truncate_single_line(&c.summary, 60)
            ));
        }
    }

    md.push_str("\n## 3. 进行中跨端任务交接（Handoffs）\n\n");
    if open_handoffs.is_empty() {
        md.push_str("- （当前无进行中交接单）\n");
    } else {
        for h in open_handoffs {
            md.push_str(&format!(
                "- [[handoffs/{}|{}]] `[{} · {} · from:{} → {}]` — 下一步：{}\n",
                h.handoff_id,
                h.title,
                h.status,
                h.project,
                h.from_agent,
                if h.claimed_by.is_empty() { "待认领" } else { &h.claimed_by },
                truncate_single_line(&h.next_steps, 80)
            ));
        }
    }

    md.push_str("\n## 4. 最近 20 条跨端会话台账\n\n| 日期 | 端 | 项目 | 标题 | 轮次 | UID |\n|---|---|---|---|---|---|\n");
    for s in recent_sessions.iter().take(20) {
        md.push_str(&format!(
            "| `{}` | `{}` | `{}` | {} | {} | `{}` |\n",
            &s.updated_at[..s.updated_at.len().min(10)],
            s.agent,
            s.project,
            truncate_single_line(&s.title, 48).replace('|', "\\|"),
            s.turn_count,
            s.session_uid
        ));
    }

    md.push_str(
        "\n## 5. 全功能命令与 MCP 工具台账\n\n### MCP 7 工具（Codex / Claude Code / Antigravity 共用）\n- `mem_overview`：读取 Core 轻索引、进行中交接与最近会话\n- `mem_search`：Tantivy 中英双语混合检索（支持按端/层级/项目/双时态过滤）\n- `mem_get`：渐进展开卡片详情、交接单或会话分页轮次\n- `mem_save`：带门禁写入 L2 白盒卡片（强制 Scope、Pin 硬顶 12、自动脱敏）\n- `mem_handoff`：跨工具任务交接（`create` / `claim` / `close`，7 天 TTL）\n- `mem_deprecate`：双时态软归档/替代，永不静默删除\n- `mem_sync`：手动触发立即增量同步\n\n### 终端 CLI 全功能速查\n- `agent-mem ui`：打开本地 Web 交互台账（`http://127.0.0.1:17821`）\n- `agent-mem search / overview / show / save / handoff / deprecate`\n- `agent-mem sync / rebuild / lint --report / gc / doctor`\n- `agent-mem backup / restore / export --format jsonl|markdown|mem0`\n- `agent-mem daemon status|stop|install-launchagent / install-mcp / uninstall-mcp`\n",
    );

    atomic_write(&Path::new(&cfg.canonical_dir).join("台账总览.md"), &md)?;
    Ok(())
}
