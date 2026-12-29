//! Self-contained, first-class OpenAI Codex CLI adapter crate for Flock.
//!
//! Consolidates 100% of Codex-specific logic into one cohesive crate implementing Flock's core
//! adapter traits:
//! - [`layout`]: single source of truth for `$CODEX_HOME` resolution, cross-platform binary/MSIX/WSL
//!   discovery, `.cmd` shim unwrapping, and Zero-Interference guards
//! - [`installer`]: [`CodexInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//! - [`session_log`]: unified `.jsonl` / `.jsonl.zst` rollout log parser shared by SessionGraph,
//!   WorkRecord extraction, and live runtime metadata
//! - [`sessiongraph`]: [`CodexSessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//! - [`assets`]: [`CodexAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//! - [`cli_stream`]: Zero-Interference `codex exec` / `codex exec resume` command builder,
//!   active-writer `codex queue` fallback, and `--json` NDJSON stream parser
//! - [`app_server`]: bidirectional stdio JSON-RPC `codex app-server` transport answering
//!   server -> client requests (`mcpServer/elicitation/request` for Computer Use, approvals)
//! - [`elicitation`]: MCP elicitation parser + Flock `ElicitationPolicy` evaluator
//! - [`runtime`]: [`CodexRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`

pub mod app_server;
pub mod assets;
pub mod cli_stream;
pub mod elicitation;
pub mod installer;
pub mod layout;
pub mod runtime;
pub mod session_log;
pub mod sessiongraph;

pub use app_server::{
    APP_SERVER_SHUTDOWN_GRACE, AppServerEventMapper, COMPUTER_USE_CONNECTOR_ID,
    CodexAppServerError, CodexAppServerRequest, DEFAULT_APP_SERVER_HANDSHAKE_TIMEOUT,
    DefaultElicitationHandler, ElicitationHandler, ElicitationRequestContext,
    ElicitationResolution, InteractiveApprovalCallback, InteractiveApprovalRequest,
    InteractiveApprovalResponse, METHOD_MCP_ELICITATION_REQUEST, PolicyElicitationHandler,
    ServerRequestReply,
    build_app_server_args, build_initialize_params, build_thread_request, build_turn_start_params,
    elicitation_accept_session_result, elicitation_connector_id, elicitation_decline_result,
    is_computer_use_elicitation, resolve_server_request, resolve_server_request_interactive,
    run_codex_app_server,
};
pub use assets::CodexAssetProvider;
pub use cli_stream::{
    CodexCliMode, CodexCliRunOutcome, CodexStreamParser, CodexStreamSummary,
    DEFAULT_CODEX_CLI_TIMEOUT, DEFAULT_CODEX_QUEUE_TIMEOUT, build_codex_args,
    build_codex_queue_args, is_codex_active_writer_conflict, is_codex_missing_thread_error,
    run_codex_cli,
};
pub use elicitation::{
    ElicitationAction, ElicitationDecision, ParsedElicitationRequest, evaluate_elicitation,
    evaluate_parsed_elicitation, parse_elicitation_request,
};
pub use installer::{CodexAdapterStash, CodexInstallerAdapter, classify_codex_processes};
pub use layout::{
    CHATGPT_CLI_BINARY, CHATGPT_HARNESS_ID, CHATGPT_PEER_ID, CODEX_CLI_BINARY, CODEX_HARNESS_ID,
    CODEX_PEER_ID, CodexLayout, collect_msix_package_sub_dirs, expand_tilde_with_home,
    find_binary_in_dirs, is_absolute_workspace, is_executable_file, is_forbidden_path,
    is_windows_batch_file, msix_package_version_key, normalize_workspace_key,
    parse_reg_query_msix_packages, parse_wsl_list_output, resolve_home_dir_from_env,
    running_wsl_codex_homes, should_probe_wsl, unwrap_windows_cmd_shim, validate_session_id,
};

pub use runtime::{
    BusySessionGuard, CodexRuntimeAdapter, CodexTransportMode, ElicitationHandlerFactory,
};
pub use session_log::{
    CodexLogEntry, CodexLogEntryKind, CodexParsedTurn, ParsedCodexLog, codex_fallback_id,
    extract_work_record_from_codex_log, fallback_title_from_text, is_codex_rollout,
    parse_codex_jsonl, parse_codex_log_bytes, parse_codex_log_file, read_codex_titles,
    to_parsed_session,
};
pub use sessiongraph::{CodexSessionScanner, locate_codex_session_log, scan_codex_sessions};
