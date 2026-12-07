# Architecture Specification

`agent-mem` follows a **CQRS (Command Query Responsibility Segregation)** and **Hexagonal Ports** design tailored for local-first, multi-agent personal knowledge infrastructure.

---

## 1. Core Principles

1. **Plain-Text Canonical Source of Truth (`canonical/`)**:
   - Durable L2 cards (`cards/{profile,decisions,projects,patterns}/*.md`), ephemeral task handoffs (`handoffs/*.md`), and bi-temporal relation edges (`edges.jsonl`) live as plain text.
   - `canonical/` is directly usable as an independent **Obsidian Vault** (with `INDEX.md`, `记忆控制台.base`, and `台账总览.md`) or tracked in a private Git repository for multi-machine sync.
2. **Disposable Derived Index (`index/`)**:
   - `index/mem.db` (SQLite WAL) and `index/tantivy/` (Tantivy full-text index) are strictly derived caches.
   - Deleting `index/` and running `agent-mem rebuild` regenerates the entire index 100% losslessly from `canonical/` and read-only external agent logs.
3. **Read-Only External Adapters**:
   - Source adapters (`src/adapters/{antigravity,codex,claude}.rs`) never modify files owned by Antigravity, Codex, or Claude Code.
   - External databases (e.g. `claude-mem.db`, `conversation_summaries.db`) are opened strictly with `SQLITE_OPEN_READ_ONLY` and short read transactions.
4. **Single Serialized Daemon + Thin MCP Bridge**:
   - `agent-mem daemon run` holds an OS file watcher (`notify` FSEvents/inotify), debounces updates (~1.5s), serializes writes over a Unix Domain Socket (`runtime/agent-memd.sock`), and serves the local-only Web Ledger on `127.0.0.1:17821`.
   - `agent-mem mcp` delegates over UDS when the daemon is running and falls back transparently to direct SQLite/Tantivy access when offline.

---

## 2. Data Model & Bi-Temporal Graph

### 2.1 Canonical L2 Card Frontmatter

```yaml
---
schema_version: 1
memory_id: mem-decision-example
title: Example Architecture Decision
category: decision            # profile | decision | project | pattern
scope:
  user: alice
  projects: [my-app]          # empty only if global_scope=true or category=profile
origin_agent: codex           # codex | claude | antigravity | user
agents_seen: [codex, claude]
confidence: verified          # verified | observed | inferred
memory_state: active          # active | superseded | retired
pinned: false                 # hard cap: 12 globally
valid_from: 2026-12-06        # bi-temporal validity start
valid_until: ""               # empty = currently valid
created_at: 2026-12-06T12:00:00Z
updated_at: 2026-12-06T12:00:00Z
superseded_by: ""
replaces_external: []         # external memory_uids folded by this canonical card
summary: Crisp <=80 char summary for INDEX.md
session_refs:
  - "codex:01a2..."
tags: [agent-mem, architecture]
---
```

### 2.2 Bi-Temporal Relation Edges (`canonical/edges.jsonl`)

Append-only JSONL ledger tracking `supersedes`, `derived_from`, `relates_to`, `contradicts`, and `replaces_external` edges, indexed into SQLite `memory_edges` for instant traversal in `mem_get`.

### 2.3 Bilingual Tokenization & Ranking Formula

`src/tokenizer.rs` implements `BilingualCjkTokenizer` for Tantivy:
- Chinese/CJK runs are segmented via `jieba-rs` (`cut_for_search`) **plus** overlapping 2-char bigrams for resilient OOV/proper-noun recall.
- ASCII identifiers are lowercased and split on `-` and `_` while preserving the full token.

Search hits are scored as:

$$\text{Score} = \text{BM25} \times W_{\text{layer}} \times W_{\text{confidence}} \times W_{\text{recency}} \times W_{\text{project}}$$

- $W_{\text{layer}}$: `L2_card` (`1.55`) > `handoff_open/claimed` (`1.45`) > `L1_imported_memory` (`1.15`) > `L1_session_summary` (`1.00`) > `L1_session` (`0.82`)
- $W_{\text{confidence}}$: `verified` (`1.20`) > `observed` (`1.00`) > `inferred` (`0.85`)
- $W_{\text{recency}}$: $\le 7\text{d}$ (`1.15`), $\le 30\text{d}$ (`1.05`), older (`1.00`)
- $W_{\text{project}}$: `1.20` when matching the requested project filter

---

## 3. Anti-Entropy Governance (0-LLM)

1. **Write-Time Scope Gate**: Non-profile `mem_save` calls without `projects` or `global_scope=true` are rejected before touching disk.
2. **Hard Pin Cap & Dormancy Decay**: At most 12 active pinned cards (`INDEX.md <= 3,500 chars`). Non-profile pinned cards untouched for >30 days are automatically demoted by `agent-mem gc` (still 100% searchable).
3. **Ephemeral Handoff State Machine**: `open -> claimed -> closed | expired` with 7-day TTL prevents unfinished handoffs from accumulating.
4. **Deterministic Lint (`agent-mem lint`)**: Audits broken `[[wikilinks]]`, duplicate titles, missing/invalid frontmatter, dangling `superseded_by` or edge targets, summary length, and expired handoffs.

---

## 4. Backup, Migration & Phase 2 Compatibility

- **`.amem.tar.zst` Bundles**: Uses SQLite's online `Backup` API + SHA-256 checksums for every archived file (`manifest.json`). `agent-mem restore <bundle> --verify-only` validates integrity without touching local state.
- **Zero-Lock-In Exports**: `agent-mem export --format jsonl | markdown | mem0` converts active/all memories to open formats.
- **Forward Schema Migrations**: `schema_migrations` table tracks sequential DDL upgrades.
- **Phase 2 Semantic Embeddings Hook**: `memory_embeddings` table (keyed by `(item_uid, model_id)`) and `config.embedding` (`provider`, `base_url`, `model`, `dims`) are reserved in `v1` for pluggable local/HTTP `/v1/embeddings` hybrid RRF search without schema or MCP breaking changes.
