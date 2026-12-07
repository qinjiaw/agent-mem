pub mod antigravity;
pub mod claude;
pub mod codex;

use crate::db::{MemoryRecord, SessionRecord, TurnRecord, Watermark};
use chrono::{DateTime, Utc};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

#[derive(Debug, Default)]
pub struct AdapterBatch {
    pub sessions: Vec<(SessionRecord, Vec<TurnRecord>, Watermark)>,
    pub memories: Vec<(MemoryRecord, Watermark)>,
    pub skipped: usize,
    pub errors: Vec<String>,
}

pub fn file_meta_sig(path: &Path) -> Option<(i64, i64, String)> {
    let meta = fs::metadata(path).ok()?;
    let size = meta.len() as i64;
    let mtime = meta.modified().ok()?;
    let dur = mtime.duration_since(UNIX_EPOCH).ok()?;
    let mtime_ns = dur.as_nanos() as i64;
    let dt: DateTime<Utc> = mtime.into();
    Some((mtime_ns, size, dt.to_rfc3339()))
}
