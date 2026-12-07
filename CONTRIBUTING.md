# Contributing to `agent-mem`

Thank you for your interest in contributing to `agent-mem`!

---

## Development Setup

1. Install Rust `1.78+` via [rustup](https://rustup.rs).
2. Clone the repository and run the test suite:
   ```bash
   git clone https://github.com/qinjiaw/agent-mem.git
   cd agent-mem
   cargo test
   ```
3. Format and lint before opening a PR:
   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   ```

---

## Adding a New Agent Adapter

Source adapters live in `src/adapters/` and must follow three strict rules:

1. **Strictly Read-Only**: Never modify, lock, or write into any file or database owned by the source Agent. Open external SQLite databases with `MemoryDb::open_readonly(...)`.
2. **Idempotent Incremental Watermarks**: Compute `file_meta_sig` (`mtime_ns`, `file_size`) or monotonic row IDs via `source_watermarks` so repeated syncs skip unchanged inputs in milliseconds.
3. **Redaction & Noise Filtering**: Pass all extracted user/assistant text through `redact::redact_text` / `redact::clean_user_text` and filter out system prompt injections or observer self-loops.

---

## Governance & Compatibility Guidelines

- **No Personal Data**: Never commit personal paths, usernames, API keys, or private Vault names.
- **Isolated Tests**: Tests must use temporary directories via `AGENT_MEM_HOME` and never write to `~/.agent-mem`.
- **Additive-Only Schemas**: Keep Markdown frontmatter, JSONL edges, and SQLite migrations (`schema_migrations`) backward-compatible.
