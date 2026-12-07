#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
AGENT_MEM_HOME="${AGENT_MEM_HOME:-$HOME/.agent-mem}"
BIN_DIR="$AGENT_MEM_HOME/bin"
LOCAL_BIN="$HOME/.local/bin"

if ! command -v cargo >/dev/null 2>&1; then
  echo "Error: cargo not found. Install Rust 1.78+ from https://rustup.rs" >&2
  exit 1
fi

echo "==> Building agent-mem (release)..."
cargo build --release --manifest-path "$REPO_DIR/Cargo.toml"

mkdir -p "$BIN_DIR" "$LOCAL_BIN"

# Stop running daemon before swapping Mach-O binary on macOS to avoid code-signing SIGKILL
if [ -x "$BIN_DIR/agent-mem" ]; then
  "$BIN_DIR/agent-mem" daemon stop >/dev/null 2>&1 || true
fi

cp "$REPO_DIR/target/release/agent-mem" "$BIN_DIR/agent-mem.new"
chmod +x "$BIN_DIR/agent-mem.new"
mv -f "$BIN_DIR/agent-mem.new" "$BIN_DIR/agent-mem"
ln -sf "$BIN_DIR/agent-mem" "$LOCAL_BIN/agent-mem"

echo "==> Installed: $BIN_DIR/agent-mem"
echo "==> Symlinked: $LOCAL_BIN/agent-mem"
echo "Next steps:"
echo "  1. Ensure $LOCAL_BIN is in your PATH"
echo "  2. Run: agent-mem sync && agent-mem doctor"
echo "  3. Run: agent-mem install-mcp --with-rules"
echo "  4. (macOS) Run: agent-mem daemon install-launchagent && agent-mem ui"
