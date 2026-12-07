use crate::adapters::{file_meta_sig, AdapterBatch};
use crate::canonical::{parse_frontmatter, sha256_hex};
use crate::config::{normalize_project, Config};
use crate::db::{MemoryDb, MemoryRecord, SessionRecord, TurnRecord, Watermark};
use crate::redact::{redact_text, truncate_chars, truncate_single_line};
use chrono::Utc;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

pub fn collect(cfg: &Config, db: &MemoryDb, force: bool) -> AdapterBatch {
    let mut batch = AdapterBatch::default();
    let proj_root = Path::new(&cfg.sources.claude_projects_dir);

    // 1. Collect Claude Code JSONL transcripts + per-project native memory/*.md
    if proj_root.is_dir() {
        for entry in WalkDir::new(proj_root).max_depth(3).into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let path_str = path.to_string_lossy();
            if cfg.is_excluded_path(&path_str) {
                batch.skipped += 1;
                continue;
            }

            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if ext == "jsonl" {
                let (mtime_ns, fsize, mtime_iso) = match file_meta_sig(path) {
                    Some(x) => x,
                    None => continue,
                };
                let source_key = format!("claude:file:{}", path.display());
                if !force {
                    if let Ok(Some(wm)) = db.get_watermark(&source_key) {
                        if wm.mtime_ns == mtime_ns && wm.file_size == fsize {
                            batch.skipped += 1;
                            continue;
                        }
                    }
                }
                match parse_claude_jsonl(path, cfg, &mtime_iso) {
                    Ok(Some((sess, turns))) => {
                        if cfg.is_excluded_path(&sess.cwd)
                            || cfg.is_excluded_path(&sess.project)
                            || cfg.is_excluded_title(&sess.title)
                        {
                            batch.skipped += 1;
                            continue;
                        }
                        let wm = Watermark {
                            source_key,
                            agent: "claude".to_string(),
                            source_kind: "transcript".to_string(),
                            mtime_ns,
                            file_size: fsize,
                            cursor_value: sess.content_hash.clone(),
                            last_synced_at: Utc::now().to_rfc3339(),
                        };
                        batch.sessions.push((sess, turns, wm));
                    }
                    Ok(None) => batch.skipped += 1,
                    Err(e) => batch.errors.push(format!("claude {}: {}", path.display(), e)),
                }
            } else if ext == "md" && path_str.contains("/memory/") {
                if path.file_name().and_then(|s| s.to_str()) == Some("MEMORY.md") {
                    continue;
                }
                let (mtime_ns, fsize, mtime_iso) = match file_meta_sig(path) {
                    Some(x) => x,
                    None => continue,
                };
                let source_key = format!("claude:memory:{}", path.display());
                if !force {
                    if let Ok(Some(wm)) = db.get_watermark(&source_key) {
                        if wm.mtime_ns == mtime_ns && wm.file_size == fsize {
                            batch.skipped += 1;
                            continue;
                        }
                    }
                }
                if let Ok(raw) = fs::read_to_string(path) {
                    let rec = parse_claude_native_memory(&raw, path, cfg, &mtime_iso);
                    let wm = Watermark {
                        source_key,
                        agent: "claude".to_string(),
                        source_kind: "native_memory".to_string(),
                        mtime_ns,
                        file_size: fsize,
                        cursor_value: rec.content_hash.clone(),
                        last_synced_at: Utc::now().to_rfc3339(),
                    };
                    batch.memories.push((rec, wm));
                }
            }
        }
    }

    // 2. Read-only incremental import from ~/.claude-mem/claude-mem.db (observations + session_summaries)
    let cm_path = Path::new(&cfg.sources.claude_mem_db);
    if cm_path.is_file() {
        collect_claude_mem_db(cm_path, cfg, db, force, &mut batch);
    }

    batch
}

