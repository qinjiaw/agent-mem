use crate::config::Config;
use crate::daemon;
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn route_call(cfg: &Config, op: &str, params: Value) -> Result<Value> {
    if let Ok(v) = daemon::try_uds_call(cfg, op, params.clone()) {
        return Ok(v);
    }
    daemon::dispatch_op(cfg, op, &params)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "mem_overview",
            "description": "Read the compact cross-agent memory overview: Core INDEX.md (<=3500 chars), active open cross-agent task handoffs (max 3), recent sessions across Codex/Claude/Antigravity, and health stats. Always call this first when starting a cross-project or cross-agent task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Optional project filter (e.g. my-app, notes)" },
                    "recent_limit": { "type": "integer", "description": "Max recent sessions to show (1-20, default 8)" }
                }
            }
        },
        {
            "name": "mem_search",
            "description": "Search unified memory across Codex, Claude Code, Antigravity, and canonical Obsidian cards using Tantivy bilingual CJK+EN BM25 ranked by layer, confidence, recency, and project. Returns compact summaries; use mem_get to expand a specific hit.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Keywords or phrase in Chinese or English" },
                    "agent": { "type": "string", "enum": ["all", "codex", "claude", "antigravity"], "default": "all" },
                    "layer": { "type": "string", "enum": ["all", "memory", "session", "handoff"], "default": "all" },
                    "project": { "type": "string", "description": "Optional project name filter" },
                    "since": { "type": "string", "description": "Optional ISO date lower bound (YYYY-MM-DD)" },
                    "as_of": { "type": "string", "description": "Optional bi-temporal point-in-time filter (YYYY-MM-DD)" },
                    "include_superseded": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "default": 8, "maximum": 20 }
                }
            }
        },
        {
            "name": "mem_get",
            "description": "Progressive disclosure: fetch full content of a specific memory card (memory_uid), task handoff (handoff_id), or paginated turns of a past session (session_uid) with strict max_chars budget.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Exact ID returned by mem_overview or mem_search (e.g. card:..., codex:..., claude:..., antigravity:..., ho-...)" },
                    "turn_start": { "type": "integer", "default": 0 },
                    "turn_limit": { "type": "integer", "default": 10, "maximum": 30 },
                    "max_chars": { "type": "integer", "default": 8000, "maximum": 16000 }
                }
            }
        },
        {
            "name": "mem_save",
            "description": "Persist a durable cross-agent L2 memory card into the canonical Obsidian Vault (~/.agent-mem/canonical/cards/) with write-time schema gate (mandatory scope attribution, pin cap, secret redaction, optional bi-temporal supersede_id). Default pinned=false to prevent context bloat.",
            "inputSchema": {
                "type": "object",
                "required": ["title", "category", "summary", "content", "origin_agent"],
                "properties": {
                    "title": { "type": "string" },
                    "category": { "type": "string", "enum": ["profile", "decision", "project", "pattern"] },
                    "summary": { "type": "string", "description": "Crisp one-line summary <= 80 chars" },
                    "content": { "type": "string", "description": "Markdown body with facts, rationale, and boundaries" },
                    "origin_agent": { "type": "string", "enum": ["codex", "claude", "antigravity", "user"] },
                    "projects": { "type": "array", "items": { "type": "string" }, "description": "Project scope(s); required unless global_scope=true or category=profile" },
                    "global_scope": { "type": "boolean", "default": false },
                    "confidence": { "type": "string", "enum": ["verified", "observed", "inferred"], "default": "observed" },
                    "pinned": { "type": "boolean", "default": false, "description": "Only pin truly evergreen core items (hard cap 12)" },
                    "session_refs": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "supersede_id": { "type": "string", "description": "Optional older memory_id that this card supersedes" },
                    "replaces_external": { "type": "array", "items": { "type": "string" }, "description": "Optional imported memory_uids to fold/deduplicate" }
                }
            }
        },
        {
            "name": "mem_handoff",
            "description": "Manage ephemeral cross-agent task handoffs (e.g. switching from Codex to Claude or Antigravity mid-task). State machine: create (open, 7-day auto-TTL) -> claim -> close.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["create", "claim", "close"] },
                    "handoff_id": { "type": "string", "description": "Required for claim/close" },
                    "title": { "type": "string" },
                    "project": { "type": "string" },
                    "from_agent": { "type": "string", "enum": ["codex", "claude", "antigravity", "user"] },
                    "claimed_by": { "type": "string" },
                    "goal": { "type": "string" },
                    "done_summary": { "type": "string" },
                    "blockers": { "type": "string" },
                    "next_steps": { "type": "string" },
                    "touched_files": { "type": "array", "items": { "type": "string" } },
                    "session_ref": { "type": "string" },
                    "ttl_days": { "type": "integer", "default": 7 }
                }
            }
        },
        {
            "name": "mem_deprecate",
            "description": "Soft-deprecate an outdated canonical card (superseded/retired, never silently deleted) or archive a noisy session.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "state"],
                "properties": {
                    "id": { "type": "string" },
                    "state": { "type": "string", "enum": ["superseded", "retired", "archived"] },
                    "superseded_by": { "type": "string" }
                }
            }
        },
        {
            "name": "mem_sync",
            "description": "Trigger an immediate incremental sync across Codex, Claude Code, Antigravity, and canonical Obsidian files (usually < 1s; complements real-time FSEvents daemon).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agents": { "type": "array", "items": { "type": "string", "enum": ["all", "codex", "claude", "antigravity"] } },
                    "force": { "type": "boolean", "default": false }
                }
            }
        }
    ])
}

pub fn run_stdio_server(cfg: &Config) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let raw = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {}", e) }
                });
                writeln!(stdout, "{}", err_resp)?;
                stdout.flush()?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");

        // JSON-RPC notifications have no id -> no response
        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }
        let id_val = id.unwrap();

        let response = match method {
            "initialize" => {
                let client_proto = req
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "protocolVersion": client_proto,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": {
                            "name": "agent-mem",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id_val, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or(json!({}));
                let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let op = match tool_name {
                    "mem_overview" => Some("overview"),
                    "mem_search" => Some("search"),
                    "mem_get" => Some("get"),
                    "mem_save" => Some("save"),
                    "mem_handoff" => Some("handoff"),
                    "mem_deprecate" => Some("deprecate"),
                    "mem_sync" => Some("sync"),
                    _ => None,
                };
                match op {
                    Some(op_name) => match route_call(cfg, op_name, args) {
                        Ok(val) => {
                            let text = serde_json::to_string_pretty(&val)?;
                            json!({
                                "jsonrpc": "2.0",
                                "id": id_val,
                                "result": {
                                    "content": [{ "type": "text", "text": text }],
                                    "isError": false
                                }
                            })
                        }
                        Err(e) => json!({
                            "jsonrpc": "2.0",
                            "id": id_val,
                            "result": {
                                "content": [{ "type": "text", "text": format!("Error: {}", e) }],
                                "isError": true
                            }
                        }),
                    },
                    None => json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "error": { "code": -32601, "message": format!("unknown tool '{}'", tool_name) }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "error": { "code": -32601, "message": format!("method not found: {}", method) }
            }),
        };

        writeln!(stdout, "{}", response)?;
        stdout.flush()?;
    }

    Ok(())
}
