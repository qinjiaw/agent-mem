use crate::config::Config;
use crate::db::{EdgeRecord, HandoffRecord, MemoryDb, MemoryRecord, SessionRecord};
use crate::redact::{truncate_chars, truncate_single_line};
use crate::tantivy_idx::TantivyStore;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    pub agent: String,   // all | codex | claude | antigravity
    pub layer: String,   // all | memory | session | handoff
    pub project: String, // empty = all
    pub since: String,   // YYYY-MM-DD optional
    pub as_of: String,   // YYYY-MM-DD bi-temporal filter optional
    pub include_superseded: bool,
    pub limit: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            agent: "all".to_string(),
            layer: "all".to_string(),
            project: String::new(),
            since: String::new(),
            as_of: String::new(),
            include_superseded: false,
            limit: 8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: String,
    pub kind: String, // memory | session | handoff
    pub layer: String,
    pub agent: String,
    pub project: String,
    pub title: String,
    pub summary: String,
    pub confidence: String,
    pub state: String,
    pub pinned: bool,
    pub updated_at: String,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub api_version: String,
    pub query: String,
    pub total_candidates: usize,
    pub truncated: bool,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverviewResponse {
    pub api_version: String,
    pub index_md: String,
    pub open_handoffs: Vec<HandoffRecord>,
    pub recent_sessions: Vec<SessionRecord>,
    pub stats: crate::db::DbStats,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetailResponse {
    pub api_version: String,
    pub id: String,
    pub kind: String,
    pub content: String,
    pub edges: Vec<EdgeRecord>,
    pub total_turns: Option<i64>,
    pub truncated: bool,
}

pub fn build_overview(
    cfg: &Config,
    project: Option<&str>,
    recent_limit: usize,
) -> Result<OverviewResponse> {
    let db = MemoryDb::open(&cfg.db_path())?;
    let index_path = std::path::Path::new(&cfg.canonical_dir).join("INDEX.md");
    let raw_index = std::fs::read_to_string(&index_path).unwrap_or_default();
    let capped_index = truncate_chars(&raw_index, cfg.governance.max_index_chars);
    let truncated = raw_index.chars().count() > cfg.governance.max_index_chars;

    let open_handoffs = db.list_open_handoffs(project, 3)?;
    let recent_sessions = db.list_recent_sessions(project, None, recent_limit.clamp(1, 20))?;
    let stats = db.stats()?;

    Ok(OverviewResponse {
        api_version: "1.0".to_string(),
        index_md: capped_index,
        open_handoffs,
        recent_sessions,
        stats,
        truncated,
    })
}

pub fn execute_search(cfg: &Config, q: &SearchQuery) -> Result<SearchResponse> {
    let db = MemoryDb::open(&cfg.db_path())?;
    let tantivy = TantivyStore::open(&cfg.tantivy_dir())?;
    let limit = q.limit.clamp(1, 20);
    let raw_hits = tantivy.search(&q.query, (limit * 6).max(60))?;
    let replaced_externals: HashSet<String> = db.get_superseded_external_uids()?;
    let now = Utc::now();

    let mut ranked: Vec<SearchHit> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for hit in raw_hits {
        if !seen_ids.insert(hit.doc_uid.clone()) {
            continue;
        }
        // Layer / kind filter
        if q.layer == "memory" && hit.doc_kind != "memory" {
            continue;
        }
        if q.layer == "session" && hit.doc_kind != "session" {
            continue;
        }
        if q.layer == "handoff" && hit.doc_kind != "handoff" {
            continue;
        }
        // Agent filter
        if !q.agent.is_empty() && q.agent != "all" && !hit.agent.eq_ignore_ascii_case(&q.agent) {
            continue;
        }
        // Project filter
        if !q.project.is_empty()
            && !hit
                .project
                .to_lowercase()
                .contains(&q.project.to_lowercase())
        {
            continue;
        }
        // Since filter
        if !q.since.is_empty() && hit.updated_at.as_str() < q.since.as_str() {
            continue;
        }

        let mut layer_w: f32 = match hit.layer.as_str() {
            "L2_card" => 1.55,
            "L1_imported_memory" => 1.15,
            "L1_session_summary" => 1.00,
            "handoff_open" | "handoff_claimed" => 1.45,
            _ => 0.82,
        };
        let mut conf_w: f32 = 1.0;
        let mut confidence = "observed".to_string();
        let mut state = "active".to_string();
        let mut pinned = false;
        let mut final_id = hit.doc_uid.clone();
        let mut title = hit.title.clone();
        let mut summary = hit.body_preview.clone();
        let mut project = hit.project.clone();
        let mut updated_at = hit.updated_at.clone();

        if hit.doc_kind == "memory" {
            // Suppress external mirror if superseded by canonical L2 card
            if !q.include_superseded && replaced_externals.contains(&hit.doc_uid) {
                continue;
            }
            if let Ok(Some(m)) = db.get_memory(&hit.doc_uid) {
                if !q.include_superseded && m.memory_state != "active" {
                    continue;
                }
                if !q.as_of.is_empty() {
                    if !m.valid_from.is_empty() && m.valid_from.as_str() > q.as_of.as_str() {
                        continue;
                    }
                    if !m.valid_until.is_empty() && m.valid_until.as_str() < q.as_of.as_str() {
                        continue;
                    }
                }
                confidence = m.confidence.clone();
                state = m.memory_state.clone();
                pinned = m.pinned;
                title = m.title.clone();
                summary = if !m.summary.is_empty() {
                    m.summary.clone()
                } else {
                    truncate_single_line(&m.content, 220)
                };
                project = if m.scope_projects.is_empty() {
                    "global".to_string()
                } else {
                    m.scope_projects.join("/")
                };
                updated_at = m.updated_at.clone();
                conf_w = match m.confidence.as_str() {
                    "verified" => 1.20,
                    "observed" => 1.00,
                    _ => 0.85,
                };
                if m.pinned {
                    layer_w *= 1.10;
                }
            }
        } else if hit.doc_kind == "session" {
            let suid = hit.doc_uid.trim_start_matches("session:");
            final_id = suid.to_string();
            if let Ok(Some(s)) = db.get_session(suid) {
                if s.is_archived && !q.include_superseded {
                    continue;
                }
                title = s.title;
                project = s.project;
                updated_at = s.updated_at;
                summary = if !s.summary.is_empty() {
                    s.summary
                } else {
                    hit.body_preview
                };
            }
        } else if hit.doc_kind == "handoff" {
            let hid = hit.doc_uid.trim_start_matches("handoff:");
            final_id = hid.to_string();
            if let Ok(Some(h)) = db.get_handoff(hid) {
                if !q.include_superseded && (h.status == "closed" || h.status == "expired") {
                    continue;
                }
                state = h.status;
                title = h.title;
                project = h.project;
                summary = truncate_single_line(&format!("{} -> {}", h.goal, h.next_steps), 220);
                updated_at = h.updated_at;
            }
        }

        let recency_w = recency_weight(&updated_at, now);
        let proj_w = if !q.project.is_empty()
            && project.to_lowercase().contains(&q.project.to_lowercase())
        {
            1.20
        } else {
            1.0
        };

        let score = (hit.bm25_score * layer_w * conf_w * recency_w * proj_w * 100.0).round() / 100.0;
        ranked.push(SearchHit {
            id: final_id,
            kind: hit.doc_kind,
            layer: hit.layer,
            agent: hit.agent,
            project,
            title,
            summary: truncate_single_line(&summary, 240),
            confidence,
            state,
            pinned,
            updated_at,
            score,
        });
    }

    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });

    let total_candidates = ranked.len();
    let truncated = ranked.len() > limit;
    ranked.truncate(limit);

    Ok(SearchResponse {
        api_version: "1.0".to_string(),
        query: q.query.clone(),
        total_candidates,
        truncated,
        hits: ranked,
    })
}

