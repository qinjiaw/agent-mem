use crate::canonical::{
    atomic_write, load_all_cards, load_all_edges, load_all_handoffs, parse_frontmatter,
    set_card_pinned, update_handoff_status, CardFrontmatter,
};
use crate::config::Config;
use crate::db::MemoryDb;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

static WIKILINK_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[\[([^\]|#]+)").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LintIssue {
    pub severity: String, // error | warn | info
    pub code: String,
    pub target: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LintReport {
    pub health_score: u32,
    pub total_cards: usize,
    pub pinned_cards: usize,
    pub open_handoffs: usize,
    pub issues: Vec<LintIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GcReport {
    pub expired_handoffs: usize,
    pub cooled_pins: usize,
    pub rotated_backups: usize,
    pub rotated_logs: usize,
}

/// Deterministic 0-LLM Karpathy Wiki Lint over canonical/ Vault.
pub fn run_lint(cfg: &Config, write_queue_report: bool) -> Result<LintReport> {
    let cards_dir = Path::new(&cfg.canonical_dir).join("cards");
    let mut issues: Vec<LintIssue> = Vec::new();
    let mut known_ids: HashSet<String> = HashSet::new();
    let mut known_stems: HashSet<String> = HashSet::new();
    let mut title_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut parsed_cards: Vec<(String, CardFrontmatter, String)> = Vec::new();

    // 1. Inspect every .md file under cards/ (including malformed frontmatter!)
    if cards_dir.is_dir() {
        for entry in WalkDir::new(&cards_dir).into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let rel = path
                .strip_prefix(&cfg.canonical_dir)
                .unwrap_or(path)
                .to_string_lossy()
                .to_string();
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                known_stems.insert(stem.to_string());
                known_stems.insert(rel.trim_end_matches(".md").to_string());
            }
            let raw = match fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) => {
                    issues.push(LintIssue {
                        severity: "error".to_string(),
                        code: "UNREADABLE_FILE".to_string(),
                        target: rel,
                        message: format!("cannot read: {}", e),
                    });
                    continue;
                }
            };
            let (fm_s, body) = match parse_frontmatter(&raw) {
                Some(x) => x,
                None => {
                    issues.push(LintIssue {
                        severity: "error".to_string(),
                        code: "MISSING_FRONTMATTER".to_string(),
                        target: rel,
                        message: "card is missing YAML frontmatter".to_string(),
                    });
                    continue;
                }
            };
            let fm: CardFrontmatter = match serde_yaml::from_str(&fm_s) {
                Ok(x) => x,
                Err(e) => {
                    issues.push(LintIssue {
                        severity: "error".to_string(),
                        code: "INVALID_FRONTMATTER".to_string(),
                        target: rel,
                        message: format!("invalid frontmatter schema: {}", e),
                    });
                    continue;
                }
            };

            if !known_ids.insert(fm.memory_id.clone()) {
                issues.push(LintIssue {
                    severity: "error".to_string(),
                    code: "DUPLICATE_MEMORY_ID".to_string(),
                    target: rel.clone(),
                    message: format!("duplicate memory_id '{}'", fm.memory_id),
                });
            }
            if fm.summary.trim().is_empty() {
                issues.push(LintIssue {
                    severity: "warn".to_string(),
                    code: "EMPTY_SUMMARY".to_string(),
                    target: rel.clone(),
                    message: "summary is empty".to_string(),
                });
            } else if fm.summary.chars().count() > cfg.governance.max_summary_chars {
                issues.push(LintIssue {
                    severity: "warn".to_string(),
                    code: "SUMMARY_TOO_LONG".to_string(),
                    target: rel.clone(),
                    message: format!(
                        "summary {} chars > limit {}",
                        fm.summary.chars().count(),
                        cfg.governance.max_summary_chars
                    ),
                });
            }
            if fm.category != "profile" && fm.scope.projects.is_empty() {
                issues.push(LintIssue {
                    severity: "info".to_string(),
                    code: "GLOBAL_NON_PROFILE".to_string(),
                    target: rel.clone(),
                    message: "non-profile card has empty projects (global scope)".to_string(),
                });
            }
            if fm.memory_state == "active" {
                title_map
                    .entry(fm.title.trim().to_lowercase())
                    .or_default()
                    .push(rel.clone());
            }
            parsed_cards.push((rel, fm, body));
        }
    }

    // 2. Check duplicate active titles, broken wikilinks, pin budget, dormancy
    let now = Utc::now();
    let mut pinned_count = 0usize;

    for (title_low, paths) in &title_map {
        if paths.len() > 1 {
            issues.push(LintIssue {
                severity: "warn".to_string(),
                code: "DUPLICATE_TITLE".to_string(),
                target: paths.join(", "),
                message: format!("multiple active cards share title '{}'", title_low),
            });
        }
    }

    for (rel, fm, body) in &parsed_cards {
        if fm.memory_state == "active" && fm.pinned {
            pinned_count += 1;
            if fm.category != "profile" {
                if let Ok(dt) = DateTime::parse_from_rfc3339(&fm.updated_at) {
                    if now.signed_duration_since(dt.with_timezone(&Utc))
                        > Duration::days(cfg.governance.pin_dormancy_days)
                    {
                        issues.push(LintIssue {
                            severity: "warn".to_string(),
                            code: "DORMANT_PIN".to_string(),
                            target: rel.clone(),
                            message: format!(
                                "pinned card untouched for > {} days (run `agent-mem gc`)",
                                cfg.governance.pin_dormancy_days
                            ),
                        });
                    }
                }
            }
        }
        if !fm.superseded_by.is_empty() {
            let target = fm
                .superseded_by
                .trim_matches(|c| c == '[' || c == ']')
                .trim();
            if !known_ids.contains(target) && !known_stems.contains(target) {
                issues.push(LintIssue {
                    severity: "error".to_string(),
                    code: "DANGLING_SUPERSEDED_BY".to_string(),
                    target: rel.clone(),
                    message: format!("superseded_by '{}' does not resolve", fm.superseded_by),
                });
            }
        }
        for cap in WIKILINK_RE.captures_iter(body) {
            let link = cap[1].trim();
            if link.is_empty() || link == "INDEX" || link == "记忆控制台.base" {
                continue;
            }
            let norm = link.trim_end_matches(".md");
            let tail = norm.rsplit('/').next().unwrap_or(norm);
            if !known_stems.contains(norm)
                && !known_stems.contains(tail)
                && !known_ids.contains(tail)
                && !Path::new(&cfg.canonical_dir).join(format!("{}.md", norm)).is_file()
            {
                issues.push(LintIssue {
                    severity: "warn".to_string(),
                    code: "BROKEN_WIKILINK".to_string(),
                    target: rel.clone(),
                    message: format!("broken wikilink [[{}]]", link),
                });
            }
        }
    }

    if pinned_count > cfg.governance.max_pinned_cards {
        issues.push(LintIssue {
            severity: "error".to_string(),
            code: "PIN_BUDGET_EXCEEDED".to_string(),
            target: "INDEX.md".to_string(),
            message: format!(
                "pinned cards {} exceeds hard cap {}",
                pinned_count, cfg.governance.max_pinned_cards
            ),
        });
    }

    // 3. Check edges integrity
    for e in load_all_edges(cfg)? {
        for end in [&e.src_uid, &e.dst_uid] {
            if let Some(cid) = end.strip_prefix("card:") {
                if !known_ids.contains(cid) {
                    issues.push(LintIssue {
                        severity: "warn".to_string(),
                        code: "DANGLING_EDGE".to_string(),
                        target: e.edge_id.clone(),
                        message: format!("edge references missing card '{}'", end),
                    });
                }
            }
        }
    }

    // 4. Check stale open handoffs
    let handoffs = load_all_handoffs(cfg)?;
    let mut open_handoffs = 0usize;
    for h in &handoffs {
        if h.status == "open" || h.status == "claimed" {
            open_handoffs += 1;
            if let Ok(exp) = DateTime::parse_from_rfc3339(&h.expires_at) {
                if now > exp.with_timezone(&Utc) {
                    issues.push(LintIssue {
                        severity: "warn".to_string(),
                        code: "EXPIRED_HANDOFF".to_string(),
                        target: format!("handoffs/{}.md", h.handoff_id),
                        message: format!(
                            "handoff '{}' passed TTL ({}) — run `agent-mem gc`",
                            h.title, h.expires_at
                        ),
                    });
                }
            }
        }
    }

    let errors = issues.iter().filter(|i| i.severity == "error").count() as u32;
    let warns = issues.iter().filter(|i| i.severity == "warn").count() as u32;
    let penalty = (errors * 15 + warns * 4).min(100);
    let report = LintReport {
        health_score: 100 - penalty,
        total_cards: parsed_cards.len(),
        pinned_cards: pinned_count,
        open_handoffs,
        issues,
    };

    if write_queue_report {
        let queue_path = Path::new(&cfg.runtime_dir).join("maintenance-queue.md");
        let mut md = format!(
            "# Agent-Mem 维护待审队列 ({})\n\n- 健康分：**{}/100** | 卡片：{} | Pin：{}/{} | 进行中交接：{}\n\n",
            Utc::now().format("%Y-%m-%d %H:%M UTC"),
            report.health_score,
            report.total_cards,
            report.pinned_cards,
            cfg.governance.max_pinned_cards,
            report.open_handoffs,
        );
        if report.issues.is_empty() {
            md.push_str("无异常项。\n");
        } else {
            for i in report.issues.iter().take(30) {
                md.push_str(&format!(
                    "- **[{} / {}]** `{}` — {}\n",
                    i.severity.to_uppercase(),
                    i.code,
                    i.target,
                    i.message
                ));
            }
        }
        atomic_write(&queue_path, &md)?;
    }

    Ok(report)
}

