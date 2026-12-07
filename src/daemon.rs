use crate::backup;
use crate::canonical::{
    deprecate_card_file, init_canonical_vault, rebuild_index_md, save_card, save_handoff,
    update_handoff_status, SaveCardInput, SaveHandoffInput,
};
use crate::config::Config;
use crate::db::MemoryDb;
use crate::lint_gc;
use crate::search::{build_overview, execute_search, get_detail, SearchQuery};
use crate::sync;
use crate::tantivy_idx::TantivyStore;
use anyhow::{anyhow, Result};
use chrono::Utc;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonRequest {
    pub op: String,
    pub params: Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: bool,
    pub result: Value,
    pub error: Option<String>,
}

fn log_daemon(cfg: &Config, msg: &str) {
    let p = Path::new(&cfg.logs_dir).join("daemon.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "[{}] {}", Utc::now().to_rfc3339(), msg);
    }
}

pub fn is_daemon_alive(cfg: &Config) -> bool {
    let sock = cfg.socket_path();
    if !sock.exists() {
        return false;
    }
    try_uds_call(cfg, "ping", json!({})).is_ok()
}

pub fn try_uds_call(cfg: &Config, op: &str, params: Value) -> Result<Value> {
    let mut stream = UnixStream::connect(cfg.socket_path())?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let req = DaemonRequest {
        op: op.to_string(),
        params,
    };
    let line = serde_json::to_string(&req)? + "\n";
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line)?;
    let resp: DaemonResponse = serde_json::from_str(&resp_line)?;
    if resp.ok {
        Ok(resp.result)
    } else {
        Err(anyhow!(resp.error.unwrap_or_else(|| "daemon error".to_string())))
    }
}

