//! Self-contained, first-class Kimi Code CLI (`MoonshotAI/kimi-code`) bidirectional adapter
//! crate for Flock.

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

pub use assets::KimiAssetProvider;
pub use cli_stream::{
    DEFAULT_KIMI_CLI_TIMEOUT, KimiCliMode, KimiCliRunOutcome, KimiStreamParser, KimiStreamSummary,
    build_kimi_args, is_flock_send_tool_name, run_kimi_cli,
};
pub use flock_installer::guard::verify_json_zero_interference;
pub use installer::{
    KIMI_MCP_KEY_PATH, KimiAdapterStash, KimiInstallerAdapter, build_kimi_mcp_entry,
    classify_kimi_processes, kimi_mcp_url,
};
pub use layout::{
    KIMI_CLI_BINARY, KIMI_CLI_BINARY_ALIASES, KIMI_DISPLAY_NAME, KIMI_HARNESS_ID, KIMI_PEER_ID,
    KIMI_SESSIONGRAPH_DISPLAY_NAME, KIMI_SESSIONGRAPH_SOURCE_ID, KimiLayout,
    expand_tilde_with_home, find_binary_in_dirs, find_binary_in_dirs_mode, is_executable_file,
    is_forbidden_path, is_windows_batch_file, unwrap_windows_cmd_shim, validate_session_id,
};
pub use runtime::{BusySessionGuard, KimiRuntimeAdapter};
pub use session_log::{
    KimiIndexEntry, KimiLogEntry, KimiLogEntryKind, KimiParsedTurn, KimiSessionState,
    ParsedKimiLog, extract_work_record_from_kimi_log, fallback_title_from_text, kimi_fallback_id,
    normalize_epoch_ms, parse_kimi_jsonl, parse_kimi_log_file, read_kimi_session_index,
    read_kimi_session_state, read_kimi_session_state_with_limits, session_dir_from_log_path,
    to_parsed_session,
};
pub use sessiongraph::{
    KimiSessionScanner, LocalKimiSessionInfo, list_local_kimi_sessions, locate_kimi_session_log,
    pick_session_log_file, scan_kimi_sessions, scan_kimi_sessions_with_layout,
};
