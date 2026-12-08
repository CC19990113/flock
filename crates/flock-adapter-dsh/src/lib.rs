//! Self-contained, first-class DeepSeek Harness (DSH) Desktop adapter crate for Flock.

pub mod assets;
pub mod installer;
pub mod layout;
pub mod session_log;
pub mod sessiongraph;

pub use assets::DshAssetProvider;
pub use installer::{
    DshAdapterStash, DshInstallerAdapter, classify_dsh_processes, is_link_to,
};
pub use layout::{
    DSH_HARNESS_ID, DSH_PEER_ID, DSH_PLUGIN_NAME, DSH_PROFILE_DESKTOP, DshLayout,
    decode_dsh_escapes, decode_dsh_workspace_dir, encode_dsh_session_dir_name, is_forbidden_path,
    validate_session_id,
};
pub use session_log::{
    DshLogEvent, DshLogEventKind, DshParsedTurn, DshSessionHeader, ParsedDshLog,
    extract_work_record_from_dsh_log, fallback_title_from_text, log_version, parse_dsh_jsonl,
    parse_dsh_log_file, parse_dsh_zstd_bytes, to_parsed_session,
};
pub use sessiongraph::{
    DshSessionScanner, locate_dsh_session_log, pick_dsh_log_file, scan_dsh_sessions,
};