/// Dispatch an operation either directly (in-process) or inside the daemon.
pub fn dispatch_op(cfg: &Config, op: &str, params: &Value) -> Result<Value> {
    match op {
        "ping" => Ok(json!({ "status": "ok", "ts": Utc::now().to_rfc3339() })),
        "overview" => {
            let project = params.get("project").and_then(|v| v.as_str());
            let recent_limit = params
                .get("recent_limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(8) as usize;
            let ov = build_overview(cfg, project, recent_limit)?;
            Ok(serde_json::to_value(ov)?)
        }
        "search" => {
            let q = SearchQuery {
                query: params
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                agent: params
                    .get("agent")
                    .and_then(|v| v.as_str())
                    .unwrap_or("all")
                    .to_string(),
                layer: params
                    .get("layer")
                    .and_then(|v| v.as_str())
                    .unwrap_or("all")
                    .to_string(),
                project: params
                    .get("project")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                since: params
                    .get("since")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                as_of: params
                    .get("as_of")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                include_superseded: params
                    .get("include_superseded")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                limit: params.get("limit").and_then(|v| v.as_u64()).unwrap_or(8) as usize,
            };
            let res = execute_search(cfg, &q)?;
            Ok(serde_json::to_value(res)?)
        }
        "get" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing required param 'id'"))?;
            let turn_start = params
                .get("turn_start")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let turn_limit = params
                .get("turn_limit")
                .and_then(|v| v.as_i64())
                .unwrap_or(10);
            let max_chars = params
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(8000) as usize;
            let det = get_detail(cfg, id, turn_start, turn_limit, max_chars)?;
            Ok(serde_json::to_value(det)?)
        }
        "save" => {
            let db = MemoryDb::open(&cfg.db_path())?;
            let stats = db.stats()?;
            let str_arr = |k: &str| -> Vec<String> {
                params
                    .get(k)
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let input = SaveCardInput {
                title: params
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                category: params
                    .get("category")
                    .and_then(|v| v.as_str())
                    .unwrap_or("decision")
                    .to_string(),
                summary: params
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                content: params
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                origin_agent: params
                    .get("origin_agent")
                    .and_then(|v| v.as_str())
                    .unwrap_or("user")
                    .to_string(),
                projects: str_arr("projects"),
                global_scope: params
                    .get("global_scope")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                confidence: params
                    .get("confidence")
                    .and_then(|v| v.as_str())
                    .unwrap_or("observed")
                    .to_string(),
                pinned: params
                    .get("pinned")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                session_refs: str_arr("session_refs"),
                tags: str_arr("tags"),
                supersede_id: params
                    .get("supersede_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                replaces_external: str_arr("replaces_external"),
            };

            let saved = save_card(cfg, stats.memories_pinned as usize, input)?;
            db.upsert_memory(&saved.memory_record)?;
            for e in &saved.edges_added {
                db.upsert_edge(e)?;
            }
            let tantivy = TantivyStore::open(&cfg.tantivy_dir())?;
            let mut w = tantivy.writer()?;
            tantivy.index_memory(&mut w, &saved.memory_record);
            w.commit()?;

            let l2_all = db.list_memories(Some("L2_card"), false)?;
            let open_ho = db.list_open_handoffs(None, 5)?;
            let _ = rebuild_index_md(cfg, &l2_all, &open_ho)?;

            Ok(json!({
                "api_version": "1.0",
                "memory_uid": saved.memory_record.memory_uid,
                "path": saved.path.to_string_lossy(),
                "pinned": saved.memory_record.pinned,
                "was_redacted": saved.was_redacted,
                "edges_added": saved.edges_added.len(),
            }))
        }
        "handoff" => {
            let action = params
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("create");
            let db = MemoryDb::open(&cfg.db_path())?;
            let tantivy = TantivyStore::open(&cfg.tantivy_dir())?;
            let rec = match action {
                "create" | "update" => {
                    let files = params
                        .get("touched_files")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    save_handoff(
                        cfg,
                        SaveHandoffInput {
                            handoff_id: params
                                .get("handoff_id")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                            title: params
                                .get("title")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Untitled Handoff")
                                .to_string(),
                            project: params
                                .get("project")
                                .and_then(|v| v.as_str())
                                .unwrap_or("workspace")
                                .to_string(),
                            from_agent: params
                                .get("from_agent")
                                .and_then(|v| v.as_str())
                                .unwrap_or("user")
                                .to_string(),
                            claimed_by: params
                                .get("claimed_by")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                            status: Some("open".to_string()),
                            goal: params
                                .get("goal")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            done_summary: params
                                .get("done_summary")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            blockers: params
                                .get("blockers")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            next_steps: params
                                .get("next_steps")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            touched_files: files,
                            session_ref: params
                                .get("session_ref")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            ttl_days: params.get("ttl_days").and_then(|v| v.as_i64()),
                        },
                    )?
                }
                "claim" => {
                    let hid = params
                        .get("handoff_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("missing handoff_id"))?;
                    let by = params
                        .get("claimed_by")
                        .and_then(|v| v.as_str())
                        .unwrap_or("agent");
                    update_handoff_status(cfg, hid, "claimed", Some(by))?
                        .ok_or_else(|| anyhow!("handoff '{}' not found", hid))?
                }
                "close" => {
                    let hid = params
                        .get("handoff_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("missing handoff_id"))?;
                    update_handoff_status(cfg, hid, "closed", None)?
                        .ok_or_else(|| anyhow!("handoff '{}' not found", hid))?
                }
                other => return Err(anyhow!("unsupported handoff action '{}'", other)),
            };
            db.upsert_handoff(&rec)?;
            let mut w = tantivy.writer()?;
            tantivy.index_handoff(&mut w, &rec);
            w.commit()?;
            let l2_all = db.list_memories(Some("L2_card"), false)?;
            let open_ho = db.list_open_handoffs(None, 5)?;
            let _ = rebuild_index_md(cfg, &l2_all, &open_ho)?;

            Ok(json!({
                "api_version": "1.0",
                "handoff_id": rec.handoff_id,
                "status": rec.status,
                "claimed_by": rec.claimed_by,
                "expires_at": rec.expires_at,
                "path": rec.source_path,
            }))
        }
        "deprecate" => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("missing id"))?;
            let state = params
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("retired");
            let superseded_by = params.get("superseded_by").and_then(|v| v.as_str());
            let db = MemoryDb::open(&cfg.db_path())?;

            if id.starts_with("codex:")
                || id.starts_with("claude:")
                || id.starts_with("antigravity:")
                || id.starts_with("session:")
            {
                let suid = id.trim_start_matches("session:");
                let updated = db.archive_session(suid)?;
                return Ok(json!({ "api_version": "1.0", "id": suid, "archived": updated }));
            }

            if let Some((path, rec)) = deprecate_card_file(cfg, id, state, superseded_by)? {
                db.upsert_memory(&rec)?;
                let tantivy = TantivyStore::open(&cfg.tantivy_dir())?;
                let mut w = tantivy.writer()?;
                tantivy.index_memory(&mut w, &rec);
                w.commit()?;
                let l2_all = db.list_memories(Some("L2_card"), false)?;
                let open_ho = db.list_open_handoffs(None, 5)?;
                let _ = rebuild_index_md(cfg, &l2_all, &open_ho)?;
                return Ok(json!({
                    "api_version": "1.0",
                    "memory_uid": rec.memory_uid,
                    "state": rec.memory_state,
                    "path": path.to_string_lossy(),
                }));
            }
            Err(anyhow!("target '{}' not found in canonical cards or sessions", id))
        }
        "sync" => {
            let agents: Vec<String> = params
                .get("agents")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_else(|| vec!["all".to_string()]);
            let force = params
                .get("force")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let rep = sync::run_sync(cfg, &agents, force)?;
            Ok(serde_json::to_value(rep)?)
        }
        _ => Err(anyhow!("unknown daemon op '{}'", op)),
    }
}

/// Run the single foreground FSEvents + UDS daemon (managed by LaunchAgent or `agent-mem daemon run`).
pub fn run_daemon(cfg: Config) -> Result<()> {
    cfg.ensure_dirs()?;
    init_canonical_vault(&cfg)?;

    let sock_path = cfg.socket_path();
    if sock_path.exists() {
        if is_daemon_alive(&cfg) {
            return Err(anyhow!("agent-memd is already running at {}", sock_path.display()));
        }
        let _ = fs::remove_file(&sock_path);
    }

    let listener = UnixListener::bind(&sock_path)?;
    fs::write(cfg.pid_path(), format!("{}\n", std::process::id()))?;
    log_daemon(&cfg, &format!("agent-memd started (pid={})", std::process::id()));

    // Initial fast incremental sync on boot
    if let Ok(rep) = sync::run_sync(&cfg, &["all".to_string()], false) {
        log_daemon(
            &cfg,
            &format!(
                "boot sync done in {}ms (sessions={}, memories={})",
                rep.elapsed_ms, rep.sessions_upserted, rep.memories_upserted
            ),
        );
    }

    let op_lock = Arc::new(Mutex::new(()));

    // Spawn built-in local-only Web Ledger Console on http://127.0.0.1:17821
    crate::web::spawn_http_server(cfg.clone(), Arc::clone(&op_lock));
    log_daemon(
        &cfg,
        &format!("web ledger console listening on http://{}", crate::web::DEFAULT_WEB_ADDR),
    );

    // Spawn FSEvents watcher + periodic fallback sync + daily GC/backup thread
    let watch_cfg = cfg.clone();
    let watch_lock = Arc::clone(&op_lock);
    thread::spawn(move || {
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher: Option<RecommendedWatcher> = notify::recommended_watcher(tx).ok();

        if let Some(ref mut w) = watcher {
            let watch_dirs = [
                watch_cfg.canonical_dir.clone(),
                watch_cfg.sources.antigravity_brain_dir.clone(),
                watch_cfg.sources.codex_sessions_dir.clone(),
                watch_cfg.sources.claude_projects_dir.clone(),
            ];
            for d in &watch_dirs {
                let p = Path::new(d);
                if p.is_dir() {
                    if let Err(e) = w.watch(p, RecursiveMode::Recursive) {
                        log_daemon(&watch_cfg, &format!("watch failed on {}: {}", d, e));
                    } else {
                        log_daemon(&watch_cfg, &format!("FSEvents watching: {}", d));
                    }
                }
            }
        }

        let mut dirty = false;
        let mut last_event = Instant::now();
        let mut last_periodic_sync = Instant::now();
        let mut last_daily_maint = Instant::now();

        loop {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(ev)) => {
                    let relevant = ev.paths.iter().any(|p| {
                        let s = p.to_string_lossy();
                        !s.contains(".tmp.")
                            && !s.contains(".DS_Store")
                            && !s.contains("INDEX.md")
                            && !s.contains("台账总览.md")
                            && !watch_cfg.is_excluded_path(&s)
                    });
                    if relevant {
                        dirty = true;
                        last_event = Instant::now();
                    }
                }
                Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }

            // Debounced 1.5s FSEvents incremental sync OR 10-minute periodic fallback
            let should_sync = (dirty && last_event.elapsed() >= Duration::from_millis(1500))
                || last_periodic_sync.elapsed() >= Duration::from_secs(600);
            if should_sync {
                dirty = false;
                last_periodic_sync = Instant::now();
                let _guard = watch_lock.lock();
                match sync::run_sync(&watch_cfg, &["all".to_string()], false) {
                    Ok(rep) => {
                        if rep.sessions_upserted > 0 || rep.memories_upserted > 0 {
                            log_daemon(
                                &watch_cfg,
                                &format!(
                                    "realtime sync {}ms (+{} sessions, +{} memories)",
                                    rep.elapsed_ms, rep.sessions_upserted, rep.memories_upserted
                                ),
                            );
                        }
                    }
                    Err(e) => log_daemon(&watch_cfg, &format!("sync error: {}", e)),
                }
            }

            // Daily deterministic 0-LLM GC + Lint + rolling backup
            if last_daily_maint.elapsed() >= Duration::from_secs(86400) {
                last_daily_maint = Instant::now();
                let _guard = watch_lock.lock();
                if let Ok(gc) = lint_gc::run_gc(&watch_cfg) {
                    log_daemon(
                        &watch_cfg,
                        &format!(
                            "daily gc: expired_ho={}, cooled_pins={}, rotated_bk={}",
                            gc.expired_handoffs, gc.cooled_pins, gc.rotated_backups
                        ),
                    );
                }
                let _ = lint_gc::run_lint(&watch_cfg, true);
                let _ = backup::create_backup(
                    &watch_cfg,
                    None,
                    watch_cfg.backup.include_sessions_by_default,
                );
            }
        }
    });

    // Accept UDS client connections
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let cfg_c = cfg.clone();
        let lock_c = Arc::clone(&op_lock);
        thread::spawn(move || {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => return,
            });
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                let resp = match serde_json::from_str::<DaemonRequest>(&line) {
                    Ok(req) => {
                        let _g = lock_c.lock();
                        match dispatch_op(&cfg_c, &req.op, &req.params) {
                            Ok(val) => DaemonResponse {
                                ok: true,
                                result: val,
                                error: None,
                            },
                            Err(e) => DaemonResponse {
                                ok: false,
                                result: Value::Null,
                                error: Some(e.to_string()),
                            },
                        }
                    }
                    Err(e) => DaemonResponse {
                        ok: false,
                        result: Value::Null,
                        error: Some(format!("bad request json: {}", e)),
                    },
                };
                if let Ok(out) = serde_json::to_string(&resp) {
                    let _ = writeln!(stream, "{}", out);
                    let _ = stream.flush();
                }
            }
        });
    }
    Ok(())
}

pub fn stop_daemon(cfg: &Config) -> Result<bool> {
    let pid_path = cfg.pid_path();
    if !pid_path.is_file() {
        return Ok(false);
    }
    let pid_str = fs::read_to_string(&pid_path)?;
    let pid = pid_str.trim();
    if !pid.is_empty() {
        let _ = std::process::Command::new("kill").arg(pid).status();
    }
    let _ = fs::remove_file(&pid_path);
    let _ = fs::remove_file(cfg.socket_path());
    Ok(true)
}
