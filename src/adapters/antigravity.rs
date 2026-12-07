use crate::adapters::{file_meta_sig, AdapterBatch};
use crate::canonical::{parse_frontmatter, sha256_hex};
use crate::config::{normalize_project, Config};
use crate::db::{MemoryDb, MemoryRecord, SessionRecord, TurnRecord, Watermark};
use crate::redact::{clean_user_text, redact_text, truncate_chars, truncate_single_line};
use chrono::Utc;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

struct ConvSummaryMeta {
    title: String,
    project: String,
    cwd: String,
    is_child: bool,
}

fn load_projects_map(dir: &Path) -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    if !dir.is_dir() {
        return map;
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let id = v
                        .get("id")
                        .and_then(|x| x.as_str())
                        .unwrap_or_else(|| p.file_stem().and_then(|s| s.to_str()).unwrap_or(""))
                        .to_string();
                    let name = v
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    let mut uri = String::new();
                    if let Some(arr) = v
                        .get("projectResources")
                        .and_then(|r| r.get("resources"))
                        .and_then(|r| r.as_array())
                    {
                        for item in arr {
                            if let Some(u) = item.get("folderUri").and_then(|x| x.as_str()) {
                                uri = u.to_string();
                                break;
                            }
                            if let Some(u) = item
                                .get("gitFolder")
                                .and_then(|g| g.get("folderUri"))
                                .and_then(|x| x.as_str())
                            {
                                uri = u.to_string();
                                break;
                            }
                        }
                    }
                    map.insert(id, (name, uri));
                }
            }
        }
    }
    map
}

fn load_summaries_db(
    db_path: &Path,
    projects: &HashMap<String, (String, String)>,
) -> HashMap<String, ConvSummaryMeta> {
    let mut out = HashMap::new();
    if !db_path.is_file() {
        return out;
    }
    let conn = match MemoryDb::open_readonly(db_path) {
        Ok(c) => c,
        Err(_) => return out,
    };
    let mut child_ids: HashSet<String> = HashSet::new();
    if let Ok(mut ps) = conn.prepare("SELECT conversation_id FROM conversation_parents") {
        if let Ok(pr) = ps.query_map([], |r| r.get::<_, String>(0)) {
            for cid in pr.flatten() {
                child_ids.insert(cid);
            }
        }
    }
    let mut stmt = match conn.prepare(
        "SELECT conversation_id, title, workspace_uris, project_id, parent_conversation_id
         FROM conversation_summaries",
    ) {
        Ok(s) => s,
        Err(_) => return out,
    };
    let rows = match stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1).unwrap_or_default(),
            r.get::<_, String>(2).unwrap_or_default(),
            r.get::<_, String>(3).unwrap_or_default(),
            r.get::<_, String>(4).unwrap_or_default(),
        ))
    }) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for row in rows.flatten() {
        let (cid, title, uris, pid, parent_id) = row;
        let is_child = !parent_id.trim().is_empty() || child_ids.contains(&cid);
        let (proj, cwd) = if let Some((pname, puri)) = projects.get(&pid) {
            (normalize_project(pname), puri.clone())
        } else if !uris.is_empty() {
            let first = uris
                .trim_matches(|c| c == '[' || c == ']' || c == '"')
                .split(',')
                .next()
                .unwrap_or("")
                .trim_matches('"');
            (normalize_project(first), first.to_string())
        } else {
            ("workspace".to_string(), String::new())
        };
        out.insert(
            cid,
            ConvSummaryMeta {
                title,
                project: proj,
                cwd,
                is_child,
            },
        );
    }
    out
}

