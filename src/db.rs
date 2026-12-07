use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{backup::Backup, params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Watermark {
    pub source_key: String,
    pub agent: String,
    pub source_kind: String,
    pub mtime_ns: i64,
    pub file_size: i64,
    pub cursor_value: String,
    pub last_synced_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_uid: String,
    pub agent: String,
    pub external_id: String,
    pub project: String,
    pub cwd: String,
    pub title: String,
    pub summary: String,
    pub source_path: String,
    pub started_at: String,
    pub updated_at: String,
    pub turn_count: i64,
    pub touched_files: Vec<String>,
    pub is_archived: bool,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub id: i64,
    pub session_uid: String,
    pub turn_index: i64,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub memory_uid: String,
    pub layer: String,        // L2_card | L1_imported_memory | L1_session_summary
    pub origin_agent: String, // antigravity | codex | claude | user | multi
    pub category: String,     // profile | decision | project | pattern | observation | summary
    pub scope_user: String,
    pub scope_projects: Vec<String>,
    pub title: String,
    pub summary: String,
    pub content: String,
    pub confidence: String,   // verified | observed | inferred
    pub memory_state: String, // active | superseded | retired
    pub pinned: bool,
    pub valid_from: String,
    pub valid_until: String,
    pub superseded_by: String,
    pub replaces_external: Vec<String>,
    pub tags: Vec<String>,
    pub session_refs: Vec<String>,
    pub source_path: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_accessed_at: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub handoff_id: String,
    pub title: String,
    pub project: String,
    pub from_agent: String,
    pub claimed_by: String,
    pub status: String, // open | claimed | closed | expired
    pub goal: String,
    pub done_summary: String,
    pub blockers: String,
    pub next_steps: String,
    pub touched_files: Vec<String>,
    pub session_ref: String,
    pub source_path: String,
    pub created_at: String,
    pub updated_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeRecord {
    pub edge_id: String,
    pub src_uid: String,
    pub rel_type: String, // supersedes | derived_from | relates_to | contradicts | replaces_external
    pub dst_uid: String,
    pub valid_from: String,
    pub valid_until: String,
    pub origin_agent: String,
    pub note: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbStats {
    pub sessions_total: i64,
    pub sessions_by_agent: Vec<(String, i64)>,
    pub turns_total: i64,
    pub memories_total: i64,
    pub memories_l2_active: i64,
    pub memories_pinned: i64,
    pub memories_imported: i64,
    pub handoffs_open: i64,
    pub handoffs_total: i64,
    pub edges_total: i64,
    pub schema_version: i64,
}

pub struct MemoryDb {
    pub conn: Connection,
}

impl MemoryDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("open sqlite db {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_readonly(path: &Path) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open readonly sqlite {}", path.display()))?;
        let _ = conn.pragma_update(None, "busy_timeout", 2000);
        Ok(conn)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS schema_migrations (
                version     INTEGER PRIMARY KEY,
                name        TEXT NOT NULL,
                applied_at  TEXT NOT NULL
            );
            "#,
        )?;

        let current: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);

        if current < 1 {
            self.conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS source_watermarks (
                    source_key      TEXT PRIMARY KEY,
                    agent           TEXT NOT NULL,
                    source_kind     TEXT NOT NULL,
                    mtime_ns        INTEGER DEFAULT 0,
                    file_size       INTEGER DEFAULT 0,
                    cursor_value    TEXT DEFAULT '',
                    last_synced_at  TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS sessions (
                    session_uid     TEXT PRIMARY KEY,
                    agent           TEXT NOT NULL,
                    external_id     TEXT NOT NULL,
                    project         TEXT NOT NULL,
                    cwd             TEXT DEFAULT '',
                    title           TEXT NOT NULL,
                    summary         TEXT DEFAULT '',
                    source_path     TEXT NOT NULL,
                    started_at      TEXT NOT NULL,
                    updated_at      TEXT NOT NULL,
                    turn_count      INTEGER DEFAULT 0,
                    touched_files   TEXT DEFAULT '[]',
                    is_archived     INTEGER DEFAULT 0,
                    content_hash    TEXT NOT NULL,
                    synced_at       TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_sessions_agent_upd ON sessions(agent, updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_sessions_project_upd ON sessions(project, updated_at DESC);

                CREATE TABLE IF NOT EXISTS turns (
                    id              INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_uid     TEXT NOT NULL REFERENCES sessions(session_uid) ON DELETE CASCADE,
                    turn_index      INTEGER NOT NULL,
                    role            TEXT NOT NULL,
                    content         TEXT NOT NULL,
                    created_at      TEXT DEFAULT '',
                    UNIQUE(session_uid, turn_index)
                );
                CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(session_uid, turn_index);

                CREATE TABLE IF NOT EXISTS memories (
                    memory_uid        TEXT PRIMARY KEY,
                    layer             TEXT NOT NULL,
                    origin_agent      TEXT NOT NULL,
                    category          TEXT NOT NULL,
                    scope_user        TEXT NOT NULL DEFAULT 'default',
                    scope_projects    TEXT DEFAULT '[]',
                    title             TEXT NOT NULL,
                    summary           TEXT DEFAULT '',
                    content           TEXT NOT NULL,
                    confidence        TEXT NOT NULL DEFAULT 'observed',
                    memory_state      TEXT NOT NULL DEFAULT 'active',
                    pinned            INTEGER NOT NULL DEFAULT 0,
                    valid_from        TEXT DEFAULT '',
                    valid_until       TEXT DEFAULT '',
                    superseded_by     TEXT DEFAULT '',
                    replaces_external TEXT DEFAULT '[]',
                    tags_json         TEXT DEFAULT '[]',
                    session_refs      TEXT DEFAULT '[]',
                    source_path       TEXT DEFAULT '',
                    created_at        TEXT NOT NULL,
                    updated_at        TEXT NOT NULL,
                    last_accessed_at  TEXT NOT NULL,
                    content_hash      TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_memories_active ON memories(memory_state, layer, updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_memories_pinned ON memories(pinned, memory_state);

                CREATE TABLE IF NOT EXISTS handoffs (
                    handoff_id      TEXT PRIMARY KEY,
                    title           TEXT NOT NULL,
                    project         TEXT NOT NULL,
                    from_agent      TEXT NOT NULL,
                    claimed_by      TEXT DEFAULT '',
                    status          TEXT NOT NULL DEFAULT 'open',
                    goal            TEXT DEFAULT '',
                    done_summary    TEXT DEFAULT '',
                    blockers        TEXT DEFAULT '',
                    next_steps      TEXT DEFAULT '',
                    touched_files   TEXT DEFAULT '[]',
                    session_ref     TEXT DEFAULT '',
                    source_path     TEXT DEFAULT '',
                    created_at      TEXT NOT NULL,
                    updated_at      TEXT NOT NULL,
                    expires_at      TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_handoffs_status ON handoffs(status, updated_at DESC);

                CREATE TABLE IF NOT EXISTS memory_edges (
                    edge_id         TEXT PRIMARY KEY,
                    src_uid         TEXT NOT NULL,
                    rel_type        TEXT NOT NULL,
                    dst_uid         TEXT NOT NULL,
                    valid_from      TEXT DEFAULT '',
                    valid_until     TEXT DEFAULT '',
                    origin_agent    TEXT DEFAULT '',
                    note            TEXT DEFAULT '',
                    created_at      TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_edges_src ON memory_edges(src_uid, rel_type);
                CREATE INDEX IF NOT EXISTS idx_edges_dst ON memory_edges(dst_uid, rel_type);

                -- Phase 2 embedding table reserved (zero cost while empty)
                CREATE TABLE IF NOT EXISTS memory_embeddings (
                    item_uid        TEXT NOT NULL,
                    item_kind       TEXT NOT NULL,
                    model_id        TEXT NOT NULL,
                    dims            INTEGER NOT NULL,
                    content_hash    TEXT NOT NULL,
                    vector_blob     BLOB NOT NULL,
                    updated_at      TEXT NOT NULL,
                    PRIMARY KEY (item_uid, model_id)
                );
                "#,
            )?;
            self.conn.execute(
                "INSERT INTO schema_migrations (version, name, applied_at) VALUES (1, 'init_v2_1_schema', ?1)",
                params![Utc::now().to_rfc3339()],
            )?;
        }
        Ok(())
    }

    pub fn get_watermark(&self, source_key: &str) -> Result<Option<Watermark>> {
        let mut stmt = self.conn.prepare(
            "SELECT source_key, agent, source_kind, mtime_ns, file_size, cursor_value, last_synced_at
             FROM source_watermarks WHERE source_key = ?1",
        )?;
        let mut rows = stmt.query(params![source_key])?;
        if let Some(r) = rows.next()? {
            Ok(Some(Watermark {
                source_key: r.get(0)?,
                agent: r.get(1)?,
                source_kind: r.get(2)?,
                mtime_ns: r.get(3)?,
                file_size: r.get(4)?,
                cursor_value: r.get(5)?,
                last_synced_at: r.get(6)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn set_watermark(&self, wm: &Watermark) -> Result<()> {
        self.conn.execute(
            "INSERT INTO source_watermarks (source_key, agent, source_kind, mtime_ns, file_size, cursor_value, last_synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(source_key) DO UPDATE SET
                mtime_ns=excluded.mtime_ns,
                file_size=excluded.file_size,
                cursor_value=excluded.cursor_value,
                last_synced_at=excluded.last_synced_at",
            params![
                wm.source_key,
                wm.agent,
                wm.source_kind,
                wm.mtime_ns,
                wm.file_size,
                wm.cursor_value,
                wm.last_synced_at,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_session_with_turns(
        &mut self,
        sess: &SessionRecord,
        turns: &[TurnRecord],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let files_json = serde_json::to_string(&sess.touched_files)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO sessions (
                session_uid, agent, external_id, project, cwd, title, summary,
                source_path, started_at, updated_at, turn_count, touched_files,
                is_archived, content_hash, synced_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
             ON CONFLICT(session_uid) DO UPDATE SET
                project=excluded.project,
                cwd=excluded.cwd,
                title=excluded.title,
                summary=excluded.summary,
                source_path=excluded.source_path,
                started_at=excluded.started_at,
                updated_at=excluded.updated_at,
                turn_count=excluded.turn_count,
                touched_files=excluded.touched_files,
                content_hash=excluded.content_hash,
                synced_at=excluded.synced_at",
            params![
                sess.session_uid,
                sess.agent,
                sess.external_id,
                sess.project,
                sess.cwd,
                sess.title,
                sess.summary,
                sess.source_path,
                sess.started_at,
                sess.updated_at,
                turns.len() as i64,
                files_json,
                if sess.is_archived { 1 } else { 0 },
                sess.content_hash,
                now,
            ],
        )?;
        tx.execute(
            "DELETE FROM turns WHERE session_uid = ?1",
            params![sess.session_uid],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO turns (session_uid, turn_index, role, content, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for t in turns {
                stmt.execute(params![
                    sess.session_uid,
                    t.turn_index,
                    t.role,
                    t.content,
                    t.created_at
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_memory(&self, m: &MemoryRecord) -> Result<()> {
        let projects_json = serde_json::to_string(&m.scope_projects)?;
        let replaces_json = serde_json::to_string(&m.replaces_external)?;
        let tags_json = serde_json::to_string(&m.tags)?;
        let refs_json = serde_json::to_string(&m.session_refs)?;
        self.conn.execute(
            "INSERT INTO memories (
                memory_uid, layer, origin_agent, category, scope_user, scope_projects,
                title, summary, content, confidence, memory_state, pinned,
                valid_from, valid_until, superseded_by, replaces_external,
                tags_json, session_refs, source_path, created_at, updated_at,
                last_accessed_at, content_hash
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)
             ON CONFLICT(memory_uid) DO UPDATE SET
                layer=excluded.layer,
                origin_agent=excluded.origin_agent,
                category=excluded.category,
                scope_user=excluded.scope_user,
                scope_projects=excluded.scope_projects,
                title=excluded.title,
                summary=excluded.summary,
                content=excluded.content,
                confidence=excluded.confidence,
                memory_state=excluded.memory_state,
                pinned=excluded.pinned,
                valid_from=excluded.valid_from,
                valid_until=excluded.valid_until,
                superseded_by=excluded.superseded_by,
                replaces_external=excluded.replaces_external,
                tags_json=excluded.tags_json,
                session_refs=excluded.session_refs,
                source_path=excluded.source_path,
                updated_at=excluded.updated_at,
                content_hash=excluded.content_hash",
            params![
                m.memory_uid,
                m.layer,
                m.origin_agent,
                m.category,
                m.scope_user,
                projects_json,
                m.title,
                m.summary,
                m.content,
                m.confidence,
                m.memory_state,
                if m.pinned { 1 } else { 0 },
                m.valid_from,
                m.valid_until,
                m.superseded_by,
                replaces_json,
                tags_json,
                refs_json,
                m.source_path,
                m.created_at,
                m.updated_at,
                m.last_accessed_at,
                m.content_hash,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_handoff(&self, h: &HandoffRecord) -> Result<()> {
        let files_json = serde_json::to_string(&h.touched_files)?;
        self.conn.execute(
            "INSERT INTO handoffs (
                handoff_id, title, project, from_agent, claimed_by, status,
                goal, done_summary, blockers, next_steps, touched_files,
                session_ref, source_path, created_at, updated_at, expires_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
             ON CONFLICT(handoff_id) DO UPDATE SET
                title=excluded.title,
                project=excluded.project,
                from_agent=excluded.from_agent,
                claimed_by=excluded.claimed_by,
                status=excluded.status,
                goal=excluded.goal,
                done_summary=excluded.done_summary,
                blockers=excluded.blockers,
                next_steps=excluded.next_steps,
                touched_files=excluded.touched_files,
                session_ref=excluded.session_ref,
                source_path=excluded.source_path,
                updated_at=excluded.updated_at,
                expires_at=excluded.expires_at",
            params![
                h.handoff_id,
                h.title,
                h.project,
                h.from_agent,
                h.claimed_by,
                h.status,
                h.goal,
                h.done_summary,
                h.blockers,
                h.next_steps,
                files_json,
                h.session_ref,
                h.source_path,
                h.created_at,
                h.updated_at,
                h.expires_at,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_edge(&self, e: &EdgeRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO memory_edges (edge_id, src_uid, rel_type, dst_uid, valid_from, valid_until, origin_agent, note, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(edge_id) DO UPDATE SET
                rel_type=excluded.rel_type,
                valid_until=excluded.valid_until,
                note=excluded.note",
            params![
                e.edge_id,
                e.src_uid,
                e.rel_type,
                e.dst_uid,
                e.valid_from,
                e.valid_until,
                e.origin_agent,
                e.note,
                e.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn touch_memory_access(&self, memory_uid: &str) {
        let _ = self.conn.execute(
            "UPDATE memories SET last_accessed_at = ?1 WHERE memory_uid = ?2",
            params![Utc::now().to_rfc3339(), memory_uid],
        );
    }

    pub fn get_memory(&self, uid: &str) -> Result<Option<MemoryRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT memory_uid, layer, origin_agent, category, scope_user, scope_projects,
                    title, summary, content, confidence, memory_state, pinned,
                    valid_from, valid_until, superseded_by, replaces_external,
                    tags_json, session_refs, source_path, created_at, updated_at,
                    last_accessed_at, content_hash
             FROM memories WHERE memory_uid = ?1 OR memory_uid = ?2",
        )?;
        let alt = if uid.starts_with("card:") {
            uid.to_string()
        } else {
            format!("card:{}", uid)
        };
        let mut rows = stmt.query(params![uid, alt])?;
        if let Some(r) = rows.next()? {
            Ok(Some(row_to_memory(r)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_memories(&self, layer: Option<&str>, active_only: bool) -> Result<Vec<MemoryRecord>> {
        let mut sql = String::from(
            "SELECT memory_uid, layer, origin_agent, category, scope_user, scope_projects,
                    title, summary, content, confidence, memory_state, pinned,
                    valid_from, valid_until, superseded_by, replaces_external,
                    tags_json, session_refs, source_path, created_at, updated_at,
                    last_accessed_at, content_hash
             FROM memories WHERE 1=1",
        );
        if let Some(l) = layer {
            sql.push_str(&format!(" AND layer = '{}'", l.replace('\'', "")));
        }
        if active_only {
            sql.push_str(" AND memory_state = 'active'");
        }
        sql.push_str(" ORDER BY pinned DESC, updated_at DESC");
        let mut stmt = self.conn.prepare(&sql)?;
        let mut out = Vec::new();
        let rows = stmt.query_map([], row_to_memory)?;
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_superseded_external_uids(&self) -> Result<std::collections::HashSet<String>> {
        let mut set = std::collections::HashSet::new();
        let mut stmt = self.conn.prepare(
            "SELECT replaces_external FROM memories WHERE layer = 'L2_card' AND memory_state = 'active'",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            if let Ok(raw) = r {
                if let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) {
                    for id in list {
                        set.insert(id);
                    }
                }
            }
        }
        Ok(set)
    }

    pub fn get_session(&self, session_uid: &str) -> Result<Option<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_uid, agent, external_id, project, cwd, title, summary,
                    source_path, started_at, updated_at, turn_count, touched_files,
                    is_archived, content_hash
             FROM sessions WHERE session_uid = ?1",
        )?;
        let mut rows = stmt.query(params![session_uid])?;
        if let Some(r) = rows.next()? {
            Ok(Some(row_to_session(r)?))
        } else {
            Ok(None)
        }
    }

    pub fn get_session_turns(
        &self,
        session_uid: &str,
        start: i64,
        limit: i64,
    ) -> Result<Vec<TurnRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_uid, turn_index, role, content, created_at
             FROM turns WHERE session_uid = ?1 AND turn_index >= ?2
             ORDER BY turn_index ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session_uid, start, limit], |r| {
            Ok(TurnRecord {
                id: r.get(0)?,
                session_uid: r.get(1)?,
                turn_index: r.get(2)?,
                role: r.get(3)?,
                content: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_recent_sessions(
        &self,
        project: Option<&str>,
        agent: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SessionRecord>> {
        let mut sql = String::from(
            "SELECT session_uid, agent, external_id, project, cwd, title, summary,
                    source_path, started_at, updated_at, turn_count, touched_files,
                    is_archived, content_hash
             FROM sessions WHERE is_archived = 0",
        );
        if let Some(p) = project {
            if !p.is_empty() {
                sql.push_str(&format!(
                    " AND LOWER(project) LIKE '%{}%'",
                    p.to_lowercase().replace('\'', "")
                ));
            }
        }
        if let Some(a) = agent {
            if !a.is_empty() && a != "all" {
                sql.push_str(&format!(" AND agent = '{}'", a.replace('\'', "")));
            }
        }
        sql.push_str(&format!(" ORDER BY updated_at DESC LIMIT {}", limit));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_session)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_open_handoffs(&self, project: Option<&str>, limit: usize) -> Result<Vec<HandoffRecord>> {
        let mut sql = String::from(
            "SELECT handoff_id, title, project, from_agent, claimed_by, status,
                    goal, done_summary, blockers, next_steps, touched_files,
                    session_ref, source_path, created_at, updated_at, expires_at
             FROM handoffs WHERE status IN ('open', 'claimed')",
        );
        if let Some(p) = project {
            if !p.is_empty() {
                sql.push_str(&format!(
                    " AND LOWER(project) LIKE '%{}%'",
                    p.to_lowercase().replace('\'', "")
                ));
            }
        }
        sql.push_str(&format!(" ORDER BY updated_at DESC LIMIT {}", limit));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_handoff)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_all_handoffs(&self, limit: usize) -> Result<Vec<HandoffRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT handoff_id, title, project, from_agent, claimed_by, status,
                    goal, done_summary, blockers, next_steps, touched_files,
                    session_ref, source_path, created_at, updated_at, expires_at
             FROM handoffs ORDER BY updated_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_handoff)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_sessions_paged(
        &self,
        agent: Option<&str>,
        project: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<SessionRecord>, i64)> {
        let mut where_clause = String::from("WHERE is_archived = 0");
        if let Some(a) = agent {
            if !a.is_empty() && a != "all" {
                where_clause.push_str(&format!(" AND agent = '{}'", a.replace('\'', "")));
            }
        }
        if let Some(p) = project {
            if !p.is_empty() {
                where_clause.push_str(&format!(
                    " AND LOWER(project) LIKE '%{}%'",
                    p.to_lowercase().replace('\'', "")
                ));
            }
        }
        let total: i64 = self
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM sessions {}", where_clause), [], |r| r.get(0))
            .unwrap_or(0);
        let sql = format!(
            "SELECT session_uid, agent, external_id, project, cwd, title, summary,
                    source_path, started_at, updated_at, turn_count, touched_files,
                    is_archived, content_hash
             FROM sessions {} ORDER BY updated_at DESC LIMIT {} OFFSET {}",
            where_clause,
            limit.clamp(1, 200),
            offset
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_session)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok((out, total))
    }

    pub fn list_memories_paged(
        &self,
        layer: Option<&str>,
        agent: Option<&str>,
        state: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<MemoryRecord>, i64)> {
        let mut where_clause = String::from("WHERE 1=1");
        if let Some(l) = layer {
            if !l.is_empty() && l != "all" {
                where_clause.push_str(&format!(" AND layer = '{}'", l.replace('\'', "")));
            }
        }
        if let Some(a) = agent {
            if !a.is_empty() && a != "all" {
                where_clause.push_str(&format!(" AND origin_agent = '{}'", a.replace('\'', "")));
            }
        }
        if let Some(s) = state {
            if !s.is_empty() && s != "all" {
                where_clause.push_str(&format!(" AND memory_state = '{}'", s.replace('\'', "")));
            }
        }
        let total: i64 = self
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM memories {}", where_clause), [], |r| r.get(0))
            .unwrap_or(0);
        let sql = format!(
            "SELECT memory_uid, layer, origin_agent, category, scope_user, scope_projects,
                    title, summary, content, confidence, memory_state, pinned,
                    valid_from, valid_until, superseded_by, replaces_external,
                    tags_json, session_refs, source_path, created_at, updated_at,
                    last_accessed_at, content_hash
             FROM memories {} ORDER BY CASE WHEN layer='L2_card' THEN 0 ELSE 1 END, pinned DESC, updated_at DESC LIMIT {} OFFSET {}",
            where_clause,
            limit.clamp(1, 200),
            offset
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_memory)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok((out, total))
    }

    pub fn get_handoff(&self, id: &str) -> Result<Option<HandoffRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT handoff_id, title, project, from_agent, claimed_by, status,
                    goal, done_summary, blockers, next_steps, touched_files,
                    session_ref, source_path, created_at, updated_at, expires_at
             FROM handoffs WHERE handoff_id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(r) = rows.next()? {
            Ok(Some(row_to_handoff(r)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_edges_for(&self, uid: &str) -> Result<Vec<EdgeRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT edge_id, src_uid, rel_type, dst_uid, valid_from, valid_until, origin_agent, note, created_at
             FROM memory_edges WHERE src_uid = ?1 OR dst_uid = ?1
             ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![uid], |r| {
            Ok(EdgeRecord {
                edge_id: r.get(0)?,
                src_uid: r.get(1)?,
                rel_type: r.get(2)?,
                dst_uid: r.get(3)?,
                valid_from: r.get(4)?,
                valid_until: r.get(5)?,
                origin_agent: r.get(6)?,
                note: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn archive_session(&self, session_uid: &str) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE sessions SET is_archived = 1 WHERE session_uid = ?1",
            params![session_uid],
        )?;
        Ok(n > 0)
    }

    pub fn stats(&self) -> Result<DbStats> {
        let q_i64 = |sql: &str| -> i64 {
            self.conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
        };
        let mut stmt = self
            .conn
            .prepare("SELECT agent, COUNT(*) FROM sessions GROUP BY agent ORDER BY agent")?;
        let mut by_agent = Vec::new();
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            by_agent.push(r?);
        }
        Ok(DbStats {
            sessions_total: q_i64("SELECT COUNT(*) FROM sessions"),
            sessions_by_agent: by_agent,
            turns_total: q_i64("SELECT COUNT(*) FROM turns"),
            memories_total: q_i64("SELECT COUNT(*) FROM memories"),
            memories_l2_active: q_i64(
                "SELECT COUNT(*) FROM memories WHERE layer='L2_card' AND memory_state='active'",
            ),
            memories_pinned: q_i64(
                "SELECT COUNT(*) FROM memories WHERE layer='L2_card' AND memory_state='active' AND pinned=1",
            ),
            memories_imported: q_i64(
                "SELECT COUNT(*) FROM memories WHERE layer != 'L2_card'",
            ),
            handoffs_open: q_i64(
                "SELECT COUNT(*) FROM handoffs WHERE status IN ('open','claimed')",
            ),
            handoffs_total: q_i64("SELECT COUNT(*) FROM handoffs"),
            edges_total: q_i64("SELECT COUNT(*) FROM memory_edges"),
            schema_version: q_i64("SELECT COALESCE(MAX(version), 0) FROM schema_migrations"),
        })
    }

    /// Safe online SQLite backup even while concurrent readers hold connections.
    pub fn backup_to_file(&self, dst: &Path) -> Result<()> {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if dst.exists() {
            let _ = std::fs::remove_file(dst);
        }
        let mut dst_conn = Connection::open(dst)?;
        let backup = Backup::new(&self.conn, &mut dst_conn)?;
        backup.run_to_completion(200, Duration::from_millis(5), None)?;
        Ok(())
    }

    pub fn integrity_check(&self) -> Result<String> {
        let res: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(res)
    }
}

fn row_to_session(r: &rusqlite::Row) -> rusqlite::Result<SessionRecord> {
    let files_raw: String = r.get(11)?;
    let touched_files = serde_json::from_str(&files_raw).unwrap_or_default();
    let arch: i64 = r.get(12)?;
    Ok(SessionRecord {
        session_uid: r.get(0)?,
        agent: r.get(1)?,
        external_id: r.get(2)?,
        project: r.get(3)?,
        cwd: r.get(4)?,
        title: r.get(5)?,
        summary: r.get(6)?,
        source_path: r.get(7)?,
        started_at: r.get(8)?,
        updated_at: r.get(9)?,
        turn_count: r.get(10)?,
        touched_files,
        is_archived: arch != 0,
        content_hash: r.get(13)?,
    })
}

fn row_to_memory(r: &rusqlite::Row) -> rusqlite::Result<MemoryRecord> {
    let proj_raw: String = r.get(5)?;
    let pinned_i: i64 = r.get(11)?;
    let rep_raw: String = r.get(15)?;
    let tags_raw: String = r.get(16)?;
    let refs_raw: String = r.get(17)?;
    Ok(MemoryRecord {
        memory_uid: r.get(0)?,
        layer: r.get(1)?,
        origin_agent: r.get(2)?,
        category: r.get(3)?,
        scope_user: r.get(4)?,
        scope_projects: serde_json::from_str(&proj_raw).unwrap_or_default(),
        title: r.get(6)?,
        summary: r.get(7)?,
        content: r.get(8)?,
        confidence: r.get(9)?,
        memory_state: r.get(10)?,
        pinned: pinned_i != 0,
        valid_from: r.get(12)?,
        valid_until: r.get(13)?,
        superseded_by: r.get(14)?,
        replaces_external: serde_json::from_str(&rep_raw).unwrap_or_default(),
        tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
        session_refs: serde_json::from_str(&refs_raw).unwrap_or_default(),
        source_path: r.get(18)?,
        created_at: r.get(19)?,
        updated_at: r.get(20)?,
        last_accessed_at: r.get(21)?,
        content_hash: r.get(22)?,
    })
}

fn row_to_handoff(r: &rusqlite::Row) -> rusqlite::Result<HandoffRecord> {
    let files_raw: String = r.get(10)?;
    Ok(HandoffRecord {
        handoff_id: r.get(0)?,
        title: r.get(1)?,
        project: r.get(2)?,
        from_agent: r.get(3)?,
        claimed_by: r.get(4)?,
        status: r.get(5)?,
        goal: r.get(6)?,
        done_summary: r.get(7)?,
        blockers: r.get(8)?,
        next_steps: r.get(9)?,
        touched_files: serde_json::from_str(&files_raw).unwrap_or_default(),
        session_ref: r.get(11)?,
        source_path: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        expires_at: r.get(15)?,
    })
}
