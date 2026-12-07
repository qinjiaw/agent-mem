# agent-mem

> **本地优先、Rust 单二进制构建的多 Agent 统一记忆与跨端交接引擎——打通 Codex、Claude Code、Claude Desktop、Antigravity、Gemini CLI、Cursor 及任意 MCP 客户端的历史对话与长期记忆。**

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.78%2B-orange.svg)](https://www.rust-lang.org)
[![MCP](https://img.shields.io/badge/Protocol-MCP%20stdio-green.svg)](https://modelcontextprotocol.io)
[![CI](https://github.com/qinjiaw/agent-mem/actions/workflows/ci.yml/badge.svg)](https://github.com/qinjiaw/agent-mem/actions/workflows/ci.yml)

[English](README.md) | [简体中文](README.zh-CN.md)

---

## 核心特性

- **CQRS 事实源与索引分离（零厂商锁定）**：
  - **纯文本事实源（`~/.agent-mem/canonical/`）**：兼容 **Obsidian** 的白盒 Markdown 目录（`cards/`、`handoffs/`、`edges.jsonl`、`INDEX.md`、`记忆控制台.base`），可直接作为独立 Vault 打开或接入私有 Git 跨机同步。
  - **可随时重建的衍生索引（`~/.agent-mem/index/`）**：内嵌 **SQLite WAL + Tantivy** 工业级全文引擎，内置 **`jieba-rs` 中文分词 + CJK Bigram + 英文标识符**双语分词。任何时候删除索引执行 `agent-mem rebuild` 即可 100% 无损重建。
- **三端全量只读收敛（非破坏共存）**：增量读取 Antigravity、Codex（原生进程内解压 `.jsonl.zst`）、Claude Code 会话日志，并兼容只读导入既有记忆（`claude-mem.db`、Codex `rollout_summaries`、Claude `memory/*.md`），绝不改写原工具任何文件。
- **实时守护进程 + 内置 Web 台账控制台**：单个轻量后台进程基于系统文件事件（macOS FSEvents / Linux inotify）实现 1~2 秒级跨端同步，并在 `http://127.0.0.1:17821` 提供零依赖交互式台账（区分展示 **Agent APP** 与 **Agent CLI** 适配状态、全量检索、会话轮次回放、一键备份/体检）。
- **0-LLM 抗熵增治理**：
  - **写时门禁**：强制归属范围（`projects` / `global_scope`）、摘要长度限制与凭据自动脱敏。
  - **Pin 硬上限与自动冷却**：默认不置顶，全局硬上限 12 条（`INDEX.md <= 3,500 字`），30 天未访问自动降级。
  - **跨工具交接状态机（`handoffs/`）**：`open → claimed → closed / expired`（7 天自动 TTL），解决额度用完换工具接力问题，同时杜绝僵尸交接堆积。
  - **确定性 `lint` & `gc`**：零 Token 检查断链 `[[wikilink]]`、元数据缺失、悬空 `superseded_by` 与过期交接。
- **在线备份、跨机迁移与零锁定出口**：支持带 SHA-256 清单与 SQLite 在线备份 API 的 `.amem.tar.zst` 便携包，并支持一键导出为开放 `jsonl`、`markdown` 或 `mem0` 格式。

---

## 快速上手

```bash
# 1. 源码编译并安装单二进制至 ~/.agent-mem/bin/agent-mem（软链至 ~/.local/bin/agent-mem）
git clone https://github.com/qinjiaw/agent-mem.git
cd agent-mem
./scripts/install.sh

# 2. 首轮全量冷启动同步与体检
agent-mem sync
agent-mem doctor

# 3. 自动备份原配置并一键接入本机已安装的 Agent APP & CLI（Codex / Claude / Antigravity / Gemini CLI）
agent-mem install-mcp --with-rules

# 4. 启动后台 FSEvents 守护进程并打开本地 Web 台账（http://127.0.0.1:17821）
agent-mem daemon install-launchagent
agent-mem ui
```

更多客户端（Cursor / Windsurf / OpenCode / VS Code Copilot / Cline）的接入模板见 [docs/mcp-setup.md](docs/mcp-setup.md)，架构细节见 [docs/architecture.md](docs/architecture.md)。

---

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
