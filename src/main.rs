mod adapters;
mod backup;
mod canonical;
mod config;
mod daemon;
mod db;
mod lint_gc;
mod mcp;
mod redact;
mod search;
mod setup;
mod sync;
mod tantivy_idx;
mod tokenizer;
mod web;

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::Config;
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "agent-mem",
    version,
    about = "Unified local multi-Agent memory engine (Codex / Claude Code / Antigravity)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Incremental sync from Codex, Claude Code, Antigravity, and canonical Obsidian vault
    Sync {
        #[arg(long, default_value = "all")]
        agent: String,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        quiet: bool,
    },
    /// Wipe and 100% rebuild derived SQLite + Tantivy index from canonical/ and read-only sources
    Rebuild,
    /// Show compact cross-agent overview (INDEX.md + open handoffs + recent sessions)
    Overview {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 8)]
        recent: usize,
        #[arg(long)]
        json: bool,
    },
    /// Search across all three agents and canonical memories (Tantivy bilingual CJK+EN)
    Search {
        query: String,
        #[arg(long, default_value = "all")]
        agent: String,
        #[arg(long, default_value = "all")]
        layer: String,
        #[arg(long, default_value = "")]
        project: String,
        #[arg(long, default_value = "")]
        since: String,
        #[arg(long, default_value = "")]
        as_of: String,
        #[arg(long)]
        include_superseded: bool,
        #[arg(long, default_value_t = 8)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show full detail of a memory card, handoff, or session turn window
    Show {
        id: String,
        #[arg(long, default_value_t = 0)]
        turn_start: i64,
        #[arg(long, default_value_t = 10)]
        turn_limit: i64,
        #[arg(long, default_value_t = 8000)]
        max_chars: usize,
    },
    /// Save a durable L2 canonical memory card (enforces scope, pin cap, secret redaction)
    Save {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "decision")]
        category: String,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        content_file: Option<String>,
        #[arg(long, default_value = "user")]
        agent: String,
        #[arg(long)]
        project: Vec<String>,
        #[arg(long)]
        global: bool,
        #[arg(long, default_value = "verified")]
        confidence: String,
        #[arg(long)]
        pinned: bool,
        #[arg(long)]
        supersede: Option<String>,
        #[arg(long)]
        tag: Vec<String>,
    },
    /// Manage ephemeral cross-agent task handoffs (create / claim / close)
    Handoff {
        #[arg(long, default_value = "create")]
        action: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value = "")]
        title: String,
        #[arg(long, default_value = "workspace")]
        project: String,
        #[arg(long, default_value = "user")]
        from_agent: String,
        #[arg(long)]
        claimed_by: Option<String>,
        #[arg(long, default_value = "")]
        goal: String,
        #[arg(long, default_value = "")]
        done: String,
        #[arg(long, default_value = "")]
        blockers: String,
        #[arg(long, default_value = "")]
        next_steps: String,
    },
    /// Soft-deprecate a card (superseded/retired) or archive a session
    Deprecate {
        id: String,
        #[arg(long, default_value = "retired")]
        state: String,
        #[arg(long)]
        superseded_by: Option<String>,
    },
    /// Run deterministic Karpathy Wiki Lint over canonical vault
    Lint {
        #[arg(long)]
        report: bool,
    },
    /// Run 0-LLM garbage collection (expire handoffs, cool dormant pins, rotate backups/logs)
    Gc,
    /// Create verified portable .amem.tar.zst backup bundle with SHA-256 manifest
    Backup {
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        no_sessions: bool,
    },
    /// Verify or restore from a .amem.tar.zst backup bundle
    Restore {
        bundle: PathBuf,
        #[arg(long)]
        verify_only: bool,
    },
    /// Zero-lock-in export to jsonl | markdown | mem0
    Export {
        #[arg(long, default_value = "jsonl")]
        format: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Run or manage the single FSEvents + UDS background daemon
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
    /// Run stdio JSON-RPC 2.0 MCP server (7 tools)
    Mcp,
    /// Register agent-mem MCP into Codex, Claude Code, and Antigravity (auto-backs up configs)
    InstallMcp {
        #[arg(long)]
        with_rules: bool,
    },
    /// Cleanly remove agent-mem MCP from all three agents
    UninstallMcp,
    /// Open or serve the local interactive Web Ledger Console (http://127.0.0.1:17821)
    Ui {
        #[arg(long, default_value = "127.0.0.1:17821")]
        addr: String,
        #[arg(long)]
        no_open: bool,
    },
    /// Full system health check
    Doctor,
}

