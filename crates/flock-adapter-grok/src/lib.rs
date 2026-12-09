//! Self-contained, first-class Grok Build (formerly Cursor) adapter crate for Flock.
//!
//! Consolidates 100% of Grok Build / Cursor-specific logic into one cohesive crate implementing
//! Flock's core adapter traits:
//! - [`layout`]: single source of truth for `$CURSOR_CONFIG_DIR` / `$XDG_CONFIG_HOME/cursor` /
//!   `~/.cursor`, `$GROK_HOME` / `~/.grok`, `Cursor/User/{globalStorage,workspaceStorage}`,
//!   `Grok Build.app` / `Cursor.app`, `agent` / `cursor-agent` / `grok-build` / `cursor` CLI
//!   discovery, `.cmd` shim unwrapping, and Zero-Interference guards
//! - [`installer`]: [`GrokInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//!   (managing ONLY `mcpServers.flock` in `<cursor_dir>/mcp.json` with `{"type":"http","url":...}`)
//! - [`session_log`]: unified CLI JSONL + strictly read-only GUI `state.vscdb` parser shared by
//!   SessionGraph, WorkRecord extraction, and live runtime metadata
//! - [`sessiongraph`]: [`GrokSessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//! - [`assets`]: [`GrokAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//! - [`cli_stream`]: Zero-Interference `agent -p --output-format stream-json --stream-partial-output`
//!   command builder and NDJSON stream parser (including `tool_call` protobuf-JSON `oneof`)
//! - [`runtime`]: [`GrokRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use assets::GrokAssetProvider;
pub use cli_stream::{
    DEFAULT_GROK_CLI_TIMEOUT, GrokCliMode, GrokCliRunOutcome, GrokStreamParser, GrokStreamSummary,
    build_grok_args, run_grok_cli,
};
pub use installer::{GrokAdapterStash, GrokInstallerAdapter, classify_grok_processes};
pub use layout::{
    GROK_CLI_BINARY, GROK_CLI_BINARY_ALIASES, GROK_DISPLAY_NAME, GROK_HARNESS_ID,
    GROK_MACOS_BUNDLE_ID, GROK_PEER_ID, GrokLayout, expand_tilde_with_home, find_binary_in_dirs,
    is_app_wrapper_binary, is_executable_file, is_forbidden_path, is_windows_batch_file,
    resolve_home_dir_from_env, unwrap_windows_cmd_shim, validate_session_id,
};
pub use runtime::{BusySessionGuard, GrokRuntimeAdapter};
pub use session_log::{
    AcpSessionMeta, GlobalComposerSession, GrokLogEntry, GrokLogEntryKind, GrokParsedTurn,
    ParsedGrokLog, WorkspaceComposerMeta, decode_workspace_slug, extract_work_record_from_grok_log,
    fallback_title_from_text, global_vscdb_has_composer, grok_fallback_id,
    load_acp_session_metadata, open_sqlite_read_only, parse_file_uri, parse_grok_jsonl,
    parse_grok_log_file, read_global_vscdb_composer_log, read_repo_json_cwd, resolve_project_cwd,
    scan_global_vscdb_composers, scan_workspace_storage_composers, to_cursor_workspace_slug,
    to_parsed_session,
};
pub use sessiongraph::{
    GrokSessionScanner, locate_grok_session_log, scan_grok_sessions,
    scan_grok_sessions_with_layout,
};
