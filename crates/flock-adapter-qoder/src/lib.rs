//! Self-contained, first-class Qoder (`Qoder.app` / `QoderCN.app` + headless `qoder` /
//! `qodercli` / `qoderclicn` CLI) bidirectional adapter crate for Flock.
//!
//! Consolidates 100% of Qoder-specific logic into one cohesive crate implementing Flock's core
//! adapter traits:
//! - [`layout`]: single source of truth for `$QODER_CONFIG_DIR` / `$QODER_HOME` / `~/.qoder`
//!   (with graceful fallback to `~/.qoder-cn`), CLI/App discovery, Windows `.cmd`/`.bat` shim
//!   unwrapping, and Zero-Interference forbidden-path guards
//! - [`installer`]: [`QoderInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//!   (surgical JSON patch on `<qoder_home>/settings.json` `mcpServers.flock` only)
//! - [`session_log`]: unified read-only `<qoder_home>/projects/*/*.jsonl` parser shared by
//!   SessionGraph, `WorkRecord` extraction, and live runtime metadata
//! - [`sessiongraph`]: [`QoderSessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//! - [`assets`]: [`QoderAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//! - [`cli_stream`]: Zero-Interference `qoder -p --output-format stream-json` command builder
//!   and tolerant NDJSON stream parser with `flock_send` echo-suppression detection
//! - [`runtime`]: [`QoderRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use assets::QoderAssetProvider;
pub use cli_stream::{
    DEFAULT_QODER_CLI_TIMEOUT, QODER_FLOCK_MCP_ALLOWED_TOOLS, QoderCliMode, QoderCliRunOutcome,
    QoderStreamParser, QoderStreamSummary, build_qoder_args, is_flock_send_tool_name,
    run_qoder_cli, run_qoder_command,
};
pub use flock_installer::guard::verify_json_zero_interference;
pub use installer::{
    QODER_FLOCK_MCP_TOOLS, QODER_MCP_KEY_PATH, QoderAdapterStash, QoderInstallerAdapter,
    build_qoder_mcp_entry, classify_qoder_processes, qoder_mcp_url,
};
pub use layout::{
    QODER_CLI_BINARY, QODER_CLI_BINARY_ALIASES, QODER_DISPLAY_NAME, QODER_HARNESS_ID,
    QODER_MACOS_BUNDLE_IDS, QODER_PEER_ID, QODER_SESSIONGRAPH_DISPLAY_NAME,
    QODER_SESSIONGRAPH_SOURCE_ID, QoderCliCommand, QoderLayout, collect_nvm_node_bin_dirs,
    expand_tilde_with_home, find_binary_in_dirs, is_executable_file, is_forbidden_path,
    is_windows_batch_file, unwrap_windows_cmd_shim, validate_session_id,
};
pub use runtime::{BusySessionGuard, QoderRuntimeAdapter};
pub use session_log::{
    ParsedQoderLog, QoderLogEntry, QoderLogEntryKind, QoderParsedTurn, decode_workspace_slug,
    extract_work_record_from_qoder_log, fallback_title_from_text, normalize_epoch_ms,
    normalize_workspace_path, parse_qoder_jsonl, parse_qoder_log_file, qoder_fallback_id,
    to_parsed_session, workspace_path_key,
};
pub use sessiongraph::{
    QoderSessionScanner, locate_qoder_session_log, locate_qoder_session_log_with_layout,
    scan_qoder_sessions, scan_qoder_sessions_with_layout,
};
