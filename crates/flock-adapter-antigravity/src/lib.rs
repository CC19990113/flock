//! Self-contained, first-class Antigravity harness adapter crate for Flock.
//!
//! Consolidates 100% of Antigravity-specific logic into one cohesive crate implementing
//! Flock's core adapter traits:
//! - [`layout`]: single source of truth for Antigravity paths, binary/app discovery, and Zero-Interference guards
//! - [`summaries_db`]: read-only SQLite `conversation_summaries.db` reader across all 3 `<app_data_dir>` roots + project lookup
//! - [`transcript`]: unified `transcript.jsonl` / `transcript_full.jsonl` parser shared by SessionGraph, WorkRecord, and live Tailer
//! - [`sessiongraph`]: [`AntigravitySessionScanner`] implementing `flock_sessiongraph::SessionSourceScanner`
//! - [`installer`]: [`AntigravityInstallerAdapter`] implementing `flock_installer::HarnessInstallerAdapter`
//! - [`assets`]: [`AntigravityAssetProvider`] implementing `flock_assets::HarnessAssetProvider`
//! - [`cli_stream`]: Zero-Interference `agy` CLI command builder & NDJSON stream parser
//! - [`runtime`]: [`AntigravityRuntimeAdapter`] implementing `flock_core::HarnessRuntimeAdapter`
//! - [`routes`]: axum router (`POST /register-env`, `GET /wait-inbox`, `POST /hook`) and wire types

pub mod assets;
pub mod cli_stream;
pub mod installer;
pub mod layout;
pub mod routes;
pub mod runtime;
pub mod sessiongraph;
pub mod summaries_db;
pub mod transcript;

pub use assets::AntigravityAssetProvider;
pub use cli_stream::{
    AgyCliMode, AgyCliRunOutcome, AgyStreamParser, AgyStreamSummary, DEFAULT_AGY_CLI_TIMEOUT,
    build_agy_args, run_agy_cli,
};
pub use installer::{
    AntigravityAdapterStash, AntigravityInstallerAdapter, classify_antigravity_processes,
    inject_token_into_mcp_config, prepare_mcp_config_for_dest, upsert_query_param,
};
pub use layout::{
    AGY_CLI_BINARY, ANTIGRAVITY_PEER_ID, APP_DATA_DIR_NAMES, AntigravityLayout, DaemonHubCandidate,
    is_forbidden_path, validate_session_id,
};
pub use routes::{
    AntigravityHookLsEnv, AntigravityHookPayload, AntigravityHookRequest, AntigravityHookResponse,
    RegisterAntigravityEnvRequest, SidecarCommand, SidecarCommandResultRequest,
    SidecarNextCommandQuery, SidecarNextCommandResponse, WaitInboxQuery, WaitInboxResponse, router,
};
pub use runtime::{
    AntigravityEnvEntry, AntigravityInbox, AntigravityRegistry, AntigravityRuntimeAdapter,
    AntigravitySidecarBridge, AntigravityTailManager, AntigravityTurnReply, HookSessionState,
    create_conversation, get_conversation, list_conversations,
};
pub use sessiongraph::{AntigravitySessionScanner, ScanFailure, ScanHealth, ScanHealthStatus};
pub use summaries_db::{
    AntigravitySessionOrigin, ConversationSummary, RegisteredAntigravityWorkspace, decode_file_uri,
    detect_session_origin, map_summary_run_state, parse_workspace_uris, read_all_summaries,
    read_registered_workspaces, read_summaries_from_db, read_summaries_from_paths,
    resolve_project_id_for_cwd,
};
pub use transcript::{
    ParsedTranscript, TranscriptEvent, TranscriptEventKind, TranscriptToolCall, TranscriptTurn,
    clean_user_input, event_to_stream_deltas, extract_work_record_from_transcript,
    has_truncated_fields, infer_workspace_from_paths, parse_transcript, parse_transcript_bytes,
    parse_transcript_file, parse_transcript_line,
};
