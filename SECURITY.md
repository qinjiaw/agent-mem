# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| `0.1.x` | Yes |

## Security Architecture

`agent-mem` is designed as a **100% local-first** memory engine:

- **Loopback-Only Web Console**: The built-in HTTP ledger binds strictly to `127.0.0.1:17821`. Do not expose it directly to untrusted networks without an authenticating reverse proxy.
- **Secret Redaction**: Common credential patterns (PEM private keys, `sk-*` API keys, Google `AIza*` keys, GitHub `ghp_*` / `github_pat_*` tokens, Slack tokens, `Bearer` headers, and password/token assignments) are redacted before persistence in `index/mem.db` and `canonical/`.
- **Read-Only Source Ingestion**: External agent logs and SQLite stores are read-only; `agent-mem` never mutates source agent data.
- **Config Backup Before Edits**: `agent-mem install-mcp` creates timestamped `.bak-agent-mem-*` backups before editing MCP configuration files.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, use [GitHub Private Vulnerability Reporting](https://github.com/qinjiaw/agent-mem/security/advisories/new) or contact the maintainer (`@qinjiaw`) privately with steps to reproduce. You can expect an initial response within 72 hours.
