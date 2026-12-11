//! Self-contained, first-class CodeBuddy (`CodeBuddy CN` + `CodeBuddy` International,
//! Desktop App + CLI) adapter crate for Flock.
//!
//! Consolidates 100% of CodeBuddy-specific logic across all 4 peers (`codebuddy_cn`,
//! `codebuddy_cn_cli`, `codebuddy`, `codebuddy_cli`) into one parameterized engine:
//! - [`layout`]: single source of truth for shared `~/.codebuddy/` extension layer vs
//!   `~/.codebuddycn/` / `Application Support/CodeBuddy{, CN}` IDE shells, app/CLI discovery,
//!   dynamic `--cli` capability probe (`CodeBuddy.app` 1.106.1 vs CN 5.0.0 vs standalone `cbc`),
//!   `.cmd` shim unwrapping, and Zero-Interference guards
//! - [`installer`]: [`CodeBuddyInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//!   with shared 4-peer stash coordination across `~/.codebuddy/mcp.json` (`mcpServers.flock`)
//!   and `~/.codebuddy/settings.json` (`permissions.allow` with 9 `mcp__flock__*` tools)
//! - [`session_log`]: unified Tencent JSONL + strictly read-only `codebuddy.db` parser shared by
//!   SessionGraph, WorkRecord extraction, and live runtime metadata
//! - [`sessiongraph`]: [`CodeBuddySessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//!   under unified `source_id = "codebuddy"`
//! - [`assets`]: [`CodeBuddyAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//!   with canonical-path deduplication across the 4 peers
//! - [`cli_stream`]: Zero-Interference `buddycn --cli -- -p --output-format stream-json` /
//!   standalone `-p` command builder, RAII `--mcp-config` guard, and NDJSON stream parser
//! - [`runtime`]: [`CodeBuddyRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use assets::{
    CodeBuddyAssetProvider, discover_valid_skill_dirs, is_supported_codebuddy_mcp_transport,
    is_valid_codebuddy_mcp_server_id, validate_codebuddy_mcp_server_id,
};
pub use cli_stream::{
    CODEBUDDY_FLOCK_MCP_ALLOWED_TOOLS, CODEBUDDY_READONLY_BUILTIN_TOOLS, CodeBuddyCliMode,
    CodeBuddyCliRunOutcome, CodeBuddyStreamParser, CodeBuddyStreamSummary,
    DEFAULT_CODEBUDDY_CLI_TIMEOUT, TempMcpConfigGuard, build_codebuddy_args,
    build_temp_mcp_config_json, codebuddy_headless_allowed_tools,
    extract_session_jsonl_error_detail, run_codebuddy_cli, should_omit_temp_mcp_config,
};
pub use flock_installer::guard::verify_json_zero_interference;
pub use installer::{
    CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES, CodeBuddyInstallerAdapter, CodeBuddySharedStash,
    FileStashRecord, build_codebuddy_mcp_entry, build_patched_json_allowlist_bytes,
    build_unpatched_json_allowlist_bytes, classify_codebuddy_processes, codebuddy_mcp_url,
    json_array_contains_all, json_array_contains_any, verify_json_allowlist_zero_interference,
};
pub use layout::{
    CODEBUDDY_CLI_BINARY, CODEBUDDY_CLI_BINARY_ALIASES, CODEBUDDY_CN_CLI_BINARY,
    CODEBUDDY_CN_MACOS_BUNDLE_ID, CODEBUDDY_MACOS_BUNDLE_ID, CODEBUDDY_SESSIONGRAPH_DISPLAY_NAME,
    CODEBUDDY_SESSIONGRAPH_SOURCE_ID, CodeBuddyChannel, CodeBuddyCliCapability, CodeBuddyLayout,
    CodeBuddyPeer, CodeBuddyVariant, expand_tilde_with_home, find_binary_in_dirs,
    is_executable_file, is_forbidden_path, is_windows_batch_file, probe_cli_capability,
    probe_cli_capability_with_dirs, resolve_home_dir_from_env, unwrap_windows_cmd_shim,
    validate_session_id,
};
pub use runtime::{BusySessionGuard, CodeBuddyRuntimeAdapter};
pub use session_log::{
    CodeBuddyDbConversation, CodeBuddyDbSnapshot, CodeBuddyLogEntry, CodeBuddyLogEntryKind,
    CodeBuddyParsedTurn, ParsedCodeBuddyLog, codebuddy_db_has_conversation, codebuddy_fallback_id,
    decode_workspace_slug, extract_work_record_from_codebuddy_log, fallback_title_from_text,
    open_sqlite_read_only, parse_codebuddy_jsonl, parse_codebuddy_log_file, parse_file_uri,
    read_codebuddy_db_snapshot, to_parsed_session,
};
pub use sessiongraph::{
    CodeBuddySessionScanner, locate_codebuddy_session_log, scan_codebuddy_sessions,
    scan_codebuddy_sessions_with_layout,
};
