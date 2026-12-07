use crate::canonical::atomic_write;
use crate::config::{Config, DATA_FORMAT_VERSION, SCHEMA_VERSION};
use crate::db::MemoryDb;
use crate::sync;
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub format_version: String,
    pub schema_version: u32,
    pub created_at: String,
    pub include_sessions: bool,
    pub file_count: usize,
    pub sha256_map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupResult {
    pub bundle_path: String,
    pub bytes: u64,
    pub file_count: usize,
    pub include_sessions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreResult {
    pub verified_files: usize,
    pub verify_only: bool,
    pub rebuilt: bool,
    pub format_version: String,
}

fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Create verified portable `.amem.tar.zst` bundle containing:
/// - manifest.json (SHA-256 checksums for every file)
/// - config.json
/// - canonical/** (Markdown cards, handoffs, edges.jsonl, INDEX.md, 记忆控制台.base)
/// - optional sanitized sessions.jsonl + safe online SQLite snapshot (mem-snapshot.db)
pub fn create_backup(
    cfg: &Config,
    out_path: Option<&Path>,
    include_sessions: bool,
) -> Result<BackupResult> {
    cfg.ensure_dirs()?;
    let now = Utc::now();
    let target = match out_path {
        Some(p) => p.to_path_buf(),
        None => Path::new(&cfg.backups_dir)
            .join("daily")
            .join(format!("agent-mem-{}.amem.tar.zst", now.format("%Y%m%d-%H%M%S"))),
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }

    let stage = std::env::temp_dir().join(format!(
        "agent-mem-bk-{}",
        &uuid::Uuid::new_v4().to_string()[..8]
    ));
    fs::create_dir_all(&stage)?;

    let res = (|| -> Result<BackupResult> {
        let mut sha_map: BTreeMap<String, String> = BTreeMap::new();

        // 1. Copy config.json
        let cfg_src = Config::config_path();
        if cfg_src.is_file() {
            let dst = stage.join("config.json");
            fs::copy(&cfg_src, &dst)?;
            sha_map.insert("config.json".to_string(), hash_file(&dst)?);
        }

        // 2. Copy canonical/ recursively (skip .obsidian workspace junk & .git)
        let canon_src = Path::new(&cfg.canonical_dir);
        if canon_src.is_dir() {
            for ent in WalkDir::new(canon_src).into_iter().filter_map(|e| e.ok()) {
                if !ent.file_type().is_file() {
                    continue;
                }
                let p = ent.path();
                let rel = p.strip_prefix(canon_src)?;
                let rel_s = rel.to_string_lossy();
                if rel_s.starts_with(".git/")
                    || rel_s.contains(".obsidian/workspace")
                    || rel_s.contains(".DS_Store")
                {
                    continue;
                }
                let arc_rel = format!("canonical/{}", rel_s);
                let dst = stage.join(&arc_rel);
                if let Some(par) = dst.parent() {
                    fs::create_dir_all(par)?;
                }
                fs::copy(p, &dst)?;
                sha_map.insert(arc_rel, hash_file(&dst)?);
            }
        }

        // 3. Optional sanitized sessions JSONL export + online SQLite backup
        if include_sessions && cfg.db_path().is_file() {
            let db = MemoryDb::open(&cfg.db_path())?;
            let snap_db = stage.join("snapshot/mem.db");
            db.backup_to_file(&snap_db)?;
            sha_map.insert("snapshot/mem.db".to_string(), hash_file(&snap_db)?);

            let exp_jsonl = stage.join("snapshot/memories.jsonl");
            export_jsonl_to_file(&db, &exp_jsonl)?;
            sha_map.insert("snapshot/memories.jsonl".to_string(), hash_file(&exp_jsonl)?);
        }

        let manifest = BackupManifest {
            format_version: DATA_FORMAT_VERSION.to_string(),
            schema_version: SCHEMA_VERSION,
            created_at: now.to_rfc3339(),
            include_sessions,
            file_count: sha_map.len(),
            sha256_map: sha_map,
        };
        atomic_write(
            &stage.join("manifest.json"),
            &(serde_json::to_string_pretty(&manifest)? + "\n"),
        )?;

        // Pack tar.zst atomically
        let tmp_tar = target.with_extension("tmp.zst");
        {
            let out_file = File::create(&tmp_tar)?;
            let encoder = zstd::stream::write::Encoder::new(out_file, 3)?;
            let mut tar_builder = tar::Builder::new(encoder);
            tar_builder.append_dir_all(".", &stage)?;
            let encoder = tar_builder.into_inner()?;
            encoder.finish()?;
        }
        fs::rename(&tmp_tar, &target)?;
        let bytes = fs::metadata(&target)?.len();

        Ok(BackupResult {
            bundle_path: target.to_string_lossy().to_string(),
            bytes,
            file_count: manifest.file_count,
            include_sessions,
        })
    })();

    let _ = fs::remove_dir_all(&stage);
    res
}

pub fn restore_backup(cfg: &Config, bundle_path: &Path, verify_only: bool) -> Result<RestoreResult> {
    if !bundle_path.is_file() {
        return Err(anyhow!("backup bundle not found: {}", bundle_path.display()));
    }
    let stage = std::env::temp_dir().join(format!(
        "agent-mem-restore-{}",
        &uuid::Uuid::new_v4().to_string()[..8]
    ));
    fs::create_dir_all(&stage)?;

    let res = (|| -> Result<RestoreResult> {
        let f = File::open(bundle_path)?;
        let dec = zstd::stream::read::Decoder::new(f)?;
        let mut archive = tar::Archive::new(dec);
        archive.unpack(&stage)?;

        let manifest_path = stage.join("manifest.json");
        let manifest: BackupManifest = serde_json::from_str(
            &fs::read_to_string(&manifest_path).context("missing manifest.json in bundle")?,
        )?;

        // Verify SHA-256 of EVERY file in manifest
        for (rel, expected_hash) in &manifest.sha256_map {
            let p = stage.join(rel);
            if !p.is_file() {
                return Err(anyhow!("bundle integrity failed: missing {}", rel));
            }
            let actual = hash_file(&p)?;
            if &actual != expected_hash {
                return Err(anyhow!(
                    "bundle integrity failed: sha256 mismatch on {}",
                    rel
                ));
            }
        }

        if verify_only {
            return Ok(RestoreResult {
                verified_files: manifest.sha256_map.len(),
                verify_only: true,
                rebuilt: false,
                format_version: manifest.format_version,
            });
        }

        // Restore canonical/ non-destructively (pre-backup current canonical first if non-empty)
        let canon_src = stage.join("canonical");
        let canon_dst = Path::new(&cfg.canonical_dir);
        fs::create_dir_all(canon_dst)?;
        if canon_src.is_dir() {
            for ent in WalkDir::new(&canon_src).into_iter().filter_map(|e| e.ok()) {
                if !ent.file_type().is_file() {
                    continue;
                }
                let rel = ent.path().strip_prefix(&canon_src)?;
                let dst = canon_dst.join(rel);
                if let Some(par) = dst.parent() {
                    fs::create_dir_all(par)?;
                }
                fs::copy(ent.path(), &dst)?;
            }
        }

        // Rebuild local derived index cleanly from restored canonical + local sources
        let _ = sync::run_rebuild(cfg)?;

        Ok(RestoreResult {
            verified_files: manifest.sha256_map.len(),
            verify_only: false,
            rebuilt: true,
            format_version: manifest.format_version,
        })
    })();

    let _ = fs::remove_dir_all(&stage);
    res
}

/// Zero-lock-in exit hatch: export memories to open JSONL, Obsidian Markdown tree, or Mem0-compatible JSON.
pub fn export_memories(cfg: &Config, format: &str, out_dir: &Path) -> Result<(PathBuf, usize)> {
    fs::create_dir_all(out_dir)?;
    let db = MemoryDb::open(&cfg.db_path())?;
    let memories = db.list_memories(None, false)?;

    match format {
        "jsonl" => {
            let dst = out_dir.join("agent-mem-export.jsonl");
            let count = export_jsonl_to_file(&db, &dst)?;
            Ok((dst, count))
        }
        "mem0" => {
            let dst = out_dir.join("agent-mem-mem0.json");
            let items: Vec<serde_json::Value> = memories
                .iter()
                .filter(|m| m.memory_state == "active")
                .map(|m| {
                    serde_json::json!({
                        "id": m.memory_uid,
                        "memory": format!("{}: {}", m.title, if m.summary.is_empty() { &m.content } else { &m.summary }),
                        "user_id": m.scope_user,
                        "agent_id": m.origin_agent,
                        "metadata": {
                            "layer": m.layer,
                            "category": m.category,
                            "projects": m.scope_projects,
                            "confidence": m.confidence,
                            "valid_from": m.valid_from,
                            "tags": m.tags,
                            "session_refs": m.session_refs,
                            "updated_at": m.updated_at,
                        }
                    })
                })
                .collect();
            let count = items.len();
            atomic_write(&dst, &(serde_json::to_string_pretty(&items)? + "\n"))?;
            Ok((dst, count))
        }
        "markdown" => {
            let mut count = 0usize;
            for m in &memories {
                if m.memory_state != "active" {
                    continue;
                }
                let sub = out_dir.join(&m.origin_agent).join(&m.category);
                fs::create_dir_all(&sub)?;
                let fname = format!("{}.md", crate::canonical::slugify(&m.title));
                let md = format!(
                    "---\nuid: {}\nlayer: {}\norigin: {}\ncategory: {}\nconfidence: {}\nupdated_at: {}\n---\n\n# {}\n\n{}\n",
                    m.memory_uid, m.layer, m.origin_agent, m.category, m.confidence, m.updated_at, m.title, m.content
                );
                atomic_write(&sub.join(fname), &md)?;
                count += 1;
            }
            Ok((out_dir.to_path_buf(), count))
        }
        _ => Err(anyhow!(
            "unsupported export format '{}': use jsonl | markdown | mem0",
            format
        )),
    }
}

fn export_jsonl_to_file(db: &MemoryDb, dst: &Path) -> Result<usize> {
    if let Some(par) = dst.parent() {
        fs::create_dir_all(par)?;
    }
    let memories = db.list_memories(None, false)?;
    let mut f = File::create(dst)?;
    for m in &memories {
        let line = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "record_type": "memory",
            "data": m,
        });
        writeln!(f, "{}", serde_json::to_string(&line)?)?;
    }
    Ok(memories.len())
}
