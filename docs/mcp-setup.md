# MCP Setup Guide

`agent-mem` exposes a standard **stdio MCP server** (`JSON-RPC 2.0`, compatible with MCP `2024-11-05` and `2025-03-26`).

---

## Core Connection Parameters

| Field | Value |
|---|---|
| **Server Name** | `agent-mem` |
| **Transport** | `stdio` |
| **Command** | `/path/to/.agent-mem/bin/agent-mem` (always use the absolute path!) |
| **Args** | `["mcp"]` |
| **Env** | None required (optional: `AGENT_MEM_HOME` to override `~/.agent-mem`) |

> **Tip**: GUI applications (Cursor, Claude Desktop, Windsurf, Antigravity) often do not inherit your shell `$PATH`. Always specify the full absolute path to the `agent-mem` binary.

---

## Automatic Setup (macOS / Linux)

For **Codex**, **Claude Code**, **Claude Desktop**, **Antigravity**, and **Gemini CLI**, run:

```bash
agent-mem install-mcp --with-rules
```

This automatically creates timestamped `.bak-agent-mem-*` backups before registering `agent-mem` and optionally appends a compact recall rule to `~/.codex/AGENTS.md` and `~/.claude/CLAUDE.md`.

To cleanly revert:

```bash
agent-mem uninstall-mcp
```

---

## Manual Configuration Templates

### 1. Generic JSON (`mcpServers`)

Applies to **Claude Code** (`~/.claude.json`), **Claude Desktop** (`~/Library/Application Support/Claude/claude_desktop_config.json`), **Antigravity** (`~/.gemini/config/mcp_config.json`), **Gemini CLI** (`~/.gemini/settings.json`), **Cursor** (`~/.cursor/mcp.json`), **Windsurf** (`~/.codeium/windsurf/mcp_config.json`), and **Cline / Roo Code**:

```json
{
  "mcpServers": {
    "agent-mem": {
      "command": "/path/to/.agent-mem/bin/agent-mem",
      "args": ["mcp"]
    }
  }
}
```

Or via Claude Code CLI:

```bash
claude mcp add --scope user agent-mem -- /path/to/.agent-mem/bin/agent-mem mcp
```

### 2. Codex CLI / Codex Desktop (`~/.codex/config.toml`)

```toml
[mcp_servers.agent-mem]
command = "/path/to/.agent-mem/bin/agent-mem"
args = ["mcp"]
```

Or via Codex CLI:

```bash
codex mcp add agent-mem -- /path/to/.agent-mem/bin/agent-mem mcp
```

### 3. OpenCode (`~/.config/opencode/opencode.json`)

```json
{
  "mcp": {
    "agent-mem": {
      "type": "local",
      "command": ["/path/to/.agent-mem/bin/agent-mem", "mcp"],
      "enabled": true
    }
  }
}
```

### 4. VS Code Copilot (`.vscode/mcp.json`)

```json
{
  "servers": {
    "agent-mem": {
      "type": "stdio",
      "command": "/path/to/.agent-mem/bin/agent-mem",
      "args": ["mcp"]
    }
  }
}
```

---

## Recommended Agent Recall Rules

Paste into your Agent's global instructions (`AGENTS.md`, `CLAUDE.md`, `.cursorrules`):

```markdown
## Unified Multi-Agent Memory (`agent-mem` MCP)
- When resuming cross-project/cross-agent work or recalling prior decisions, call `mem_overview` or `mem_search` first, then expand selectively with `mem_get`.
- When persisting a durable cross-agent decision/preference/pattern, call `mem_save` (always include `projects` or `global_scope=true`; keep `pinned=false` unless evergreen).
- When handing off a mid-flight task to another Agent, call `mem_handoff(action="create")` and `close` it once finished.
```

---

## 3-Second Connectivity Check

```bash
printf '%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"check","version":"1"}}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
  | /path/to/.agent-mem/bin/agent-mem mcp
```
