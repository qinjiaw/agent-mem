use crate::backup;
use crate::canonical::set_card_pinned;
use crate::config::Config;
use crate::daemon;
use crate::db::MemoryDb;
use crate::lint_gc;
use crate::search::{execute_search, get_detail, SearchQuery};
use crate::setup;
use crate::sync;
use crate::tantivy_idx::TantivyStore;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

pub const DEFAULT_WEB_ADDR: &str = "127.0.0.1:17821";
const UI_HTML: &str = include_str!("ui.html");

pub fn spawn_http_server(cfg: Config, op_lock: Arc<Mutex<()>>) {
    thread::spawn(move || {
        if let Err(e) = serve_http(cfg, op_lock, DEFAULT_WEB_ADDR) {
            eprintln!("[agent-mem web] failed to start on {}: {}", DEFAULT_WEB_ADDR, e);
        }
    });
}

pub fn serve_http(cfg: Config, op_lock: Arc<Mutex<()>>, addr: &str) -> Result<()> {
    let listener = TcpListener::bind(addr)?;
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let c = cfg.clone();
        let l = Arc::clone(&op_lock);
        thread::spawn(move || {
            let _ = handle_conn(stream, &c, &l);
        });
    }
    Ok(())
}

fn handle_conn(mut stream: TcpStream, cfg: &Config, op_lock: &Arc<Mutex<()>>) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0];
    let raw_target = parts[1];

    let mut content_len: usize = 0;
    loop {
        let mut h = String::new();
        let n = reader.read_line(&mut h)?;
        if n == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0).min(1_048_576);
            }
        }
    }

    let mut body_bytes = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body_bytes)?;
    }

    let (path, query_str) = match raw_target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw_target, ""),
    };
    let qp = parse_query(query_str);

    if method == "GET" && (path == "/" || path == "/index.html") {
        write_response(&mut stream, 200, "text/html; charset=utf-8", UI_HTML.as_bytes())?;
        return Ok(());
    }

    let result: Result<Value> = match (method, path) {
        ("GET", "/api/doctor") => setup::run_doctor(cfg),
        ("GET", "/api/sessions") => {
            let db = MemoryDb::open(&cfg.db_path())?;
            let agent = qp.get("agent").map(|s| s.as_str());
            let project = qp.get("project").map(|s| s.as_str());
            let limit = qp.get("limit").and_then(|s| s.parse().ok()).unwrap_or(40);
            let offset = qp.get("offset").and_then(|s| s.parse().ok()).unwrap_or(0);
            let (items, total) = db.list_sessions_paged(agent, project, limit, offset)?;
            Ok(json!({ "total": total, "limit": limit, "offset": offset, "items": items }))
        }
        ("GET", "/api/memories") => {
            let db = MemoryDb::open(&cfg.db_path())?;
            let layer = qp.get("layer").map(|s| s.as_str());
            let agent = qp.get("agent").map(|s| s.as_str());
            let state = qp.get("state").map(|s| s.as_str());
            let limit = qp.get("limit").and_then(|s| s.parse().ok()).unwrap_or(50);
            let offset = qp.get("offset").and_then(|s| s.parse().ok()).unwrap_or(0);
            let (items, total) = db.list_memories_paged(layer, agent, state, limit, offset)?;
            Ok(json!({ "total": total, "limit": limit, "offset": offset, "items": items }))
        }
        ("GET", "/api/handoffs") => {
            let db = MemoryDb::open(&cfg.db_path())?;
            let items = db.list_all_handoffs(100)?;
            Ok(json!({ "total": items.len(), "items": items }))
        }
        ("GET", "/api/backups") => {
            let mut list = Vec::new();
            for sub in ["daily", "weekly"] {
                let d = Path::new(&cfg.backups_dir).join(sub);
                if let Ok(rd) = fs::read_dir(&d) {
                    for ent in rd.flatten() {
                        let p = ent.path();
                        if p.is_file() {
                            let meta = ent.metadata().ok();
                            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                            list.push(json!({
                                "tier": sub,
                                "name": p.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                                "path": p.to_string_lossy(),
                                "bytes": size
                            }));
                        }
                    }
                }
            }
            list.sort_by(|a, b| {
                b.get("name")
                    .and_then(|v| v.as_str())
                    .cmp(&a.get("name").and_then(|v| v.as_str()))
            });
            Ok(json!({ "items": list }))
        }
        ("GET", "/api/search") => {
            let q = SearchQuery {
                query: qp.get("q").cloned().unwrap_or_default(),
                agent: qp.get("agent").cloned().unwrap_or_else(|| "all".to_string()),
                layer: qp.get("layer").cloned().unwrap_or_else(|| "all".to_string()),
                project: qp.get("project").cloned().unwrap_or_default(),
                since: qp.get("since").cloned().unwrap_or_default(),
                as_of: qp.get("as_of").cloned().unwrap_or_default(),
                include_superseded: qp
                    .get("include_superseded")
                    .map(|s| s == "true" || s == "1")
                    .unwrap_or(false),
                limit: qp.get("limit").and_then(|s| s.parse().ok()).unwrap_or(20),
            };
            Ok(serde_json::to_value(execute_search(cfg, &q)?)?)
        }
        ("GET", "/api/detail") => {
            let id = qp.get("id").cloned().unwrap_or_default();
            let turn_start = qp.get("turn_start").and_then(|s| s.parse().ok()).unwrap_or(0);
            let turn_limit = qp.get("turn_limit").and_then(|s| s.parse().ok()).unwrap_or(20);
            let max_chars = qp.get("max_chars").and_then(|s| s.parse().ok()).unwrap_or(16000);
            let det = get_detail(cfg, &id, turn_start, turn_limit, max_chars)?;
            Ok(serde_json::to_value(det)?)
        }
        ("POST", "/api/op") => {
            let payload: Value = serde_json::from_slice(&body_bytes).unwrap_or(json!({}));
            let op = payload.get("op").and_then(|v| v.as_str()).unwrap_or("");
            let params = payload.get("params").cloned().unwrap_or(json!({}));
            let _g = op_lock.lock();
            match op {
                "lint" => Ok(serde_json::to_value(lint_gc::run_lint(cfg, true)?)?),
                "gc" => {
                    let rep = lint_gc::run_gc(cfg)?;
                    let _ = sync::run_sync(cfg, &[], false);
                    Ok(serde_json::to_value(rep)?)
                }
                "rebuild" => Ok(serde_json::to_value(sync::run_rebuild(cfg)?)?),
                "backup" => Ok(serde_json::to_value(backup::create_backup(cfg, None, true)?)?),
                "install_mcp" => Ok(serde_json::to_value(setup::install_mcp(cfg, false)?)?),
                "pin" => {
                    let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let pinned = params.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
                    if let Some(rec) = set_card_pinned(cfg, id, pinned)? {
                        let db = MemoryDb::open(&cfg.db_path())?;
                        db.upsert_memory(&rec)?;
                        let tantivy = TantivyStore::open(&cfg.tantivy_dir())?;
                        let mut w = tantivy.writer()?;
                        tantivy.index_memory(&mut w, &rec);
                        w.commit()?;
                        let _ = sync::run_sync(cfg, &[], false);
                        Ok(json!({ "ok": true, "memory_uid": rec.memory_uid, "pinned": rec.pinned }))
                    } else {
                        Ok(json!({ "ok": false, "error": "only canonical L2 cards can be pinned" }))
                    }
                }
                _ => daemon::dispatch_op(cfg, op, &params),
            }
        }
        _ => {
            write_response(&mut stream, 404, "application/json", br#"{"error":"not found"}"#)?;
            return Ok(());
        }
    };

    match result {
        Ok(val) => {
            let body = serde_json::to_vec(&val)?;
            write_response(&mut stream, 200, "application/json; charset=utf-8", &body)?;
        }
        Err(e) => {
            let body = serde_json::to_vec(&json!({ "error": e.to_string() }))?;
            write_response(&mut stream, 400, "application/json; charset=utf-8", &body)?;
        }
    }
    Ok(())
}

fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) -> Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        reason,
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}
