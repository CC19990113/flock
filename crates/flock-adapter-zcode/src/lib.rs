//! Self-contained, first-class ZCode (`ZCode.app` + headless `zcode` / `zcode.cjs`)
//! bidirectional adapter crate for Flock.

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use assets::ZCodeAssetProvider;
pub use cli_stream::{
    DEFAULT_ZCODE_CLI_TIMEOUT, ZCodeCliMode, ZCodeCliRunOutcome, ZCodeStreamParser,
    ZCodeStreamSummary, build_zcode_args, run_zcode_cli,
};
pub use flock_installer::guard::verify_json_zero_interference;
pub use installer::{
    ZCODE_MCP_KEY_PATH, ZCodeAdapterStash, ZCodeInstallerAdapter, build_zcode_mcp_entry,
    classify_zcode_processes,
};
pub use layout::{
    ZCODE_CLI_BINARY, ZCODE_CLI_BINARY_ALIASES, ZCODE_DISPLAY_NAME, ZCODE_HARNESS_ID,
    ZCODE_MACOS_BUNDLE_ID, ZCODE_PEER_ID, ZCODE_SESSIONGRAPH_DISPLAY_NAME,
    ZCODE_SESSIONGRAPH_SOURCE_ID, ZCodeCliCommand, ZCodeLayout, expand_tilde_with_home,
    find_binary_in_dirs, is_bundled_electron_executable, is_executable_file, is_forbidden_path,
    is_windows_batch_file, normalize_workspace_path, resolve_bundle_resources_from_root,
    validate_session_id, workspace_path_key,
};
pub use runtime::{BusySessionGuard, ZCodeRuntimeAdapter};
pub use session_log::{
    ParsedZCodeSessionData, ZCodeDbError, ZCodeDbSession, ZCodeDbSnapshot,
    extract_work_record_from_zcode_db, fallback_title_from_text, load_zcode_session_summaries,
    normalize_epoch_ms, open_sqlite_read_only, read_zcode_db_snapshot,
    read_zcode_db_snapshot_checked, read_zcode_session_data, to_parsed_session,
    unwrap_zcode_db_path, zcode_db_has_session,
};
pub use sessiongraph::{
    ZCodeScanDiagnostic, ZCodeScanReport, ZCodeSessionScanner, locate_zcode_session_db,
    scan_with_health, scan_zcode_sessions, scan_zcode_sessions_with_layout,
};
