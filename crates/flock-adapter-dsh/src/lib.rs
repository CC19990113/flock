//! Self-contained, first-class DeepSeek Harness (DSH) Desktop adapter crate for Flock.
//!
//! Consolidates 100% of DSH-specific logic into one cohesive crate implementing Flock's core
//! adapter traits:
//! - [`layout`]: single source of truth for DSH paths, app discovery, `~XXXX` / `--...--` encoding,
//!   and Zero-Interference guards
//! - [`session_log`]: unified multi-frame zstd JSONL parser shared by SessionGraph and WorkRecord
//!   (supporting `session.v<N>.jsonl.zstd` and legacy `session.jsonl.zstd`)
//! - [`sessiongraph`]: [`DshSessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//! - [`installer`]: [`DshInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//! - [`assets`]: [`DshAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//! - [`runtime`]: [`DshRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter` over
//!   `flock_core::WsAdapterTransport`

pub mod assets;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use assets::DshAssetProvider;
pub use installer::{DshAdapterStash, DshInstallerAdapter, classify_dsh_processes, is_link_to};
pub use layout::{
    DSH_HARNESS_ID, DSH_PEER_ID, DSH_PLUGIN_NAME, DSH_PROFILE_DESKTOP, DshLayout,
    decode_dsh_escapes, decode_dsh_workspace_dir, encode_dsh_session_dir_name, is_forbidden_path,
    validate_session_id,
};
pub use runtime::{DshRuntimeAdapter, InflightGuard, normalize_dsh_timestamp_secs};
pub use session_log::{
    DEFAULT_MAX_DSH_LOG_INPUT_BYTES, DEFAULT_MAX_DSH_LOG_OUTPUT_BYTES, DshLogEvent,
    DshLogEventKind, DshParsedTurn, DshSessionHeader, ParsedDshLog,
    decompress_dsh_zstd_bytes_with_limit, extract_work_record_from_dsh_log,
    fallback_title_from_text, log_version, normalize_dsh_timestamp_millis, parse_dsh_jsonl,
    parse_dsh_jsonl_bytes, parse_dsh_log_file, parse_dsh_log_file_with_limit, parse_dsh_zstd_bytes,
    parse_dsh_zstd_bytes_with_limit, to_parsed_session,
};
pub use sessiongraph::{
    DshScanFailure, DshScanFailureKind, DshScanHealth, DshScanOutcome, DshSessionScanner,
    locate_dsh_session_log, pick_dsh_log_file, scan_dsh_sessions, scan_dsh_sessions_with_health,
};
