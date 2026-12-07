use crate::adapters;
use crate::canonical::{
    card_to_memory_record, init_canonical_vault, load_all_cards, load_all_edges, load_all_handoffs,
    rebuild_index_md, rebuild_ledger_md,
};
use crate::config::Config;
use crate::db::MemoryDb;
use crate::tantivy_idx::TantivyStore;
use anyhow::Result;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SyncReport {
    pub elapsed_ms: u128,
    pub canonical_cards_indexed: usize,
    pub canonical_handoffs_indexed: usize,
    pub canonical_edges_indexed: usize,
    pub sessions_upserted: usize,
    pub memories_upserted: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

pub fn run_sync(cfg: &Config, agents: &[String], force: bool) -> Result<SyncReport> {
    let t0 = Instant::now();
    cfg.ensure_dirs()?;
    init_canonical_vault(cfg)?;

    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .open(cfg.lock_path())?;
    lock_file.lock_exclusive()?;

    let res = run_sync_locked(cfg, agents, force, t0);
    let _ = lock_file.unlock();
    res
}

fn run_sync_locked(
    cfg: &Config,
    agents: &[String],
    force: bool,
    t0: Instant,
) -> Result<SyncReport> {
    let mut db = MemoryDb::open(&cfg.db_path())?;
    let tantivy = TantivyStore::open(&cfg.tantivy_dir())?;
    let mut writer = tantivy.writer()?;
    let mut report = SyncReport::default();

    // 1. Always synchronize Canonical Source of Truth (cards + handoffs + edges) -> derived index
    let cards = load_all_cards(cfg)?;
    let mut l2_records = Vec::with_capacity(cards.len());
    for (path, fm, body) in &cards {
        let rec = card_to_memory_record(path, fm, body);
        db.upsert_memory(&rec)?;
        tantivy.index_memory(&mut writer, &rec);
        l2_records.push(rec);
        report.canonical_cards_indexed += 1;
    }

    let handoffs = load_all_handoffs(cfg)?;
    let mut open_handoffs = Vec::new();
    for h in &handoffs {
        db.upsert_handoff(h)?;
        tantivy.index_handoff(&mut writer, h);
        if h.status == "open" || h.status == "claimed" {
            open_handoffs.push(h.clone());
        }
        report.canonical_handoffs_indexed += 1;
    }
    open_handoffs.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let edges = load_all_edges(cfg)?;
    for e in &edges {
        db.upsert_edge(e)?;
        report.canonical_edges_indexed += 1;
    }

    // Rebuild Obsidian INDEX.md deterministically with hard Pin/char limits
    let _ = rebuild_index_md(cfg, &l2_records, &open_handoffs)?;

    // 2. Run selected read-only external adapters
    let want_all = agents.is_empty() || agents.iter().any(|a| a == "all");
    let want = |name: &str| want_all || agents.iter().any(|a| a.eq_ignore_ascii_case(name));

    let mut batches = Vec::new();
    if want("antigravity") {
        batches.push(adapters::antigravity::collect(cfg, &db, force));
    }
    if want("codex") {
        batches.push(adapters::codex::collect(cfg, &db, force));
    }
    if want("claude") {
        batches.push(adapters::claude::collect(cfg, &db, force));
    }

    for batch in batches {
        report.skipped += batch.skipped;
        report.errors.extend(batch.errors);

        for (sess, turns, wm) in batch.sessions {
            db.upsert_session_with_turns(&sess, &turns)?;
            tantivy.index_session_turns(&mut writer, &sess, &turns);
            db.set_watermark(&wm)?;
            report.sessions_upserted += 1;
        }
        for (mem, wm) in batch.memories {
            db.upsert_memory(&mem)?;
            tantivy.index_memory(&mut writer, &mem);
            db.set_watermark(&wm)?;
            report.memories_upserted += 1;
        }
    }

    writer.commit()?;

    // Refresh Obsidian human ledger (`台账总览.md`) after all sessions/memories committed
    if let (Ok(stats), Ok(recent)) = (db.stats(), db.list_recent_sessions(None, None, 20)) {
        let _ = rebuild_ledger_md(cfg, &stats, &l2_records, &open_handoffs, &recent);
    }

    report.elapsed_ms = t0.elapsed().as_millis();
    Ok(report)
}

/// Disaster-recovery proof: wipe derived index completely and regenerate 100% from canonical/ + read-only sources.
pub fn run_rebuild(cfg: &Config) -> Result<SyncReport> {
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .open(cfg.lock_path())?;
    lock_file.lock_exclusive()?;

    let idx_dir = std::path::Path::new(&cfg.index_dir);
    if idx_dir.exists() {
        let _ = fs::remove_dir_all(idx_dir);
    }
    fs::create_dir_all(idx_dir)?;
    fs::create_dir_all(cfg.tantivy_dir())?;
    let _ = lock_file.unlock();

    run_sync(cfg, &["all".to_string()], true)
}
