use crate::adapters::{file_meta_sig, AdapterBatch};
use crate::canonical::sha256_hex;
use crate::config::{normalize_project, Config};
use crate::db::{MemoryDb, MemoryRecord, SessionRecord, TurnRecord, Watermark};
use crate::redact::{redact_text, truncate_chars, truncate_single_line};
use chrono::Utc;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use walkdir::WalkDir;

pub fn collect(cfg: &Config, db: &MemoryDb, force: bool) -> AdapterBatch {
    let mut batch = AdapterBatch::default();

    // 1. Collect Codex active & archived rollout logs (.jsonl and .jsonl.zst natively!)
    for dir_str in [&cfg.sources.codex_sessions_dir, &cfg.sources.codex_archived_dir] {
        let dir = Path::new(dir_str);
        if !dir.is_dir() {
            continue;
        }
        for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let is_zst = fname.ends_with(".jsonl.zst");
            let is_jsonl = fname.ends_with(".jsonl");
            if !is_zst && !is_jsonl {
                continue;
            }

            let (mtime_ns, fsize, mtime_iso) = match file_meta_sig(path) {
                Some(x) => x,
                None => continue,
            };
            let source_key = format!("codex:file:{}", path.display());
            if !force {
                if let Ok(Some(wm)) = db.get_watermark(&source_key) {
                    if wm.mtime_ns == mtime_ns && wm.file_size == fsize {
                        batch.skipped += 1;
                        continue;
                    }
                }
            }

            match parse_codex_rollout(path, is_zst, cfg, &mtime_iso) {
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
                        agent: "codex".to_string(),
                        source_kind: "transcript".to_string(),
                        mtime_ns,
                        file_size: fsize,
                        cursor_value: sess.content_hash.clone(),
                        last_synced_at: Utc::now().to_rfc3339(),
                    };
                    batch.sessions.push((sess, turns, wm));
                }
                Ok(None) => batch.skipped += 1,
                Err(e) => batch.errors.push(format!("codex {}: {}", fname, e)),
            }
        }
    }

    // 2. Read-only import of Codex native rollout_summaries & memory summaries
    for mem_root_str in &cfg.sources.codex_memories_dirs {
        let mem_root = Path::new(mem_root_str);
        if !mem_root.is_dir() {
            continue;
        }
        let summaries_dir = mem_root.join("rollout_summaries");
        if summaries_dir.is_dir() {
            for entry in WalkDir::new(&summaries_dir).into_iter().filter_map(|e| e.ok()) {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let (mtime_ns, fsize, mtime_iso) = match file_meta_sig(path) {
                    Some(x) => x,
                    None => continue,
                };
                let source_key = format!("codex:summary:{}", path.display());
                if !force {
                    if let Ok(Some(wm)) = db.get_watermark(&source_key) {
                        if wm.mtime_ns == mtime_ns && wm.file_size == fsize {
                            batch.skipped += 1;
                            continue;
                        }
                    }
                }
                if let Ok(raw) = fs::read_to_string(path) {
                    if let Some(rec) = parse_codex_summary(&raw, path, cfg, &mtime_iso) {
                        let wm = Watermark {
                            source_key,
                            agent: "codex".to_string(),
                            source_kind: "native_memory".to_string(),
                            mtime_ns,
                            file_size: fsize,
                            cursor_value: rec.content_hash.clone(),
                            last_synced_at: Utc::now().to_rfc3339(),
                        };
                        batch.memories.push((rec, wm));
                    } else {
                        batch.skipped += 1;
                    }
                }
            }
        }
    }

    batch
}