pub fn get_detail(
    cfg: &Config,
    id: &str,
    turn_start: i64,
    turn_limit: i64,
    max_chars: usize,
) -> Result<Option<DetailResponse>> {
    let db = MemoryDb::open(&cfg.db_path())?;
    let cap = max_chars.clamp(500, 16000);
    let clean_id = id.trim();

    // 1. Try handoff
    let hid = clean_id.trim_start_matches("handoff:");
    if let Some(h) = db.get_handoff(hid)? {
        let raw = format!(
            "# Handoff: {} ({})\n- Project: {} | From: {} | Claimed by: {} | Status: {}\n- Session: {} | Expires: {}\n- Touched files: {}\n\n## Goal\n{}\n\n## Done\n{}\n\n## Blockers\n{}\n\n## Next Steps\n{}",
            h.title,
            h.handoff_id,
            h.project,
            h.from_agent,
            if h.claimed_by.is_empty() { "-" } else { &h.claimed_by },
            h.status,
            h.session_ref,
            h.expires_at,
            h.touched_files.join(", "),
            h.goal,
            h.done_summary,
            h.blockers,
            h.next_steps
        );
        let truncated = raw.chars().count() > cap;
        return Ok(Some(DetailResponse {
            api_version: "1.0".to_string(),
            id: h.handoff_id,
            kind: "handoff".to_string(),
            content: truncate_chars(&raw, cap),
            edges: Vec::new(),
            total_turns: None,
            truncated,
        }));
    }

    // 2. Try memory card / imported memory
    if let Some(m) = db.get_memory(clean_id)? {
        db.touch_memory_access(&m.memory_uid);
        let edges = db.list_edges_for(&m.memory_uid)?;
        let raw = format_memory_detail(&m);
        let truncated = raw.chars().count() > cap;
        return Ok(Some(DetailResponse {
            api_version: "1.0".to_string(),
            id: m.memory_uid,
            kind: "memory".to_string(),
            content: truncate_chars(&raw, cap),
            edges,
            total_turns: None,
            truncated,
        }));
    }

    // 3. Try session with turn window
    let suid = clean_id.trim_start_matches("session:");
    if let Some(s) = db.get_session(suid)? {
        let turns = db.get_session_turns(suid, turn_start.max(0), turn_limit.clamp(1, 30))?;
        let mut raw = format!(
            "# Session: {}\n- ID: {} | Agent: {} | Project: {}\n- CWD: {}\n- Period: {} .. {}\n- Turns: {} (showing {}..{})\n- Source: {}\n",
            s.title,
            s.session_uid,
            s.agent,
            s.project,
            s.cwd,
            s.started_at,
            s.updated_at,
            s.turn_count,
            turn_start.max(0),
            turn_start.max(0) + turns.len() as i64,
            s.source_path,
        );
        if !s.touched_files.is_empty() {
            raw.push_str(&format!("- Touched files: {}\n", s.touched_files.join(", ")));
        }
        raw.push('\n');
        for t in &turns {
            raw.push_str(&format!(
                "### Turn #{} [{}] ({})\n{}\n\n",
                t.turn_index, t.role, t.created_at, t.content
            ));
        }
        let truncated = raw.chars().count() > cap;
        return Ok(Some(DetailResponse {
            api_version: "1.0".to_string(),
            id: s.session_uid,
            kind: "session".to_string(),
            content: truncate_chars(&raw, cap),
            edges: Vec::new(),
            total_turns: Some(s.turn_count),
            truncated,
        }));
    }

    Ok(None)
}