fn parse_claude_jsonl(
    path: &Path,
    cfg: &Config,
    mtime_iso: &str,
) -> anyhow::Result<Option<(SessionRecord, Vec<TurnRecord>)>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut sid = String::new();
    let mut cwd = String::new();
    let mut custom_title = String::new();
    let mut started_at = String::new();
    let mut updated_at = mtime_iso.to_string();
    let mut turns: Vec<TurnRecord> = Vec::new();
    let mut touched_files: Vec<String> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut first_user = String::new();
    let mut hash_buf = String::new();

    for line in reader.lines() {
        let raw = match line {
            Ok(l) => l,
            Err(_) => continue,
        };
        if raw.trim().is_empty() {
            continue;
        }
        let obj: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let rtype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(s) = obj.get("sessionId").and_then(|v| v.as_str()) {
            if sid.is_empty() {
                sid = s.to_string();
            }
        }
        if let Some(c) = obj.get("cwd").and_then(|v| v.as_str()) {
            if cwd.is_empty() {
                cwd = c.to_string();
            }
        }
        if rtype == "custom-title" {
            if let Some(t) = obj.get("customTitle").and_then(|v| v.as_str()) {
                if !t.trim().is_empty() {
                    custom_title = t.trim().to_string();
                }
            }
            continue;
        }
        let ts = obj
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !ts.is_empty() {
            if started_at.is_empty() {
                started_at = ts.clone();
            }
            updated_at = ts.clone();
        }

        if rtype == "user" {
            if obj.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let content_val = obj.get("message").and_then(|m| m.get("content"));
            let text = match content_val {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(arr)) => {
                    // Only take real user text blocks, skip pure tool_result arrays
                    let mut parts = Vec::new();
                    for item in arr {
                        if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                parts.push(t);
                            }
                        }
                    }
                    parts.join("\n")
                }
                _ => String::new(),
            };
            let trimmed = text.trim();
            if trimmed.is_empty()
                || trimmed.starts_with("<local-command")
                || trimmed.starts_with("<command-name>")
            {
                continue;
            }
            let (clean, _) = redact_text(trimmed);
            if first_user.is_empty() {
                first_user = truncate_single_line(&clean, 80);
            }
            let clipped = truncate_chars(&clean, cfg.governance.max_turn_chars);
            let snippet: String = clipped.chars().take(120).collect();
            hash_buf.push_str(&snippet);
            turns.push(TurnRecord {
                id: 0,
                session_uid: String::new(),
                turn_index: turns.len() as i64,
                role: "user".to_string(),
                content: clipped,
                created_at: ts,
            });
        } else if rtype == "assistant" {
            let content_val = obj.get("message").and_then(|m| m.get("content"));
            let mut text_parts = Vec::new();
            if let Some(Value::Array(arr)) = content_val {
                for item in arr {
                    let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if kind == "text" {
                        if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                            if !t.trim().is_empty() {
                                text_parts.push(t.trim().to_string());
                            }
                        }
                    } else if kind == "tool_use" {
                        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if matches!(name, "Write" | "Edit" | "MultiEdit") {
                            if let Some(fp) = item
                                .get("input")
                                .and_then(|i| i.get("file_path"))
                                .and_then(|v| v.as_str())
                            {
                                if seen_files.insert(fp.to_string()) && touched_files.len() < 30 {
                                    touched_files.push(fp.to_string());
                                }
                            }
                        }
                    }
                }
            }
            let joined = text_parts.join("\n");
            if !joined.is_empty() {
                let (clean, _) = redact_text(&joined);
                let clipped = truncate_chars(&clean, cfg.governance.max_turn_chars);
                let snippet: String = clipped.chars().take(120).collect();
            hash_buf.push_str(&snippet);
                turns.push(TurnRecord {
                    id: 0,
                    session_uid: String::new(),
                    turn_index: turns.len() as i64,
                    role: "assistant".to_string(),
                    content: clipped,
                    created_at: ts,
                });
            }
        }
    }

    if turns.is_empty() {
        return Ok(None);
    }

    if sid.is_empty() {
        sid = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
    }
    let session_uid = format!("claude:{}", sid);
    for t in &mut turns {
        t.session_uid = session_uid.clone();
    }
    let project = if !cwd.is_empty() {
        normalize_project(&cwd)
    } else {
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(normalize_project)
            .unwrap_or_else(|| "workspace".to_string())
    };
    let title = if !custom_title.is_empty() {
        custom_title
    } else if !first_user.is_empty() {
        first_user.clone()
    } else {
        sid[..sid.len().min(12)].to_string()
    };
    if started_at.is_empty() {
        started_at = updated_at.clone();
    }

    let sess = SessionRecord {
        session_uid,
        agent: "claude".to_string(),
        external_id: sid,
        project,
        cwd,
        title,
        summary: first_user,
        source_path: path.to_string_lossy().to_string(),
        started_at,
        updated_at,
        turn_count: turns.len() as i64,
        touched_files,
        is_archived: false,
        content_hash: sha256_hex(&hash_buf),
    };
    Ok(Some((sess, turns)))
}

