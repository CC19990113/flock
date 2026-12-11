//! Self-contained, parameterized WorkBuddy (Domestic) & WorkBuddy AI (International)
//! adapter crate for Flock covering all 4 peers (`workbuddy`, `workbuddy_cli`,
//! `workbuddy_ai`, `workbuddy_ai_cli`).
//!
//! Consolidates 100% of WorkBuddy-specific logic into one cohesive crate implementing Flock's
//! core adapter traits:
//! - [`layout`]: single source of truth for `~/.workbuddy` / `~/.workbuddy-ai`,
//!   `WorkBuddy.app` / `WorkBuddy AI.app`, built-in `Electron` + `app.asar.unpacked/cli/bin/codebuddy`
//!   launcher resolution, `ACC_PRODUCT_CONFIG_PATH` snapshot selection, and Zero-Interference guards
//! - [`installer`]: [`WorkBuddyInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//!   for all 4 targets with shared per-variant stash / ref-awareness across `mcp.json` and
//!   `settings.json` (`permissions.allow` via `verify_json_allowlist_zero_interference`)
//! - [`session_log`]: unified Tencent JSONL (`session-meta`, `message`, `function_call`,
//!   `function_call_result`, `reasoning`, `ai-title`) + strictly read-only `workbuddy.db` parser
//! - [`sessiongraph`]: [`WorkBuddySessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//!   for `"workbuddy"` and `"workbuddy_ai"`
//! - [`assets`]: [`WorkBuddyAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//!   with deduplicated shared awareness and host-bound MCP filtering (`weixinpay`, `sheetagent`,
//!   `.app/Contents/`)
//! - [`cli_stream`]: Zero-Interference headless CLI env/arg builder, RAII `--mcp-config` peer
//!   routing, `"Authentication required. Please use /login"` detection, and stream-json parser
//! - [`runtime`]: [`WorkBuddyRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use assets::{WorkBuddyAssetProvider, scan_valid_skill_dirs};
pub use cli_stream::{
    DEFAULT_WORKBUDDY_CLI_TIMEOUT, TempPeerMcpConfig, WORKBUDDY_AUTH_REQUIRED_MARKER,
    WORKBUDDY_FLOCK_MCP_ALLOWED_TOOLS, WORKBUDDY_READONLY_BUILTIN_TOOLS, WorkBuddyCliExec,
    WorkBuddyCliMode, WorkBuddyCliRunOutcome, WorkBuddyStreamParser, WorkBuddyStreamSummary,
    build_workbuddy_args, build_workbuddy_env, format_workbuddy_auth_error, run_workbuddy_cli,
    workbuddy_headless_allowed_tools,
};
pub use installer::{
    FileStashRecord, WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES, WorkBuddyInstallerAdapter,
    WorkBuddySharedStash, build_patched_json_allowlist_bytes,
    build_unpatched_json_allowlist_bytes, classify_workbuddy_processes, json_array_contains_all,
    json_array_contains_any, verify_json_allowlist_zero_interference,
};
pub use layout::{
    WORKBUDDY_AI_HARNESS_ID, WORKBUDDY_AI_CLI_HARNESS_ID, WORKBUDDY_AI_MACOS_BUNDLE_ID,
    WORKBUDDY_CLI_BINARY, WORKBUDDY_CLI_HARNESS_ID, WORKBUDDY_CLI_SCRIPT_REL,
    WORKBUDDY_HARNESS_ID, WORKBUDDY_MACOS_BUNDLE_ID, WORKBUDDY_PRODUCT_CONFIG_REL,
    WorkBuddyCliLauncher, WorkBuddyLayout, WorkBuddyMode, WorkBuddyPeer, WorkBuddyVariant,
    expand_tilde_with_home, is_executable_file, resolve_home_dir_from_env, validate_session_id,
};
pub use runtime::{BusySessionGuard, WorkBuddyRuntimeAdapter};
pub use session_log::{
    ParsedWorkBuddyLog, WorkBuddyDbSessionMeta, WorkBuddyLogEntry, WorkBuddyLogEntryKind,
    WorkBuddyParsedTurn, db_meta_to_parsed_session, decode_workspace_slug,
    extract_work_record_from_workbuddy_log, fallback_title_from_text, open_sqlite_read_only,
    parse_any_timestamp_ms, parse_workbuddy_jsonl, parse_workbuddy_log_file,
    scan_workbuddy_db_sessions, to_parsed_session, workbuddy_fallback_id,
};
pub use sessiongraph::{
    WorkBuddySessionScanner, locate_workbuddy_session_log, scan_workbuddy_sessions,
    scan_workbuddy_sessions_with_layout,
};