fn parse_codex_rollout(
    path: &Path,
    is_zst: bool,
    cfg: &Config,
    mtime_iso: &str,
) -> anyhow::Result<Option<(SessionRecord, Vec<TurnRecord>)>> {
    let file = File::open(path)?;
    let reader: Box<dyn Read> = if is_zst {
        Box::new(zstd::stream::read::Decoder::new(file)?)
    } else {
        Box::new(file)
    };
    let buf = BufReader::new(reader);

    let mut thread_id = String::new();
    let mut cwd = String::new();
    let mut started_at = String::new();
    let mut updated_at = mtime_iso.to_string();
    let mut turns: Vec<TurnRecord> = Vec::new();
    let mut first_user = String::new();
    let mut hash_buf = String::new();

    for line in buf.lines() {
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

        let rtype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = obj.get("payload");

        if rtype == "session_meta" {
            if let Some(p) = payload {
                if let Some(id) = p.get("id").and_then(|v| v.as_str()) {
                    thread_id = id.to_string();
                }
                if let Some(c) = p.get("cwd").and_then(|v| v.as_str()) {
                    cwd = c.to_string();
                }
                if let Some(t) = p.get("timestamp").and_then(|v| v.as_str()) {
                    started_at = t.to_string();
                }
            }
            continue;
        }

        if rtype == "turn_context" && cwd.is_empty() {
            if let Some(c) = payload.and_then(|p| p.get("cwd")).and_then(|v| v.as_str()) {
                cwd = c.to_string();
            }
            continue;
        }

        if rtype == "response_item" {
            let p = match payload {
                Some(v) => v,
                None => continue,
            };
            if p.get("type").and_then(|v| v.as_str()) != Some("message") {
                continue;
            }
            let role = p.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role != "user" && role != "assistant" {
                continue;
            }
            let text = extract_codex_message_text(p.get("content"));
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Filter out Codex system/AGENTS injections masquerading as role=user
            if role == "user"
                && (trimmed.starts_with("# AGENTS.md")
                    || trimmed.starts_with("<environment_context")
                    || trimmed.starts_with("<INSTRUCTIONS>")
                    || trimmed.starts_with("<app-context>")
                    || trimmed.starts_with("<permissions instructions>")
                    || trimmed.starts_with("<recommended_plugins")
                    || trimmed.starts_with("<user_instructions")
                    || trimmed.starts_with("<skill>"))
            {
                continue;
            }

            let (clean, _) = redact_text(trimmed);
            if role == "user" && first_user.is_empty() {
                first_user = truncate_single_line(&clean, 80);
            }
            let clipped = truncate_chars(&clean, cfg.governance.max_turn_chars);
            let snippet: String = clipped.chars().take(120).collect();
            hash_buf.push_str(&snippet);
            turns.push(TurnRecord {
                id: 0,
                session_uid: String::new(),
                turn_index: turns.len() as i64,
                role: role.to_string(),
                content: clipped,
                created_at: ts,
            });
        }
    }

    if turns.is_empty() {
        return Ok(None);
    }

    if thread_id.is_empty() {
        thread_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .trim_end_matches(".jsonl")
            .to_string();
    }
    let session_uid = format!("codex:{}", thread_id);
    for t in &mut turns {
        t.session_uid = session_uid.clone();
    }
    let project = normalize_project(&cwd);
    let title = if !first_user.is_empty() {
        first_user.clone()
    } else {
        thread_id[..thread_id.len().min(12)].to_string()
    };
    if started_at.is_empty() {
        started_at = updated_at.clone();
    }

    let sess = SessionRecord {
        session_uid,
        agent: "codex".to_string(),
        external_id: thread_id,
        project,
        cwd,
        title,
        summary: first_user,
        source_path: path.to_string_lossy().to_string(),
        started_at,
        updated_at,
        turn_count: turns.len() as i64,
        touched_files: Vec::new(),
        is_archived: path.to_string_lossy().contains("archived_sessions"),
        content_hash: sha256_hex(&hash_buf),
    };
    Ok(Some((sess, turns)))
}

fn extract_codex_message_text(content: Option<&Value>) -> String {
    let mut parts = Vec::new();
    match content {
        Some(Value::String(s)) => parts.push(s.as_str()),
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    parts.push(t);
                }
            }
        }
        _ => {}
    }
    parts.join("\n")
}

fn parse_codex_summary(
    raw: &str,
    path: &Path,
    cfg: &Config,
    mtime_iso: &str,
) -> Option<MemoryRecord> {
    let mut thread_id = String::new();
    let mut cwd = String::new();
    let mut updated_at = mtime_iso.to_string();
    let mut title = String::new();

    for line in raw.lines().take(60) {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("thread_id:") {
            thread_id = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("cwd:") {
            cwd = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("updated_at:") {
            updated_at = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("# ") {
            if title.is_empty() {
                title = v.trim().to_string();
            }
        }
    }
    if cfg.is_excluded_path(&cwd) {
        return None;
    }
    let slug = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("summary");
    if title.is_empty() {
        title = slug.to_string();
    }
    let (clean, _) = redact_text(raw.trim());
    let hash = sha256_hex(&clean);
    let proj = normalize_project(&cwd);
    let session_refs = if thread_id.is_empty() {
        Vec::new()
    } else {
        vec![format!("codex:{}", thread_id)]
    };

    Some(MemoryRecord {
        memory_uid: format!("codex-mem:{}", slug),
        layer: "L1_session_summary".to_string(),
        origin_agent: "codex".to_string(),
        category: "summary".to_string(),
        scope_user: cfg.user.clone(),
        scope_projects: vec![proj],
        title: title.clone(),
        summary: truncate_single_line(&title, 120),
        content: truncate_chars(&clean, 12000),
        confidence: "observed".to_string(),
        memory_state: "active".to_string(),
        pinned: false,
        valid_from: String::new(),
        valid_until: String::new(),
        superseded_by: String::new(),
        replaces_external: Vec::new(),
        tags: vec!["codex-rollout-summary".to_string()],
        session_refs,
        source_path: path.to_string_lossy().to_string(),
        created_at: updated_at.clone(),
        updated_at,
        last_accessed_at: Utc::now().to_rfc3339(),
        content_hash: hash,
    })
}