#[derive(Subcommand)]
enum DaemonCmd {
    Run,
    Stop,
    Status,
    InstallLaunchagent,
    UninstallLaunchagent,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load_or_init()?;

    match cli.command {
        Commands::Sync {
            agent,
            force,
            quiet,
        } => {
            let agents: Vec<String> = agent
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let rep = sync::run_sync(&cfg, &agents, force)?;
            if !quiet {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        }
        Commands::Rebuild => {
            let rep = sync::run_rebuild(&cfg)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Overview {
            project,
            recent,
            json: as_json,
        } => {
            let ov = search::build_overview(&cfg, project.as_deref(), recent)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&ov)?);
            } else {
                println!("{}", ov.index_md);
                println!("=== Recent Cross-Agent Sessions ===");
                for s in &ov.recent_sessions {
                    println!(
                        "- [{}] ({}) {} | {} ({} turns) — {}",
                        &s.updated_at[..s.updated_at.len().min(10)],
                        s.agent,
                        s.project,
                        s.title,
                        s.turn_count,
                        s.session_uid
                    );
                }
            }
        }
        Commands::Search {
            query,
            agent,
            layer,
            project,
            since,
            as_of,
            include_superseded,
            limit,
            json: as_json,
        } => {
            let res = search::execute_search(
                &cfg,
                &search::SearchQuery {
                    query,
                    agent,
                    layer,
                    project,
                    since,
                    as_of,
                    include_superseded,
                    limit,
                },
            )?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else if res.hits.is_empty() {
                println!("No matches found.");
            } else {
                for (i, h) in res.hits.iter().enumerate() {
                    println!(
                        "{}. [{}|{}|{}] {} (score={}, proj={}, upd={})",
                        i + 1,
                        h.agent,
                        h.layer,
                        h.confidence,
                        h.title,
                        h.score,
                        h.project,
                        &h.updated_at[..h.updated_at.len().min(10)]
                    );
                    println!("   id: {}", h.id);
                    println!("   summary: {}", h.summary);
                }
            }
        }
        Commands::Show {
            id,
            turn_start,
            turn_limit,
            max_chars,
        } => {
            match search::get_detail(&cfg, &id, turn_start, turn_limit, max_chars)? {
                Some(det) => {
                    println!("{}", det.content);
                    if !det.edges.is_empty() {
                        println!("\n=== Relation Edges ===");
                        for e in det.edges {
                            println!("- {} --[{}]--> {} ({})", e.src_uid, e.rel_type, e.dst_uid, e.note);
                        }
                    }
                }
                None => {
                    eprintln!("Not found: {}", id);
                    std::process::exit(1);
                }
            }
        }
        Commands::Save {
            title,
            category,
            summary,
            content,
            content_file,
            agent,
            project,
            global,
            confidence,
            pinned,
            supersede,
            tag,
        } => {
            let body = if let Some(cf) = content_file {
                if cf == "-" {
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf)?;
                    buf
                } else {
                    std::fs::read_to_string(cf)?
                }
            } else {
                content.unwrap_or_default()
            };
            let val = daemon::dispatch_op(
                &cfg,
                "save",
                &json!({
                    "title": title,
                    "category": category,
                    "summary": summary,
                    "content": body,
                    "origin_agent": agent,
                    "projects": project,
                    "global_scope": global,
                    "confidence": confidence,
                    "pinned": pinned,
                    "supersede_id": supersede,
                    "tags": tag,
                }),
            )?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Commands::Handoff {
            action,
            id,
            title,
            project,
            from_agent,
            claimed_by,
            goal,
            done,
            blockers,
            next_steps,
        } => {
            let val = daemon::dispatch_op(
                &cfg,
                "handoff",
                &json!({
                    "action": action,
                    "handoff_id": id,
                    "title": title,
                    "project": project,
                    "from_agent": from_agent,
                    "claimed_by": claimed_by,
                    "goal": goal,
                    "done_summary": done,
                    "blockers": blockers,
                    "next_steps": next_steps,
                }),
            )?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Commands::Deprecate {
            id,
            state,
            superseded_by,
        } => {
            let val = daemon::dispatch_op(
                &cfg,
                "deprecate",
                &json!({
                    "id": id,
                    "state": state,
                    "superseded_by": superseded_by,
                }),
            )?;
            println!("{}", serde_json::to_string_pretty(&val)?);
        }
        Commands::Lint { report } => {
            let rep = lint_gc::run_lint(&cfg, report)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Gc => {
            let rep = lint_gc::run_gc(&cfg)?;
            let _ = sync::run_sync(&cfg, &[], false);
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Backup { out, no_sessions } => {
            let rep = backup::create_backup(&cfg, out.as_deref(), !no_sessions)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Restore {
            bundle,
            verify_only,
        } => {
            let rep = backup::restore_backup(&cfg, &bundle, verify_only)?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        Commands::Export { format, out } => {
            let (dst, count) = backup::export_memories(&cfg, &format, &out)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "format": format,
                    "output": dst.to_string_lossy(),
                    "exported_records": count
                }))?
            );
        }
        Commands::Daemon { action } => match action {
            DaemonCmd::Run => daemon::run_daemon(cfg)?,
            DaemonCmd::Stop => {
                let stopped = daemon::stop_daemon(&cfg)?;
                println!("{}", json!({ "stopped": stopped }));
            }
            DaemonCmd::Status => {
                println!(
                    "{}",
                    json!({
                        "running": daemon::is_daemon_alive(&cfg),
                        "socket": cfg.socket_path().to_string_lossy()
                    })
                );
            }
            DaemonCmd::InstallLaunchagent => {
                let p = setup::install_launchagent(&cfg)?;
                println!("{}", json!({ "installed": p.to_string_lossy() }));
            }
            DaemonCmd::UninstallLaunchagent => {
                let removed = setup::uninstall_launchagent()?;
                println!("{}", json!({ "removed": removed }));
            }
        },
        Commands::Mcp => mcp::run_stdio_server(&cfg)?,
        Commands::InstallMcp { with_rules } => {
            let logs = setup::install_mcp(&cfg, with_rules)?;
            for l in logs {
                println!("{}", l);
            }
        }
        Commands::UninstallMcp => {
            let logs = setup::uninstall_mcp()?;
            for l in logs {
                println!("{}", l);
            }
        }
        Commands::Ui { addr, no_open } => {
            let url = format!("http://{}", addr);
            let already_up = std::net::TcpStream::connect(&addr).is_ok();
            if already_up {
                println!("Agent-Mem Web Ledger Console is live at: {}", url);
                if !no_open {
                    open_url_in_browser(&url);
                }
            } else {
                println!("Serving Agent-Mem Web Ledger Console at: {} (Ctrl+C to stop)", url);
                if !no_open {
                    let u = url.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        open_url_in_browser(&u);
                    });
                }
                web::serve_http(cfg, std::sync::Arc::new(std::sync::Mutex::new(())), &addr)?;
            }
        }
        Commands::Doctor => {
            let doc = setup::run_doctor(&cfg)?;
            println!("{}", serde_json::to_string_pretty(&doc)?);
        }
    }

    Ok(())
}

fn open_url_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).status();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).status();
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "linux")))]
    {
        let _ = url;
    }
}
