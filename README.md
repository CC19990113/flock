# Flock

Flock is a local-first, cross-harness agent communication hub connecting Antigravity IDE, DeepSeek Harness (DSH) Desktop, and future Phase 2 CLI harnesses through a single Rust daemon (`flockd`), Streamable HTTP MCP server, WebSocket adapter bus, and macOS menu bar console.

## Zero-Interference Invariant

Flock manages **communication only**. It never reads, writes, or exposes APIs or fields to alter any harness's model, provider, Magpie proxy, API key, or preset.

- `PeerProfile` contains only routing, capabilities, endpoints, and communication permissions.
- `flock-installer` enforces a byte-for-byte `verify_zero_interference` guard before updating `cordis.patch.yml`, only managing a fenced `# >>> flock-managed >>>` block.
- Antigravity integration installs strictly to `$GEMINI_HOME/config/plugins/flock/` and keeps LS endpoints/CSRF tokens purely in `flockd` memory.

## Workspace Crates

- `crates/flock-core` — Shared domain models, wire protocol DTOs, path/env helpers (`FLOCK_HOME`, `FLOCK_ADDR`, `DSH_HOME`, `GEMINI_HOME`).
- `crates/flock-store` — SQLite WAL + FTS5 persistence, `peers.toml` sync, startup delivery recovery.
- `crates/flock-installer` — Harness detection, atomic backup/apply/rollback, doctor checks, and Zero-Interference guard.
- `crates/flock-hub` — Axum HTTP/REST server, `/mcp` Streamable HTTP MCP server, `/ws/adapter/:peer_id` and `/ws/ui` WebSocket buses, Busy-Aware Idle Delivery Queue, and Antigravity adapter.
- `crates/flock-cli` — `flock` CLI (`daemon`, `status`, `detect`, `apply`, `rollback`, `doctor`, `peers`, `rooms`, `send`, `pause`, `resume`, `agy register-env`, `wait-inbox`).

## Quick Start

```bash
# Run full workspace tests
cargo test --workspace

# Start flockd daemon (default 127.0.0.1:47200)
cargo run -p flock-cli -- daemon

# Detect harnesses & preview installation (dry run)
cargo run -p flock-cli -- detect
cargo run -p flock-cli -- apply all --dry-run
```
