# Changelog

All notable changes to `agent-mem` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-06

### Added
- **CQRS Dual-Layer Architecture**: Plain-text Obsidian-compatible Canonical Vault (`canonical/` with `cards/`, `handoffs/`, `edges.jsonl`, `INDEX.md`, `记忆控制台.base`, `台账总览.md`) paired with a 100% rebuildable derived index (`SQLite WAL` + `Tantivy`).
- **Bilingual CJK + English Search**: Custom Tantivy tokenizer combining `jieba-rs` search segmentation, 2-char CJK bigrams, and ASCII identifier splitting with multi-factor ranking (layer, confidence, recency, project, bi-temporal `as_of`).
- **Read-Only Multi-Agent Adapters**: Incremental adapters for Antigravity (`transcript.jsonl` + `conversation_summaries.db`), Codex (native in-process `.jsonl` & `.jsonl.zst` + `rollout_summaries`), and Claude Code (`projects/*.jsonl` + `memory/*.md` + read-only `claude-mem.db`).
- **Anti-Entropy Governance (0-LLM)**: Write-time scope & summary gate, secret redaction, 12-pin cap & 30-day dormancy decay, 7-day ephemeral `handoffs` state machine, deterministic `lint`, and `gc`.
- **Single Daemon & Local Web Ledger**: OS file-event watcher (`FSEvents`/`inotify`), UDS request serialization, macOS `LaunchAgent` management, and built-in interactive Web Console (`http://127.0.0.1:17821`) with separate Agent APP and Agent CLI status ledgers.
- **Stdio MCP Server (7 Tools)**: `mem_overview`, `mem_search`, `mem_get`, `mem_save`, `mem_handoff`, `mem_deprecate`, and `mem_sync` with strict character budgets.
- **Backup, Migration & Exit Hatches**: Verified `.amem.tar.zst` bundles with SHA-256 manifests and SQLite Online Backup API, `restore --verify-only`, `rebuild`, and `export` (`jsonl`, `markdown`, `mem0`).
- **Auto-Registration CLI**: `install-mcp` / `uninstall-mcp` supporting Codex, Claude Code, Claude Desktop, Antigravity, and Gemini CLI with automatic `.bak` backups.
