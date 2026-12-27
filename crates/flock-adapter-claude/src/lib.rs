//! Self-contained, first-class Claude (Claude.app + Claude Code CLI) adapter crate for Flock.
//!
//! Consolidates 100% of Claude-specific logic into one cohesive crate implementing Flock's core
//! adapter traits:
//! - [`layout`]: single source of truth for `$CLAUDE_CONFIG_DIR` / `~/.claude`, `~/.claude.json`,
//!   `claude_desktop_config.json`, `Claude.app` / `claude` CLI discovery (including `.cmd` shim
//!   unwrapping and VS Code native binaries), WSL discovery, and Zero-Interference guards
//! - [`installer`]: [`ClaudeInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//!   (patching `~/.claude.json`, `claude_desktop_config.json`, and `~/.claude/settings.json`
//!   permissions while leaving `env`, `theme`, `model`, and `enabledPlugins` untouched)
//! - [`session_log`]: unified `~/.claude/projects/**/*.jsonl` parser shared by SessionGraph,
//!   WorkRecord extraction, and live runtime metadata
//! - [`sessiongraph`]: [`ClaudeSessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//! - [`assets`]: [`ClaudeAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//! - [`cli_stream`]: Zero-Interference `claude -p --output-format stream-json` command builder
//!   and NDJSON stream parser
//! - [`runtime`]: [`ClaudeRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`

pub mod assets;
pub mod cli_stream;
pub mod installer;
mod jsonl;
pub mod layout;
mod message;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;
mod tool_result;
mod workspace;

pub use assets::ClaudeAssetProvider;
pub use cli_stream::{
    CLAUDE_FLOCK_MCP_ALLOWED_TOOLS, CLAUDE_READONLY_BUILTIN_TOOLS, ClaudeCliMode,
    ClaudeCliRunOutcome, ClaudeStreamParser, ClaudeStreamSummary, DEFAULT_CLAUDE_CLI_TIMEOUT,
    build_claude_args, claude_headless_allowed_tools, run_claude_cli,
};
pub use installer::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, ClaudeAdapterStash, ClaudeInstallerAdapter,
    FileStashRecord, build_patched_json_allowlist_bytes, build_unpatched_json_allowlist_bytes,
    classify_claude_processes, json_array_contains_all, json_array_contains_any,
    verify_json_allowlist_zero_interference,
};
pub use layout::{
    CLAUDE_CLI_BINARY, CLAUDE_HARNESS_ID, CLAUDE_MACOS_BUNDLE_ID, CLAUDE_PEER_ID, ClaudeLayout,
    collect_msix_package_sub_dirs, collect_vscode_claude_extension_bin_dirs,
    expand_tilde_with_home, find_binary_in_dirs, is_executable_file, is_forbidden_path,
    is_windows_batch_file, msix_package_version_key, parse_reg_query_msix_packages,
    parse_wsl_list_output, resolve_home_dir_from_env, running_wsl_claude_homes, should_probe_wsl,
    unwrap_windows_cmd_shim, validate_session_id,
};
pub use runtime::{BusySessionGuard, ClaudeRuntimeAdapter};
pub use session_log::{
    ClaudeLogEntry, ClaudeLogEntryKind, ClaudeParsedTurn, ParsedClaudeLog, claude_fallback_id,
    extract_work_record_from_claude_log, fallback_title_from_text, parse_claude_jsonl,
    parse_claude_log_file, to_parsed_session,
};
pub use sessiongraph::{
    ClaudeSessionScanner, locate_claude_session_log, scan_claude_sessions,
};