pub fn collect(cfg: &Config, db: &MemoryDb, force: bool) -> AdapterBatch {
    let mut batch = AdapterBatch::default();
    let brain_dir = Path::new(&cfg.sources.antigravity_brain_dir);
    let projects = load_projects_map(Path::new(&cfg.sources.antigravity_projects_dir));
    let summaries = load_summaries_db(Path::new(&cfg.sources.antigravity_summaries_db), &projects);

    // 1. Collect Antigravity conversation transcripts
    if brain_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(brain_dir) {
            for ent in entries.flatten() {
                let conv_dir = ent.path();
                if !conv_dir.is_dir() {
                    continue;
                }
                let cid = match conv_dir.file_name().and_then(|s| s.to_str()) {
                    Some(s) => s.to_string(),
                    None => continue,
                };
                let tpath = conv_dir.join(".system_generated/logs/transcript.jsonl");
                if !tpath.is_file() {
                    continue;
                }
                if let Some(meta) = summaries.get(&cid) {
                    if meta.is_child
                        || cfg.is_excluded_path(&meta.cwd)
                        || cfg.is_excluded_path(&meta.project)
                        || cfg.is_excluded_title(&meta.title)
                    {
                        batch.skipped += 1;
                        continue;
                    }
                }
                let (mtime_ns, fsize, mtime_iso) = match file_meta_sig(&tpath) {
                    Some(x) => x,
                    None => continue,
                };
                let source_key = format!("antigravity:file:{}", tpath.display());
                if !force {
                    if let Ok(Some(wm)) = db.get_watermark(&source_key) {
                        if wm.mtime_ns == mtime_ns && wm.file_size == fsize {
                            batch.skipped += 1;
                            continue;
                        }
                    }
                }

                match parse_transcript(&tpath, &cid, summaries.get(&cid), cfg, &mtime_iso) {
                    Ok(Some((sess, turns))) => {
                        if cfg.is_excluded_title(&sess.title)
                            || sess.touched_files.iter().any(|f| cfg.is_excluded_path(f))
                        {
                            batch.skipped += 1;
                            continue;
                        }
                        let wm = Watermark {
                            source_key,
                            agent: "antigravity".to_string(),
                            source_kind: "transcript".to_string(),
                            mtime_ns,
                            file_size: fsize,
                            cursor_value: sess.content_hash.clone(),
                            last_synced_at: Utc::now().to_rfc3339(),
                        };
                        batch.sessions.push((sess, turns, wm));
                    }
                    Ok(None) => batch.skipped += 1,
                    Err(e) => batch.errors.push(format!("antigravity {}: {}", cid, e)),
                }
            }
        }
    }

    // 2. Read-only import of existing Obsidian antigravity-memory cards (non-destructive coexistence)
    let obs_mem_dir = Path::new(&cfg.sources.antigravity_obsidian_memory_dir);
    if obs_mem_dir.is_dir() {
        for sub in ["profile", "decisions", "projects", "patterns"] {
            let sdir = obs_mem_dir.join(sub);
            if !sdir.is_dir() {
                continue;
            }
            for entry in WalkDir::new(&sdir).into_iter().filter_map(|e| e.ok()) {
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
                let source_key = format!("antigravity:obs-card:{}", path.display());
                if !force {
                    if let Ok(Some(wm)) = db.get_watermark(&source_key) {
                        if wm.mtime_ns == mtime_ns && wm.file_size == fsize {
                            batch.skipped += 1;
                            continue;
                        }
                    }
                }
                if let Ok(raw) = fs::read_to_string(path) {
                    let (title, summary, category, confidence, state, projects_v, tags, body) =
                        parse_obsidian_card_meta(&raw, path, sub);
                    let (clean_body, _) = redact_text(body.trim());
                    let slug = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("card");
                    let uid = format!("ag-mem:{}:{}", sub, slug);
                    let hash = sha256_hex(&clean_body);
                    let rec = MemoryRecord {
                        memory_uid: uid,
                        layer: "L1_imported_memory".to_string(),
                        origin_agent: "antigravity".to_string(),
                        category,
                        scope_user: cfg.user.clone(),
                        scope_projects: projects_v,
                        title,
                        summary,
                        content: clean_body,
                        confidence,
                        memory_state: state,
                        pinned: false,
                        valid_from: String::new(),
                        valid_until: String::new(),
                        superseded_by: String::new(),
                        replaces_external: Vec::new(),
                        tags,
                        session_refs: Vec::new(),
                        source_path: path.to_string_lossy().to_string(),
                        created_at: mtime_iso.clone(),
                        updated_at: mtime_iso,
                        last_accessed_at: Utc::now().to_rfc3339(),
                        content_hash: hash.clone(),
                    };
                    let wm = Watermark {
                        source_key,
                        agent: "antigravity".to_string(),
                        source_kind: "native_memory".to_string(),
                        mtime_ns,
                        file_size: fsize,
                        cursor_value: hash,
                        last_synced_at: Utc::now().to_rfc3339(),
                    };
                    batch.memories.push((rec, wm));
                }
            }
        }
    }

    batch
}

