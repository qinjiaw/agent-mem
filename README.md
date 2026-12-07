# agent-mem

> **Local-first, single-binary Rust memory & handoff engine that unifies conversation history and durable knowledge across Codex, Claude Code, Claude Desktop, Antigravity, Gemini CLI, Cursor, and any MCP-compatible AI Agent.**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.78%2B-orange.svg)](https://www.rust-lang.org)
[![MCP](https://img.shields.io/badge/Protocol-MCP%20stdio-green.svg)](https://modelcontextprotocol.io)
[![CI](https://github.com/qinjiaw/agent-mem/actions/workflows/ci.yml/badge.svg)](https://github.com/qinjiaw/agent-mem/actions/workflows/ci.yml)

[English](README.md) | [简体中文](README.zh-CN.md)

---

## Why `agent-mem`?

Developers switching between **Codex**, **Claude Code**, **Antigravity**, and **Gemini CLI** hit three recurring problems:

1. **Cross-Agent Amnesia**: Architecture decisions made in Codex are invisible when you switch to Claude Code or Antigravity 5 minutes later.
2. **Quota Handoff Gaps**: Running out of subscription quota mid-task forces painful manual copy-pasting of context into another tool.
3. **Long-Term Memory Entropy**: Unconstrained memory stores accumulate dual-master drift, bloated pinned prompts, broken links, and unclosed handoffs over months of use.

`agent-mem` solves all three in **one ~11 MB zero-dependency native Rust binary**:

- **CQRS Separation (Plain-Text Source of Truth + Disposable Index)**:
  - **Canonical Vault (`~/.agent-mem/canonical/`)**: Human-readable, Git-friendly, **Obsidian-compatible Markdown** (`cards/`, `handoffs/`, `edges.jsonl`, `INDEX.md`, Obsidian `.base` dashboard). Zero vendor lock-in.
  - **Derived Index (`~/.agent-mem/index/`)**: Embedded **SQLite WAL + Tantivy** industrial-grade full-text engine with **bilingual CJK (`jieba-rs` + bigrams) + English** tokenization. Wipe it anytime and run `agent-mem rebuild` to regenerate 100% losslessly.
- **Non-Destructive Read-Only Ingestion**: Incrementally indexes transcripts (including native in-process `.jsonl.zst` decompression for Codex) and existing memories (`claude-mem.db` read-only, Codex rollout summaries, Claude `memory/*.md`) without modifying a single file owned by those tools.
- **Real-Time FSEvents Daemon + Built-In Local Web Ledger**: One lightweight background daemon watches canonical Markdown and Agent session logs via OS file events, exposes a serialized Unix Domain Socket for all MCP clients, and serves an interactive local-only Web Ledger Console at `http://127.0.0.1:17821`.
- **Built-In Anti-Entropy Governance (0-LLM)**:
  - **Write-Time Schema Gate**: Enforces project/global scope attribution, summary length, and automatic secret redaction.
  - **Hard Pin Budget & Decay**: Default `pinned: false`, hard cap of 12 pinned cards (`INDEX.md <= 3,500 chars`), 30-day automatic dormancy demotion.
  - **Ephemeral Handoff State Machine**: `open -> claimed -> closed / expired` with 7-day automatic TTL so handoffs never pollute long-term memory.
  - **Deterministic `lint` & `gc`**: Checks broken `[[wikilinks]]`, missing frontmatter, dangling `superseded_by` references, duplicate titles, and rotates backups/logs with zero LLM cost.
- **First-Class Backup, Cross-Machine Migration & Exit Hatches**: Verified `.amem.tar.zst` bundles with SHA-256 manifests and SQLite Online Backup API, plus one-command export to `jsonl`, `markdown`, or `mem0`.

---

## Architecture

```mermaid
flowchart LR
    subgraph Sources["Read-Only Agent Sources"]
        AG["Antigravity\ntranscript.jsonl + summaries"]
        CX["Codex\n.jsonl / .jsonl.zst + memories"]
        CC["Claude Code\nprojects/*.jsonl + memory/*.md + claude-mem(RO)"]
    end

    subgraph Core["~/.agent-mem/ (Single Rust Binary)"]
        W["FSEvents Watcher + Redaction Pipeline"]
        C["Canonical Vault (Obsidian Markdown)\ncards/ · handoffs/ · edges.jsonl · INDEX.md"]
        I[("Derived Index (Rebuildable)\nSQLite WAL + Tantivy CJK BM25")]
        W --> I
        C <--> I
    end

    subgraph Access["Unified Access Layer"]
        D["agent-memd (UDS Daemon + Web Ledger :17821)"]
        M["agent-mem mcp (Stdio JSON-RPC · 7 Tools)"]
        D --- M
    end

    Sources --> W
    I --- D
    C --- D
    M <--> A1["Codex CLI / App"]
    M <--> A2["Claude Code / Desktop"]
    M <--> A3["Antigravity / Gemini CLI / Cursor"]
```

See [docs/architecture.md](docs/architecture.md) for the full schema, bi-temporal edge model, ranking formula, and Phase 2 embedding extension hooks.

---

## Quick Start

### 1. Build & Install from Source

Requires Rust `1.78+` (`rustup`):

```bash
git clone https://github.com/qinjiaw/agent-mem.git
cd agent-mem
./scripts/install.sh
```

This builds the release binary and installs it to `~/.agent-mem/bin/agent-mem` (symlinked to `~/.local/bin/agent-mem`).

### 2. Run Initial Sync

```bash
agent-mem sync
agent-mem doctor
```

### 3. Connect Your AI Agents (MCP)

Automatically back up existing configs (`.bak`) and register `agent-mem` across detected local Agents (Codex CLI/Desktop, Claude Code CLI, Claude Desktop App, Antigravity App/CLI, Gemini CLI):

```bash
agent-mem install-mcp --with-rules
```

For manual configuration in Cursor, Windsurf, OpenCode, VS Code Copilot, or Cline, see [docs/mcp-setup.md](docs/mcp-setup.md) and [`examples/mcp/`](examples/mcp/).

### 4. Start Real-Time Daemon & Open Web Ledger

```bash
# macOS LaunchAgent (background FSEvents watcher + local Web Console)
agent-mem daemon install-launchagent

# Open interactive Web Ledger Console at http://127.0.0.1:17821
agent-mem ui
```

You can also open `~/.agent-mem/canonical` directly in **Obsidian** as an independent Vault (`INDEX.md`, `记忆控制台.base`, `台账总览.md`). Any edits you make in Obsidian are indexed within ~1.5 seconds.

---

## MCP Tools (7 Tools, Strict Token Budgets)

| Tool | Purpose | Budget / Guardrail |
|---|---|---|
| `mem_overview` | Core `INDEX.md`, active open handoffs (max 3), recent cross-agent sessions & stats | `<= 3,500 chars` |
| `mem_search` | Bilingual Tantivy BM25 search weighted by layer, confidence, recency, project & bi-temporal `as_of` | `<= 20` compact hits |
| `mem_get` | Progressive disclosure: full card (with edges), handoff, or paginated session turns | Default `<= 8,000 chars` |
| `mem_save` | Save/update L2 canonical Markdown card (scope gate, pin cap, secret redaction, `supersede_id`) | Atomic write + instant index |
| `mem_handoff` | Cross-agent task handoff state machine (`create` / `claim` / `close`, 7-day auto-TTL) | Isolated from L2 cards |
| `mem_deprecate` | Bi-temporal soft deprecation (`superseded` / `retired`) or session archiving | Never silently deletes |
| `mem_sync` | Explicit immediate incremental sync (complementing real-time FSEvents) | Typically `< 200ms` |

---

## CLI Reference

```bash
# Search & progressive inspection
agent-mem overview [--project <name>]
agent-mem search "<query>" [--agent codex|claude|antigravity] [--layer memory|session|handoff]
agent-mem show <id> [--turn-start 0 --turn-limit 12]

# Durable memory & task handoffs
agent-mem save --title "..." --category decision --project my-app --summary "..." --content "..."
agent-mem handoff --action create --title "..." --project my-app --from-agent codex --next-steps "..."
agent-mem handoff --action close --id <handoff_id>
agent-mem deprecate <id> --state superseded --superseded-by <new_id>

# Maintenance & anti-entropy governance (0-LLM)
agent-mem lint --report
agent-mem gc
agent-mem doctor
agent-mem rebuild

# Backup, migration & zero-lock-in export
agent-mem backup [--out ~/Desktop/mem.amem.tar.zst]
agent-mem restore <bundle.amem.tar.zst> [--verify-only]
agent-mem export --format jsonl|markdown|mem0 --out /tmp/mem-export

# Daemon, Web Ledger & MCP setup
agent-mem ui
agent-mem daemon status|stop|install-launchagent|uninstall-launchagent
agent-mem install-mcp [--with-rules]
agent-mem uninstall-mcp
```

---

## Cross-Machine Sync & Backup

- **Never sync a live SQLite `.db` file over cloud drives.**
- Sync **only** `~/.agent-mem/canonical/` via a private Git repo or Syncthing; each machine maintains its own local disposable `~/.agent-mem/index/`.
- Or create a verified portable snapshot with `agent-mem backup` and restore on another machine with `agent-mem restore <bundle.amem.tar.zst>`.

---

## Security & Privacy

- **100% Local**: Zero telemetry, zero external network calls, HTTP Web Console binds strictly to `127.0.0.1`.
- **Automatic Secret Redaction**: Common API keys, Bearer tokens, PEM private keys, and password assignments are redacted before persistence.
- **Read-Only Source Adapters**: Source Agent directories are never modified.

See [SECURITY.md](SECURITY.md) for reporting vulnerabilities.

---

## Contributing & License

Contributions (especially new Agent source adapters, Linux systemd helpers, and Phase 2 embedding providers) are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md).

Licensed under the [MIT License](LICENSE).
