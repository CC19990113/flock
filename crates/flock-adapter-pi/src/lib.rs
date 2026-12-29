//! Self-contained, first-class Pi coding agent (`@earendil-works/pi-coding-agent`)
//! bidirectional adapter crate for Flock.

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod runtime;
mod session_io;
pub mod session_log;
pub mod sessiongraph;
mod workspace;

#[cfg(test)]
mod session_tests;

pub use assets::PiAssetProvider;
pub use cli_stream::{
    DEFAULT_PI_CLI_TIMEOUT, PiCliMode, PiCliRunOutcome, PiStreamParser, PiStreamSummary,
    build_pi_args, is_flock_send_tool_name, run_pi_cli,
};
pub use flock_installer::guard::verify_json_zero_interference;
pub use installer::{
    PI_MCP_KEY_PATH, PiAdapterStash, PiInstallerAdapter, build_pi_mcp_entry, classify_pi_processes,
    pi_mcp_url,
};
pub use layout::{
    PI_CLI_BINARY, PI_CLI_BINARY_ALIASES, PI_DISPLAY_NAME, PI_HARNESS_ID, PI_PEER_ID,
    PI_SESSIONGRAPH_DISPLAY_NAME, PI_SESSIONGRAPH_SOURCE_ID, PiLayout, expand_tilde_with_home,
    find_binary_in_dirs, find_binary_in_dirs_mode, is_executable_file, is_forbidden_path,
    is_windows_batch_file, unwrap_windows_cmd_shim, validate_session_id,
};
pub use runtime::{BusySessionGuard, PiRuntimeAdapter};
pub use session_log::{
    ParsedPiLog, PiLogEntry, PiLogEntryKind, PiParsedTurn, PiSessionHeader, decode_cwd_dir,
    encode_cwd_dir, encode_cwd_dir as encode_pi_cwd_dir, extract_work_record_from_pi_log,
    fallback_title_from_text, normalize_epoch_ms, parse_pi_jsonl, parse_pi_log_file, pi_fallback_id,
    read_pi_session_header, session_dir_from_log_path, to_parsed_session,
};
pub use sessiongraph::{
    LocalPiSessionInfo, PiSessionScanner, list_local_pi_sessions, locate_pi_session_log,
    pick_session_log_file, read_raw_event_from_source, scan_pi_sessions,
    scan_pi_sessions_with_layout, scan_pi_sessions_with_layout_health,
};