/// Deterministic 0-LLM Garbage Collection:
/// 1) Auto-expire stale open/claimed handoffs past TTL
/// 2) Cool down dormant pinned non-profile cards (> 30 days untouched)
/// 3) Rotate old daily/weekly backups and oversized daemon log
pub fn run_gc(cfg: &Config) -> Result<GcReport> {
    let mut report = GcReport::default();
    let now = Utc::now();

    // 1. Expire stale handoffs
    for h in load_all_handoffs(cfg)? {
        if h.status == "open" || h.status == "claimed" {
            if let Ok(exp) = DateTime::parse_from_rfc3339(&h.expires_at) {
                if now > exp.with_timezone(&Utc) {
                    if update_handoff_status(cfg, &h.handoff_id, "expired", None)?.is_some() {
                        report.expired_handoffs += 1;
                    }
                }
            }
        }
    }

    // 2. Cool dormant pinned cards (check DB last_accessed_at + card updated_at)
    let db = MemoryDb::open(&cfg.db_path()).ok();
    for (_path, fm, _body) in load_all_cards(cfg)? {
        if fm.memory_state == "active" && fm.pinned && fm.category != "profile" {
            let last_touch_str = db
                .as_ref()
                .and_then(|d| d.get_memory(&format!("card:{}", fm.memory_id)).ok().flatten())
                .map(|m| {
                    if m.last_accessed_at > fm.updated_at {
                        m.last_accessed_at
                    } else {
                        fm.updated_at.clone()
                    }
                })
                .unwrap_or_else(|| fm.updated_at.clone());
            if let Ok(dt) = DateTime::parse_from_rfc3339(&last_touch_str) {
                if now.signed_duration_since(dt.with_timezone(&Utc))
                    > Duration::days(cfg.governance.pin_dormancy_days)
                {
                    if set_card_pinned(cfg, &fm.memory_id, false)?.is_some() {
                        report.cooled_pins += 1;
                    }
                }
            }
        }
    }

    // 3. Rotate backups
    report.rotated_backups += rotate_dir(
        &Path::new(&cfg.backups_dir).join("daily"),
        cfg.backup.daily_retention,
    );
    report.rotated_backups += rotate_dir(
        &Path::new(&cfg.backups_dir).join("weekly"),
        cfg.backup.weekly_retention,
    );

    // 4. Rotate daemon log if > 2 MB
    let log_path = Path::new(&cfg.logs_dir).join("daemon.log");
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() > 2 * 1024 * 1024 {
            let old = Path::new(&cfg.logs_dir).join("daemon.log.1");
            let _ = fs::rename(&log_path, &old);
            report.rotated_logs += 1;
        }
    }

    Ok(report)
}

fn rotate_dir(dir: &Path, keep: usize) -> usize {
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() {
                if let Ok(m) = ent.metadata() {
                    if let Ok(t) = m.modified() {
                        files.push((t, p));
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut removed = 0usize;
    for (_, p) in files.into_iter().skip(keep) {
        if fs::remove_file(p).is_ok() {
            removed += 1;
        }
    }
    removed
}