fn parse_transcript(
    path: &Path,
    cid: &str,
    meta: Option<&ConvSummaryMeta>,
    cfg: &Config,
    mtime_iso: &str,
) -> anyhow::Result<Option<(SessionRecord, Vec<TurnRecord>)>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut turns: Vec<TurnRecord> = Vec::new();
    let mut touched_files: Vec<String> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut started_at = String::new();
    let mut updated_at = mtime_iso.to_string();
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
        let stype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let created = obj
            .get("created_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !created.is_empty() {
            if started_at.is_empty() {
                started_at = created.clone();
            }
            updated_at = created.clone();
        }

        if stype == "USER_INPUT" {
            let content = clean_user_text(obj.get("content").and_then(|v| v.as_str()).unwrap_or(""));
            if content.is_empty() {
                continue;
            }
            if first_user.is_empty() {
                first_user = truncate_single_line(&content, 80);
            }
            let clipped = truncate_chars(&content, cfg.governance.max_turn_chars);
            let snippet: String = clipped.chars().take(120).collect();
            hash_buf.push_str(&snippet);
            turns.push(TurnRecord {
                id: 0,
                session_uid: format!("antigravity:{}", cid),
                turn_index: turns.len() as i64,
                role: "user".to_string(),
                content: clipped,
                created_at: created,
            });
        } else if stype == "PLANNER_RESPONSE" {
            if let Some(tcs) = obj.get("tool_calls").and_then(|v| v.as_array()) {
                for tc in tcs {
                    let name = tc
                        .get("name")
                        .or_else(|| tc.get("tool_name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if matches!(name, "write_file" | "edit_file" | "write_to_file") {
                        let args = tc.get("arguments").or_else(|| tc.get("args"));
                        let fp = args
                            .and_then(|a| {
                                a.get("Path")
                                    .or_else(|| a.get("path"))
                                    .or_else(|| a.get("TargetFile"))
                            })
                            .and_then(|v| v.as_str());
                        if let Some(p) = fp {
                            if seen_files.insert(p.to_string()) && touched_files.len() < 30 {
                                touched_files.push(p.to_string());
                            }
                        }
                    }
                }
            }
            let raw_c = obj.get("content").and_then(|v| v.as_str()).unwrap_or("").trim();
            if !raw_c.is_empty() {
                let (clean, _) = redact_text(raw_c);
                let clipped = truncate_chars(&clean, cfg.governance.max_turn_chars);
                let snippet: String = clipped.chars().take(120).collect();
            hash_buf.push_str(&snippet);
                turns.push(TurnRecord {
                    id: 0,
                    session_uid: format!("antigravity:{}", cid),
                    turn_index: turns.len() as i64,
                    role: "assistant".to_string(),
                    content: clipped,
                    created_at: created,
                });
            }
        }
    }

    if turns.is_empty() {
        return Ok(None);
    }

    let title = meta
        .map(|m| m.title.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if !first_user.is_empty() {
                first_user.clone()
            } else {
                cid[..cid.len().min(8)].to_string()
            }
        });
    let project = meta
        .map(|m| m.project.clone())
        .unwrap_or_else(|| "workspace".to_string());
    let cwd = meta.map(|m| m.cwd.clone()).unwrap_or_default();
    if started_at.is_empty() {
        started_at = updated_at.clone();
    }

    let sess = SessionRecord {
        session_uid: format!("antigravity:{}", cid),
        agent: "antigravity".to_string(),
        external_id: cid.to_string(),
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

fn parse_obsidian_card_meta(
    raw: &str,
    path: &Path,
    folder: &str,
) -> (
    String,
    String,
    String,
    String,
    String,
    Vec<String>,
    Vec<String>,
    String,
) {
    let default_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("card")
        .to_string();
    let default_cat = match folder {
        "profile" => "profile",
        "decisions" => "decision",
        "projects" => "project",
        _ => "pattern",
    }
    .to_string();
    if let Some((fm_str, body)) = parse_frontmatter(raw) {
        if let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(&fm_str) {
            let s = |k: &str| {
                v.get(k)
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string()
            };
            let list = |k: &str| -> Vec<String> {
                v.get(k)
                    .and_then(|x| x.as_sequence())
                    .map(|seq| {
                        seq.iter()
                            .filter_map(|i| i.as_str().map(|x| x.to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let title = {
                let t = s("title");
                if t.is_empty() { default_title } else { t }
            };
            let summary = {
                let sm = s("summary");
                if sm.is_empty() {
                    truncate_single_line(&body, 140)
                } else {
                    sm
                }
            };
            let cat = {
                let c = s("category");
                if c.is_empty() { default_cat } else { c }
            };
            let conf = {
                let c = s("confidence");
                if c.is_empty() { "observed".to_string() } else { c }
            };
            let state = {
                let ms = s("memory_state");
                if ms.is_empty() {
                    if s("status") == "archived" {
                        "retired".to_string()
                    } else {
                        "active".to_string()
                    }
                } else {
                    ms
                }
            };
            return (title, summary, cat, conf, state, list("projects"), list("tags"), body);
        }
    }
    (
        default_title,
        truncate_single_line(raw, 140),
        default_cat,
        "observed".to_string(),
        "active".to_string(),
        Vec::new(),
        vec!["obsidian-memory".to_string()],
        raw.to_string(),
    )
}