fn format_memory_detail(m: &MemoryRecord) -> String {
    format!(
        "# {}\n- UID: {} | Layer: {} | Origin: {} | Category: {}\n- Projects: {} | Confidence: {} | State: {} | Pinned: {}\n- Valid: {} .. {} | Superseded by: {}\n- Source: {}\n- Summary: {}\n\n{}",
        m.title,
        m.memory_uid,
        m.layer,
        m.origin_agent,
        m.category,
        if m.scope_projects.is_empty() { "global".to_string() } else { m.scope_projects.join(", ") },
        m.confidence,
        m.memory_state,
        m.pinned,
        if m.valid_from.is_empty() { "-" } else { &m.valid_from },
        if m.valid_until.is_empty() { "present" } else { &m.valid_until },
        if m.superseded_by.is_empty() { "-" } else { &m.superseded_by },
        m.source_path,
        m.summary,
        m.content
    )
}

fn recency_weight(updated_at: &str, now: DateTime<Utc>) -> f32 {
    if let Ok(dt) = DateTime::parse_from_rfc3339(updated_at) {
        let age = now.signed_duration_since(dt.with_timezone(&Utc));
        if age <= Duration::days(7) {
            return 1.15;
        }
        if age <= Duration::days(30) {
            return 1.05;
        }
    }
    1.0
}