fn parse_claude_native_memory(
    raw: &str,
    path: &Path,
    cfg: &Config,
    mtime_iso: &str,
) -> MemoryRecord {
    let parent_proj = path
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(normalize_project)
        .unwrap_or_else(|| "workspace".to_string());
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("memory");

    let (title, summary, body, session_refs) = if let Some((fm_s, b)) = parse_frontmatter(raw) {
        if let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(&fm_s) {
            let name = v
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or(stem)
                .to_string();
            let desc = v
                .get("description")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| truncate_single_line(&b, 140));
            let sref = v
                .get("metadata")
                .and_then(|m| m.get("originSessionId"))
                .and_then(|x| x.as_str())
                .map(|id| vec![format!("claude:{}", id)])
                .unwrap_or_default();
            (name, desc, b, sref)
        } else {
            (stem.to_string(), truncate_single_line(raw, 140), raw.to_string(), Vec::new())
        }
    } else {
        (stem.to_string(), truncate_single_line(raw, 140), raw.to_string(), Vec::new())
    };

    let (clean, _) = redact_text(body.trim());
    let hash = sha256_hex(&clean);
    MemoryRecord {
        memory_uid: format!("claude-mem-md:{}:{}", parent_proj, stem),
        layer: "L1_imported_memory".to_string(),
        origin_agent: "claude".to_string(),
        category: "project".to_string(),
        scope_user: cfg.user.clone(),
        scope_projects: vec![parent_proj],
        title,
        summary,
        content: clean,
        confidence: "observed".to_string(),
        memory_state: "active".to_string(),
        pinned: false,
        valid_from: String::new(),
        valid_until: String::new(),
        superseded_by: String::new(),
        replaces_external: Vec::new(),
        tags: vec!["claude-native-memory".to_string()],
        session_refs,
        source_path: path.to_string_lossy().to_string(),
        created_at: mtime_iso.to_string(),
        updated_at: mtime_iso.to_string(),
        last_accessed_at: Utc::now().to_rfc3339(),
        content_hash: hash,
    }
}

