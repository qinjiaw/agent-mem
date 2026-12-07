use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use uuid::Uuid;

struct TempEnv {
    root: PathBuf,
    cfg_path: PathBuf,
}

impl TempEnv {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("agent-mem-itest-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let cfg_path = root.join("config.json");
        let empty = root.join("empty-src").to_string_lossy().to_string();
        let cfg = serde_json::json!({
            "schema_version": 1,
            "user": "tester",
            "root_dir": root.to_string_lossy(),
            "canonical_dir": root.join("canonical").to_string_lossy(),
            "index_dir": root.join("index").to_string_lossy(),
            "backups_dir": root.join("backups").to_string_lossy(),
            "runtime_dir": root.join("runtime").to_string_lossy(),
            "logs_dir": root.join("logs").to_string_lossy(),
            "exclude_path_substrings": [],
            "exclude_title_prefixes": ["[Memory Sync]"],
            "sources": {
                "antigravity_brain_dir": empty,
                "antigravity_projects_dir": empty,
                "antigravity_summaries_db": empty,
                "antigravity_obsidian_memory_dir": "",
                "codex_sessions_dir": empty,
                "codex_archived_dir": empty,
                "codex_memories_dirs": [],
                "claude_projects_dir": empty,
                "claude_mem_db": empty
            },
            "governance": {
                "max_pinned_cards": 12,
                "max_index_chars": 3500,
                "handoff_ttl_days": 7,
                "pin_dormancy_days": 30,
                "max_summary_chars": 80,
                "max_turn_chars": 16000
            },
            "embedding": {
                "provider": "none",
                "base_url": "",
                "model": "",
                "dims": 0
            },
            "backup": {
                "daily_retention": 7,
                "weekly_retention": 4,
                "include_sessions_by_default": true
            }
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
        Self { root, cfg_path }
    }

    fn cmd(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_agent-mem"))
            .args(args)
            .env("AGENT_MEM_HOME", &self.root)
            .env("AGENT_MEM_CONFIG", &self.cfg_path)
            .output()
            .expect("execute agent-mem binary")
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn test_scope_gate_and_card_lifecycle() {
    let env = TempEnv::new();
    let sync_out = env.cmd(&["sync"]);
    assert!(sync_out.status.success());

    // Unscoped non-profile save must be rejected
    let rejected = env.cmd(&[
        "save",
        "--title",
        "Unscoped Test",
        "--category",
        "decision",
        "--summary",
        "Should fail without scope",
        "--content",
        "body",
    ]);
    assert!(!rejected.status.success());

    // Scoped save must succeed
    let saved = env.cmd(&[
        "save",
        "--title",
        "Unified Memory Decision",
        "--category",
        "decision",
        "--project",
        "demo-app",
        "--summary",
        "Use SQLite WAL + Tantivy CJK for local search",
        "--content",
        "Architecture rationale and token budget boundaries.",
        "--pinned",
    ]);
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));
    let saved_json: Value = serde_json::from_slice(&saved.stdout).unwrap();
    let uid = saved_json["memory_uid"].as_str().unwrap().to_string();

    // Search via Tantivy
    let search = env.cmd(&["search", "Tantivy", "--json"]);
    assert!(search.status.success());
    let search_json: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert!(!search_json["hits"].as_array().unwrap().is_empty());

    // Lint must report 100/100
    let lint = env.cmd(&["lint"]);
    assert!(lint.status.success());
    let lint_json: Value = serde_json::from_slice(&lint.stdout).unwrap();
    assert_eq!(lint_json["health_score"], 100);

    // Deprecate to retired
    let dep = env.cmd(&["deprecate", &uid, "--state", "retired"]);
    assert!(dep.status.success());
    let dep_json: Value = serde_json::from_slice(&dep.stdout).unwrap();
    assert_eq!(dep_json["state"], "retired");
}

#[test]
fn test_handoff_fsm() {
    let env = TempEnv::new();
    assert!(env.cmd(&["sync"]).status.success());

    let created = env.cmd(&[
        "handoff",
        "--action",
        "create",
        "--title",
        "Finish Auth Refactor",
        "--project",
        "demo-app",
        "--from-agent",
        "codex",
        "--goal",
        "Complete OAuth callback tests",
        "--next-steps",
        "Run cargo test in claude",
    ]);
    assert!(created.status.success());
    let cjson: Value = serde_json::from_slice(&created.stdout).unwrap();
    let hid = cjson["handoff_id"].as_str().unwrap().to_string();
    assert_eq!(cjson["status"], "open");

    let claimed = env.cmd(&[
        "handoff",
        "--action",
        "claim",
        "--id",
        &hid,
        "--claimed-by",
        "claude",
    ]);
    assert!(claimed.status.success());
    let cljson: Value = serde_json::from_slice(&claimed.stdout).unwrap();
    assert_eq!(cljson["status"], "claimed");

    let ov = env.cmd(&["overview", "--json"]);
    assert!(ov.status.success());
    let ovjson: Value = serde_json::from_slice(&ov.stdout).unwrap();
    assert_eq!(ovjson["open_handoffs"].as_array().unwrap().len(), 1);

    let closed = env.cmd(&["handoff", "--action", "close", "--id", &hid]);
    assert!(closed.status.success());
    let cls_json: Value = serde_json::from_slice(&closed.stdout).unwrap();
    assert_eq!(cls_json["status"], "closed");
}

#[test]
fn test_backup_restore_verify_and_export() {
    let env = TempEnv::new();
    assert!(env.cmd(&["sync"]).status.success());
    assert!(env
        .cmd(&[
            "save",
            "--title",
            "Backup Verification Card",
            "--category",
            "pattern",
            "--project",
            "demo-app",
            "--summary",
            "Verify SHA-256 backup bundles",
            "--content",
            "Portable bundle check.",
        ])
        .status
        .success());

    let bk_path = env.root.join("test-bundle.amem.tar.zst");
    let bk = env.cmd(&["backup", "--out", bk_path.to_str().unwrap()]);
    assert!(bk.status.success());
    assert!(Path::new(&bk_path).is_file());

    let verify = env.cmd(&["restore", bk_path.to_str().unwrap(), "--verify-only"]);
    assert!(verify.status.success());
    let vjson: Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(vjson["verify_only"], true);
    assert!(vjson["verified_files"].as_u64().unwrap() >= 3);

    let exp_dir = env.root.join("exports");
    let exp_jsonl = env.cmd(&["export", "--format", "jsonl", "--out", exp_dir.to_str().unwrap()]);
    assert!(exp_jsonl.status.success());
    assert!(exp_dir.join("agent-mem-export.jsonl").is_file());

    let exp_mem0 = env.cmd(&["export", "--format", "mem0", "--out", exp_dir.to_str().unwrap()]);
    assert!(exp_mem0.status.success());
    assert!(exp_dir.join("agent-mem-mem0.json").is_file());
}

#[test]
fn test_mcp_stdio_handshake_and_tools() {
    let env = TempEnv::new();
    assert!(env.cmd(&["sync"]).status.success());

    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-mem"))
        .arg("mcp")
        .env("AGENT_MEM_HOME", &env.root)
        .env("AGENT_MEM_CONFIG", &env.cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn mcp server");

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"itest","version":"1"}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"mem_overview","arguments":{{"recent_limit":4}}}}}}"#
        )
        .unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "agent-mem");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 7);
    assert_eq!(lines[2]["result"]["isError"], false);
}