fn collect_claude_mem_db(
    cm_path: &Path,
    cfg: &Config,
    db: &MemoryDb,
    force: bool,
    batch: &mut AdapterBatch,
) {
    let ro = match MemoryDb::open_readonly(cm_path) {
        Ok(c) => c,
        Err(e) => {
            batch.errors.push(format!("claude-mem.db open ro: {}", e));
            return;
        }
    };

    // Incremental watermark for observations
    let obs_key = "claude-mem:table:observations".to_string();
    let last_obs_id: i64 = if force {
        0
    } else {
        db.get_watermark(&obs_key)
            .ok()
            .flatten()
            .and_then(|w| w.cursor_value.parse::<i64>().ok())
            .unwrap_or(0)
    };
    let mut max_obs_id = last_obs_id;

    if let Ok(mut stmt) = ro.prepare(
        "SELECT id, memory_session_id, project, type, COALESCE(title,''), COALESCE(subtitle,''),
                COALESCE(narrative,''), COALESCE(facts,''), COALESCE(text,''), created_at
         FROM observations WHERE id > ?1 ORDER BY id ASC",
    ) {
        if let Ok(rows) = stmt.query_map([last_obs_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, String>(4).unwrap_or_default(),
                r.get::<_, String>(5).unwrap_or_default(),
                r.get::<_, String>(6).unwrap_or_default(),
                r.get::<_, String>(7).unwrap_or_default(),
                r.get::<_, String>(8).unwrap_or_default(),
                r.get::<_, String>(9).unwrap_or_default(),
            ))
        }) {
            for r in rows.flatten() {
                let (id, msid, proj_raw, otype, title_raw, subtitle, narrative, facts, text, created_at) = r;
                if id > max_obs_id {
                    max_obs_id = id;
                }
                if cfg.is_excluded_path(&proj_raw) {
                    batch.skipped += 1;
                    continue;
                }
                let body_joined = [subtitle, narrative, facts, text]
                    .into_iter()
                    .filter(|s| !s.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if body_joined.trim().is_empty() {
                    continue;
                }
                let (clean, _) = redact_text(&body_joined);
                let title = if title_raw.trim().is_empty() {
                    truncate_single_line(&clean, 64)
                } else {
                    title_raw.trim().to_string()
                };
                let proj = normalize_project(&proj_raw);
                let hash = sha256_hex(&clean);
                let rec = MemoryRecord {
                    memory_uid: format!("claude-mem:obs:{}", id),
                    layer: "L1_imported_memory".to_string(),
                    origin_agent: "claude".to_string(),
                    category: if otype.is_empty() { "observation".to_string() } else { otype },
                    scope_user: cfg.user.clone(),
                    scope_projects: vec![proj],
                    title: title.clone(),
                    summary: truncate_single_line(&clean, 140),
                    content: truncate_chars(&clean, 8000),
                    confidence: "observed".to_string(),
                    memory_state: "active".to_string(),
                    pinned: false,
                    valid_from: String::new(),
                    valid_until: String::new(),
                    superseded_by: String::new(),
                    replaces_external: Vec::new(),
                    tags: vec!["claude-mem".to_string()],
                    session_refs: if msid.is_empty() {
                        Vec::new()
                    } else {
                        vec![format!("claude:{}", msid)]
                    },
                    source_path: cm_path.to_string_lossy().to_string(),
                    created_at: created_at.clone(),
                    updated_at: created_at,
                    last_accessed_at: Utc::now().to_rfc3339(),
                    content_hash: hash,
                };
                let wm = Watermark {
                    source_key: obs_key.clone(),
                    agent: "claude".to_string(),
                    source_kind: "sqlite_table".to_string(),
                    mtime_ns: 0,
                    file_size: 0,
                    cursor_value: max_obs_id.to_string(),
                    last_synced_at: Utc::now().to_rfc3339(),
                };
                batch.memories.push((rec, wm));
            }
        }
    }

    // Incremental watermark for session_summaries
    let sum_key = "claude-mem:table:session_summaries".to_string();
    let last_sum_id: i64 = if force {
        0
    } else {
        db.get_watermark(&sum_key)
            .ok()
            .flatten()
            .and_then(|w| w.cursor_value.parse::<i64>().ok())
            .unwrap_or(0)
    };
    let mut max_sum_id = last_sum_id;

    if let Ok(mut stmt) = ro.prepare(
        "SELECT id, memory_session_id, project, COALESCE(request,''), COALESCE(investigated,''),
                COALESCE(learned,''), COALESCE(completed,''), COALESCE(next_steps,''), created_at
         FROM session_summaries WHERE id > ?1 ORDER BY id ASC",
    ) {
        if let Ok(rows) = stmt.query_map([last_sum_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, String>(4).unwrap_or_default(),
                r.get::<_, String>(5).unwrap_or_default(),
                r.get::<_, String>(6).unwrap_or_default(),
                r.get::<_, String>(7).unwrap_or_default(),
                r.get::<_, String>(8).unwrap_or_default(),
            ))
        }) {
            for r in rows.flatten() {
                let (id, msid, proj_raw, req, inv, learned, completed, next_steps, created_at) = r;
                if id > max_sum_id {
                    max_sum_id = id;
                }
                if cfg.is_excluded_path(&proj_raw) {
                    batch.skipped += 1;
                    continue;
                }
                let body_joined = format!(
                    "Request: {}\nInvestigated: {}\nLearned: {}\nCompleted: {}\nNext: {}",
                    req, inv, learned, completed, next_steps
                );
                let (clean, _) = redact_text(&body_joined);
                let title = if !req.trim().is_empty() {
                    truncate_single_line(&req, 72)
                } else {
                    format!("Claude Session Summary #{}", id)
                };
                let proj = normalize_project(&proj_raw);
                let hash = sha256_hex(&clean);
                let rec = MemoryRecord {
                    memory_uid: format!("claude-mem:sum:{}", id),
                    layer: "L1_session_summary".to_string(),
                    origin_agent: "claude".to_string(),
                    category: "summary".to_string(),
                    scope_user: cfg.user.clone(),
                    scope_projects: vec![proj],
                    title: title.clone(),
                    summary: truncate_single_line(&completed, 140),
                    content: truncate_chars(&clean, 8000),
                    confidence: "observed".to_string(),
                    memory_state: "active".to_string(),
                    pinned: false,
                    valid_from: String::new(),
                    valid_until: String::new(),
                    superseded_by: String::new(),
                    replaces_external: Vec::new(),
                    tags: vec!["claude-mem-summary".to_string()],
                    session_refs: if msid.is_empty() {
                        Vec::new()
                    } else {
                        vec![format!("claude:{}", msid)]
                    },
                    source_path: cm_path.to_string_lossy().to_string(),
                    created_at: created_at.clone(),
                    updated_at: created_at,
                    last_accessed_at: Utc::now().to_rfc3339(),
                    content_hash: hash,
                };
                let wm = Watermark {
                    source_key: sum_key.clone(),
                    agent: "claude".to_string(),
                    source_kind: "sqlite_table".to_string(),
                    mtime_ns: 0,
                    file_size: 0,
                    cursor_value: max_sum_id.to_string(),
                    last_synced_at: Utc::now().to_rfc3339(),
                };
                batch.memories.push((rec, wm));
            }
        }
    };
}
