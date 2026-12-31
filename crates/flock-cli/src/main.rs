use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use flock_core::antigravity::{
    AntigravityHookLsEnv, AntigravityHookPayload, AntigravityHookRequest, AntigravityHookResponse,
    RegisterAntigravityEnvRequest, WaitInboxResponse,
};
#[cfg(target_os = "macos")]
use flock_core::launchd_plist_path;
use flock_core::{
    command_log_db_path, federation_config_path, flock_addr, flock_base_url, flock_home,
    load_federation_config, load_or_create_admin_token,
    load_or_create_auth_token, lock_path, logs_dir, now_unix_ms, pid_path, read_admin_token,
    read_auth_token, redact_secrets, sanitize_argv, truncate_utf8_bytes, CommandLogEntry,
    CreateFederationInviteRequest, CreateFederationTokenRequest, CreateRemoteHubRequest,
    FederationListenMode, GoalControlRequest, GoalDetail, GoalTaskReportRequest, GoalTaskStatus,
    HarnessTarget, IrohRelayMode, PairInitiateRequest, RedeemFederationInviteClientRequest,
    SendMessageRequest, SessionStrategy, TargetRoute, UpdateFederationConfigRequest,
    CLOUD_PEER_MINIMAL_SCOPES, COMMAND_LOG_MAX_COMMAND_LINE_BYTES, COMMAND_LOG_MAX_OUTPUT_BYTES,
    DEFAULT_FLOCK_ADDR, FEDERATION_FULL, is_semver_newer, normalize_federation_scopes,
};
use flock_installer::{InstallerAdapterRegistry, InstallerPaths};
use flock_store::{CommandLogStore, FlockStore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use uuid::Uuid;

mod cloud_bridge;
mod database;
mod diagnostics;

mod modules;
mod schedules;
mod webhook;
mod worktree;

static CLI_OUT_CAPTURE: OnceLock<Mutex<String>> = OnceLock::new();

fn record_cli_stdout(line: &str) {
    let lock = CLI_OUT_CAPTURE.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut buf) = lock.lock() {
        if buf.len() > COMMAND_LOG_MAX_OUTPUT_BYTES * 2 {
            return;
        }
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(line);
    }
}

fn take_cli_stdout() -> String {
    let Some(lock) = CLI_OUT_CAPTURE.get() else {
        return String::new();
    };
    let raw = lock
        .lock()
        .map(|mut buf| std::mem::take(&mut *buf))
        .unwrap_or_default();
    truncate_utf8_bytes(&redact_secrets(&raw), COMMAND_LOG_MAX_OUTPUT_BYTES)
}

macro_rules! println {
    () => {{
        ::std::println!();
        record_cli_stdout("");
    }};
    ($($arg:tt)*) => {{
        let __line = format!($($arg)*);
        ::std::println!("{__line}");
        record_cli_stdout(&__line);
    }};
}

#[cfg(not(feature = "bundled-adapters"))]
mod adapters;

const LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;
const LOG_MAX_BACKUPS: usize = 3;
#[cfg(any(target_os = "macos", test))]
const LAUNCHD_LABEL: &str = "ai.flock.daemon";

#[derive(Parser)]
#[command(name = "flock", version, about = "Flock multi-harness communication hub CLI")]
struct Cli {
    /// Override flockd HTTP base URL (defaults to http://$FLOCK_ADDR or http://127.0.0.1:47200)
    #[arg(long, global = true)]
    url: Option<String>,

    /// Output JSON instead of human-readable text
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliTarget {
    All,
    Antigravity,
    #[value(alias = "dsh", alias = "dsh_desktop")]
    DshDesktop,
    #[value(name = "chatgpt", alias = "codex")]
    ChatGpt,
    #[value(
        name = "claude",
        alias = "claude-code",
        alias = "claude_code",
        alias = "claude-desktop",
        alias = "claude_desktop"
    )]
    Claude,
    #[value(
        name = "grok",
        alias = "grok_build",
        alias = "grok-build",
        alias = "cursor",
        alias = "cursor-agent",
        alias = "cursor_agent",
        alias = "agent"
    )]
    Grok,
    #[value(
        name = "codebuddy-cn",
        alias = "codebuddy_cn",
        alias = "codebuddy",
        alias = "code_buddy_cn",
        alias = "code-buddy-cn",
        alias = "codebuddycn",
        alias = "codebuddy_cn_app",
        alias = "codebuddy-cn-app",
        alias = "codebuddy-cn-cli",
        alias = "codebuddy_cn_cli",
        alias = "code_buddy_cn_cli",
        alias = "code-buddy-cn-cli",
        alias = "codebuddycn_cli",
        alias = "codebuddycn-cli",
        alias = "buddycn",
        alias = "buddy-cn",
        alias = "buddy_cn"
    )]
    CodeBuddyCn,
    #[value(
        name = "zcode",
        alias = "zc",
        alias = "z-code",
        alias = "z_code",
        alias = "zcode-cli",
        alias = "zcode_cli"
    )]
    ZCode,
    #[value(
        name = "qoder",
        alias = "qodercli",
        alias = "qoder-cli",
        alias = "qoder_cli",
        alias = "qoderclicn",
        alias = "qoder-cn",
        alias = "qoder_cn"
    )]
    Qoder,
    #[value(
        name = "kimi",
        alias = "kimi-code",
        alias = "kimi_code",
        alias = "kimi-cli",
        alias = "kimi_cli",
        alias = "moonshot"
    )]
    Kimi,
    #[value(
        name = "pi",
        alias = "pi-code",
        alias = "pi_code",
        alias = "pi-agent",
        alias = "pi_agent",
        alias = "pi-coding-agent",
        alias = "pi_coding_agent"
    )]
    Pi,
}

impl From<CliTarget> for HarnessTarget {
    fn from(value: CliTarget) -> Self {
        match value {
            CliTarget::All => HarnessTarget::All,
            CliTarget::Antigravity => HarnessTarget::Antigravity,
            CliTarget::DshDesktop => HarnessTarget::DshDesktop,
            CliTarget::ChatGpt => HarnessTarget::ChatGpt,
            CliTarget::Claude => HarnessTarget::Claude,
            CliTarget::Grok => HarnessTarget::Grok,
            CliTarget::CodeBuddyCn => HarnessTarget::CodeBuddyCn,
            CliTarget::ZCode => HarnessTarget::ZCode,
            CliTarget::Qoder => HarnessTarget::Qoder,
            CliTarget::Kimi => HarnessTarget::Kimi,
            CliTarget::Pi => HarnessTarget::Pi,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    #[cfg(not(feature = "bundled-adapters"))]
    /// Manage optional npm adapter packages
    Adapters { #[command(subcommand)] action: adapters::Action },
    /// Inspect or change this user's local flock.db location.
    Database {
        #[command(subcommand)]
        action: database::Action,
    },
    /// Connect a CloudPull peer to a cloud AI using FLOCK_CLOUD_TOKEN.
    CloudBridge(cloud_bridge::BridgeArgs),
    /// Run a standalone, authenticated blind WSS relay (no local daemon or database)
    Relay {
        /// TLS listen address
        #[arg(long, default_value = "0.0.0.0:443")]
        bind: std::net::SocketAddr,
        /// PEM certificate chain, leaf first
        #[arg(long)]
        cert: PathBuf,
        /// PEM private key for the relay TLS certificate
        #[arg(long)]
        key: PathBuf,
        /// Dedicated relay access token file (64 hex digits)
        #[arg(long)]
        token_file: PathBuf,
    },
    /// Run the flockd HTTP/WebSocket/MCP daemon
    Daemon {
        /// Bind address (defaults to $FLOCK_ADDR or 127.0.0.1:47200)
        #[arg(long)]
        addr: Option<String>,
    },
    /// Manage the background flockd daemon service (launchd / systemd --user / schtasks)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// One-command setup: detect installed AI harnesses, apply Flock configs, start service, and run doctor
    Init {
        /// Non-interactive mode (apply all detected harnesses automatically)
        #[arg(short = 'y', long)]
        yes: bool,
        /// Preview detected harnesses and planned changes without modifying files or starting services
        #[arg(long)]
        dry_run: bool,
        /// Do not install/start the background daemon service
        #[arg(long)]
        no_service: bool,
    },
    /// Open the embedded local Web Console in your default browser (loopback-only)
    #[command(visible_alias = "ui")]
    Web {
        /// Print the one-time bootstrap URL instead of launching a browser
        #[arg(long)]
        no_open: bool,
        /// Fail if the local daemon is not running instead of auto-starting it
        #[arg(long)]
        no_start: bool,
    },
    /// Check for or install the latest standalone flock CLI from GitHub Releases
    SelfUpdate {
        /// Check for a newer version without downloading or replacing the binary
        #[arg(long)]
        check: bool,
    },
    /// Query live flockd daemon status
    Status,
    /// List deliveries with waiting reasons and remote sync status
    Deliveries(DeliveriesArgs),
    /// Detect installed harnesses and Flock integration status
    Detect,
    /// Install/apply Flock adapter wiring for harnesses (Zero-Interference guarded)
    Apply {
        /// Target harness (all, antigravity, dsh/dsh-desktop, chatgpt/codex, claude, grok/cursor, codebuddy-cn/buddycn, zcode/zc, qoder/qodercli, kimi/kimi-code, pi/pi-code/pi-agent/pi-coding-agent)
        #[arg(value_enum, default_value_t = CliTarget::All)]
        target: CliTarget,
        #[arg(long)]
        dry_run: bool,
    },
    /// Roll back Flock adapter wiring from backups
    Rollback {
        /// Target harness (all, antigravity, dsh/dsh-desktop, chatgpt/codex, claude, grok/cursor, codebuddy-cn/buddycn, zcode/zc, qoder/qodercli, kimi/kimi-code, pi/pi-code/pi-agent/pi-coding-agent)
        #[arg(value_enum, default_value_t = CliTarget::All)]
        target: CliTarget,
        #[arg(long)]
        dry_run: bool,
    },
    /// Run installation, backup, and Zero-Interference diagnostics
    Doctor,
    /// List registered Flock peers
    Peers,
    /// List rooms or inspect room message history
    Rooms {
        #[command(subcommand)]
        action: Option<RoomsAction>,
    },
    /// Search Flock room messages (FTS5 + CJK fallback)
    Search(SearchArgs),
    /// Query or index cross-harness SessionGraph history
    Sessiongraph(Box<SessiongraphArgs>),
    /// Send a message to one or more Flock peers
    Send(SendArgs),
    /// Activate global Kill Switch (pauses all outbound deliveries)
    Pause,
    /// Deactivate global Kill Switch (resumes deliveries)
    Resume,
    /// Put flockd into deep sleep (stops sidecars and parks workers until any call arrives)
    Sleep {
        /// Force sleep even if active goals, deliveries, or wait calls exist
        #[arg(long)]
        force: bool,
    },
    /// Wake flockd from deep sleep
    Wake,
    /// View or update idle auto-sleep timeout in minutes (0 = disabled, default 30)
    SleepConfig {
        /// Minutes of inactivity before auto-sleeping (0 disables auto-sleep)
        #[arg(long)]
        minutes: Option<u32>,
    },
    /// Antigravity adapter helpers
    Agy {
        #[command(subcommand)]
        action: AgyAction,
    },
    /// Long-poll wait for incoming batched Flock messages for an Antigravity session
    /// Long-poll wait for incoming Flock messages (Antigravity inbox by session, or any peer by --room)
    WaitInbox {
        #[arg(long, default_value = "antigravity")]
        peer: String,
        #[arg(long, env = "ANTIGRAVITY_CONVERSATION_ID")]
        session: Option<String>,
        #[arg(long)]
        room: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
    },
    /// Manage Flock unified MCP gateway servers and tools
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Manage Flock canonical skills and harness symlinks
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Inspect and control multi-peer Goal DAGs
    Goal {
        #[command(subcommand)]
        action: GoalAction,
    },
    /// Manage Remote Federation (LAN auto-discovery + pairing + tunnel hubs)
    Federation {
        #[command(subcommand)]
        action: FederationAction,
    },
    /// Manage cross-machine workspace projections and isolated sandboxes
    Workspace {
        #[command(subcommand)]
        action: WorkspaceAction,
    },
    /// Manage low-storage copy-on-write git worktrees
    Worktree {
        #[command(subcommand)]
        action: worktree::WorktreeAction,
    },
    /// Manage optional standalone modules (worktree, memory, iroh)
    Module {
        #[command(subcommand)]
        action: modules::ModuleAction,
    },
    /// Manage outbound and inbound webhooks
    Webhook {
        #[command(subcommand)]
        action: webhook::WebhookAction,
    },
    /// Manage scheduled tasks on the Hub
    Schedule {
        #[command(subcommand)]
        action: schedules::ScheduleAction,
    },
}

#[derive(Subcommand)]
enum WorkspaceAction {
    /// Preview files, denied entries, and redacted secret-scan findings without transferring
    Preview {
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        id: Option<String>,
    },
    /// Seed or incrementally sync a local workspace to a paired remote hub
    Seed {
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        hub: String,
        #[arg(long)]
        id: Option<String>,
        /// Confirm initial seed or secret-scan warnings
        #[arg(long)]
        confirm: bool,
        /// Skip synthetic git init baseline in remote sandbox
        #[arg(long)]
        no_git_init: bool,
    },
    /// List projections or inspect a specific projection
    Status { id: Option<String> },
    /// Show diff and conflict preview for a pulled projection candidate
    Diff {
        id: String,
        /// Do not pull latest candidate from remote worker before computing diff
        #[arg(long)]
        cached: bool,
    },
    /// Apply conflict-free candidate diff (backs up pre-images; halts whole batch on any conflict)
    Apply { id: String },
    /// Roll back the most recent applied projection backup
    Rollback { id: String },
    /// Show sandbox root path, blob cache path, and per-projection disk usage
    Storage,
    /// Clean expired sandboxes and unreferenced blob cache entries
    Gc,
    /// Physically delete a projection sandbox directory, record, and unreferenced blobs
    Delete { id: String },
}

#[derive(Subcommand)]
enum FederationAction {
    /// Show federation status, listen mode, LAN URLs, tokens, hubs, and pairing state
    Status,
    /// Enable inbound Remote Federation
    Enable,
    /// Disable inbound Remote Federation
    Disable,
    /// Update local federation configuration
    Config {
        #[arg(long)]
        name: Option<String>,
        /// Listen mode: loopback | lan
        #[arg(long)]
        listen: Option<String>,
        #[arg(long)]
        discoverable: Option<bool>,
        #[arg(long)]
        allow_lan_pairing: Option<bool>,
        #[arg(long)]
        external_url: Option<String>,
        #[arg(long)]
        clear_external_url: bool,
        #[arg(long)]
        allow_any_tunnel_host: Option<bool>,
        #[arg(long)]
        allow_remote_verify_cmd: Option<bool>,
        /// Allow inbound tokens without bound remote_node_id to self-report identity (default: false)
        #[arg(long)]
        allow_unbound_node_identity: Option<bool>,
        /// Comma-separated allowed Host headers (replaces existing list when provided)
        #[arg(long)]
        allowed_hosts: Option<String>,
        /// Enable or disable the embedded Iroh P2P NAT traversal gateway
        #[arg(long)]
        iroh: Option<bool>,
        /// Iroh relay mode: default | custom | disabled
        #[arg(long)]
        iroh_relay_mode: Option<String>,
        /// Custom self-hosted iroh-relay URL (used when --iroh-relay-mode custom)
        #[arg(long)]
        iroh_relay_url: Option<String>,
        /// Clear custom iroh-relay URL
        #[arg(long)]
        clear_iroh_relay_url: bool,
        /// Enable the blind WSS relay (requires $FLOCK_HOME/relay.token)
        #[arg(long, conflicts_with = "clear_relay_url")]
        relay_url: Option<String>,
        /// Disable the blind WSS relay
        #[arg(long)]
        clear_relay_url: bool,
        /// Enable or disable inbound cross-machine workspace projection (default: false)
        #[arg(long)]
        workspace_projection: Option<bool>,
        /// Max single projection size in MiB
        #[arg(long)]
        projection_max_mb: Option<u64>,
        /// Max total sandbox + blob cache disk usage in MiB
        #[arg(long)]
        projection_total_max_mb: Option<u64>,
        /// Idle sandbox TTL in hours
        #[arg(long)]
        projection_ttl_hours: Option<u64>,
        /// Auto-apply conflict-free projection diffs on origin (with pre-apply backups)
        #[arg(long)]
        projection_auto_apply: Option<bool>,
    },
    /// Manage inbound federation bearer tokens
    Token {
        #[command(subcommand)]
        action: FederationTokenAction,
    },
    /// List configured remote hubs
    Hubs,
    /// Manually add a remote hub (http/https, iroh:// or the configured WSS relay + federation token)
    Add {
        #[arg(long)]
        name: String,
        #[arg(long = "hub-url", alias = "remote-url")]
        hub_url: String,
        #[arg(long)]
        token: String,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long = "fallback-url")]
        fallback_urls: Vec<String>,
        #[arg(long)]
        no_auto_sync: bool,
    },
    /// Remove a remote hub
    Remove { id: String },
    /// Test connectivity and latency to a remote hub
    Test { id: String },
    /// Sync remote peers from a remote hub
    Sync { id: String },
    /// List discovered LAN Flock nodes
    Discover,
    /// Initiate consent-based pairing with a target URL (http/https or iroh://<EndpointId>) or discovered node_id
    Pair {
        target: String,
        #[arg(long)]
        prefix: Option<String>,
    },
    /// List incoming and outgoing pairing requests
    Requests,
    /// Approve an incoming LAN pairing request
    Approve { request_id: String },
    /// Reject an incoming LAN pairing request
    Reject { request_id: String },
    /// Create, list, or revoke one-time flock-invite:// connection codes
    Invite {
        #[command(subcommand)]
        action: FederationInviteAction,
    },
    /// Redeem a one-time flock-invite:// connection code for bidirectional federation
    Connect {
        /// One-time invite code (flock-invite://v1/...)
        invite_code: String,
        /// Optional alias prefix for synced remote peers (e.g. win, mac)
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Manage the optional on-demand Iroh P2P NAT traversal module
    Iroh {
        #[command(subcommand)]
        action: FederationIrohAction,
    },
}

#[derive(Subcommand)]
enum FederationInviteAction {
    /// Generate a one-time flock-invite:// connection code
    Create {
        /// Optional human-readable label (e.g. "Office Windows")
        #[arg(long)]
        label: Option<String>,
        /// Validity window in seconds (default: 600)
        #[arg(long, default_value_t = 600)]
        ttl: u64,
    },
    /// List active unconsumed invite codes
    List,
    /// Revoke an active invite code by ID
    Revoke { id: String },
}

#[derive(Subcommand)]
enum FederationIrohAction {
    /// Show Iroh module install state, version, and live endpoint status
    Status,
    /// Download and install the optional flock-iroh-gateway module
    Install,
    /// Upgrade the installed flock-iroh-gateway module to the latest release
    Update,
    /// Uninstall the managed flock-iroh-gateway module
    Uninstall,
}

#[derive(Subcommand)]
enum FederationTokenAction {
    /// List issued inbound tokens (masked)
    List,
    /// Create a new inbound federation token (printed once)
    Create {
        label: String,
        #[arg(long)]
        node_id: Option<String>,
        /// Comma-separated token scopes (e.g. federation:info,cloud:inbox)
        #[arg(long)]
        scopes: Option<String>,
        /// Scope preset: full | cloud-peer
        #[arg(long)]
        preset: Option<String>,
    },
    /// Revoke an inbound federation token by ID
    Revoke { id: String },
}

#[derive(Subcommand)]
enum GoalAction {
    /// Submit a Goal DAG, including optional task loops, from a JSON file
    Create {
        #[arg(long)]
        file: PathBuf,
    },
    /// List Goal DAGs (stdout is UTF-8; Goal/room timestamps are Unix ms, session timestamps are Unix secs)
    List {
        /// Optional status filter: pending_approval | active | paused | needs_attention | completed | failed | cancelled
        #[arg(long)]
        status: Option<String>,
    },
    /// Show details, locks, verify commands, summaries, and lease info for a Goal
    Get {
        goal_id: String,
    },
    /// Approve a pending_approval Goal or a needs_review task (human/admin only)
    Approve {
        goal_id: String,
        #[arg(long)]
        task: Option<String>,
        /// Reject/strip all pending verify_cmd commands and start the Goal without running them
        #[arg(long)]
        skip_verify: bool,
        /// Optional human approval note saved as task summary when overriding a needs_review task
        #[arg(long)]
        note: Option<String>,
    },
    /// Submit an answer to a needs_input task and resume it (supports positional text, --stdin, or --text-file)
    Answer {
        goal_id: String,
        task_id: String,
        /// Answer text (optional when --stdin or --text-file is used)
        text: Option<String>,
        /// Read UTF-8 answer text from stdin (recommended on Windows PowerShell/cmd for multi-line or quoted text)
        #[arg(long)]
        stdin: bool,
        /// Read UTF-8 answer text from a file path
        #[arg(long)]
        text_file: Option<PathBuf>,
    },
    /// Retry a failed or needs_review task in a fresh worker session
    Retry {
        goal_id: String,
        task_id: String,
        /// Optional follow-up instructions for a human-authorized loop restart
        #[arg(long)]
        text: Option<String>,
    },
    /// Extend lease timeout for a running task (callable by assigned worker, origin, or human)
    Renew {
        goal_id: String,
        task_id: String,
        /// Extension duration in seconds (60..=7200; defaults to Goal's lease_timeout_secs)
        #[arg(long)]
        secs: Option<u64>,
    },
    /// Report worker task status (done | continue | needs_input | failed)
    Report {
        task_id: String,
        /// Task outcome: done | continue | needs_input | failed
        #[arg(long)]
        status: String,
        /// Bounded handoff to the next loop round (required for continue)
        #[arg(long)]
        handoff: Option<String>,
        /// Delivery summary or failure reason
        #[arg(long)]
        summary: Option<String>,
        /// Clarification question (for --status needs_input)
        #[arg(long)]
        question: Option<String>,
        /// Optional worker session ID
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Pause dispatching new tasks for a Goal (cascades to active child goals)
    Pause {
        goal_id: String,
    },
    /// Resume a paused Goal (cascades to paused child goals)
    Resume {
        goal_id: String,
    },
    /// Cancel a Goal, abort running workers, release locks, and cascade to child goals
    Cancel {
        goal_id: String,
        #[arg(long)]
        reason: Option<String>,
        /// Read UTF-8 cancellation reason from a file path
        #[arg(long)]
        reason_file: Option<PathBuf>,
    },
    /// Delete a terminal (completed, failed, or cancelled) Goal record and its dedicated room
    Delete {
        goal_id: String,
    },
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Install and bootstrap the ~/Library/LaunchAgents/ai.flock.daemon.plist LaunchAgent
    Install,
    /// Bootout and remove ~/Library/LaunchAgents/ai.flock.daemon.plist
    Uninstall,
    /// Restart the LaunchAgent via launchctl kickstart
    Restart,
    /// Inspect LaunchAgent plist, launchctl state, and daemon /healthz
    Status,
    /// Print recent lines from flockd.log or launchd.log
    Logs {
        #[arg(long, default_value_t = 100)]
        lines: usize,
        #[arg(long)]
        launchd: bool,
    },
}

#[derive(Args)]
struct DeliveriesArgs {
    /// Filter by delivery status (queued, waiting_idle, debouncing, dispatched, remote_waiting, delivered, failed, cancelled)
    #[arg(long)]
    status: Option<String>,
    /// Filter by target peer ID
    #[arg(long)]
    peer: Option<String>,
    /// Filter by room ID
    #[arg(long)]
    room: Option<String>,
    /// Show only non-terminal deliveries (queued, waiting_idle, debouncing, dispatched, remote_waiting)
    #[arg(long)]
    pending: bool,
    /// Maximum deliveries to return
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

#[derive(Subcommand)]
enum RoomsAction {
    List,
    History {
        room_id: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Enable or disable CloudPull opt-in for a peer in a room
    CloudOptIn {
        room_id: String,
        peer_id: String,
        /// Remove the peer from this room's cloud opt-in list
        #[arg(long)]
        off: bool,
    },
}

#[derive(Args)]
struct SearchArgs {
    /// Search query text
    query: String,
    /// Filter to a specific room ID
    #[arg(long)]
    room: Option<String>,
    /// Maximum hits to return
    #[arg(long, default_value_t = 20)]
    limit: usize,
}

#[derive(Subcommand)]
enum SessiongraphAction {
    Search(SessiongraphFilters),
    Recall(SessiongraphFilters),
    Session(SessiongraphFilters),
    Event(SessiongraphFilters),
    Trace(SessiongraphFilters),
    Timeline(SessiongraphFilters),
    Workspaces(SessiongraphFilters),
    Status(SessiongraphFilters),
    Touched(SessiongraphFilters),
    /// Index configured SessionGraph sources
    Index(SessiongraphFilters),
    /// Run SessionGraph maintenance
    Maintenance {
        #[command(subcommand)]
        action: SessiongraphMaintenanceAction,
    },
    /// Manage the SessionGraph memory vault
    Vault {
        #[command(subcommand)]
        action: SessiongraphVaultAction,
    },
    /// Build a compact context for a workspace
    Context {
        #[arg(long)]
        workspace: String,
        /// Token budget sent as max_tokens to the daemon
        #[arg(long, visible_alias = "max-tokens")]
        budget_tokens: Option<usize>,
        /// Prioritize workspace decisions and corrections when space is limited.
        #[arg(long)]
        adaptive: bool,
        /// Optional literal query filter (or topic expansion when --adaptive is set)
        #[arg(long)]
        query: Option<String>,
    },
}

#[derive(Args)]
struct MaintenanceOptions {
    #[arg(long)]
    days: Option<u64>,
    #[arg(long)]
    max_mb: Option<u64>,
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum SessiongraphMaintenanceAction {
    QuickCheck(MaintenanceOptions),
    Vacuum(MaintenanceOptions),
    Prune(MaintenanceOptions),
}

#[derive(Args, serde::Serialize)]
struct VaultListArgs {
    #[arg(long)]
    scope: Option<String>,
    #[arg(long = "type")]
    #[serde(rename = "type")]
    note_type: Option<String>,
    #[arg(long)]
    workspace: Option<String>,
    #[arg(long)]
    query: Option<String>,
    #[arg(long)]
    limit: Option<usize>,
}

#[derive(Subcommand)]
enum SessiongraphVaultAction {
    List(VaultListArgs),
    /// Save a note. Reads UTF-8 from stdin when neither --content nor --file is set.
    Save {
        /// Existing note ID for updates
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value = "global")]
        scope: String,
        #[arg(long = "type", default_value = "reference")]
        note_type: String,
        #[arg(long, visible_alias = "name", default_value = "")]
        title: String,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long, conflicts_with = "file")]
        content: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Delete by ID. Older hubs may ignore --scope.
    Delete {
        id: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Consolidate notes. Hubs without scoped consolidation apply it vault-wide
    /// and may ignore --scope, --workspace and --if-match.
    Consolidate {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        if_match: Option<String>,
    },
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
struct SessiongraphArgs {
    #[command(subcommand)]
    action: Option<SessiongraphAction>,
    /// SessionGraph query or index operation (also available as a subcommand)
    #[arg(long, default_value = "search")]
    op: String,
    #[command(flatten)]
    filters: SessiongraphFilters,
}

fn sessiongraph_kind(value: &str) -> Result<String, String> {
    let kind = value.trim();
    if kind.is_empty() {
        return Err("expected a non-empty event kind".into());
    }
    Ok(kind.to_owned())
}

impl SessiongraphFilters {
    fn source_names(&self) -> impl Iterator<Item = &str> {
        self.sources.iter().map(|s| s.trim()).filter(|s| !s.is_empty())
    }
}

impl SessiongraphArgs {
    fn uses_sync(&self) -> Result<bool> {
        let (op, filters) = self.operation();
        let count = filters.source_names().count();
        anyhow::ensure!(
            filters.sources.is_empty() || count > 0,
            "--source requires a non-empty source"
        );
        if filters.save_setup {
            anyhow::ensure!(op == "index", "--save-setup requires index");
        } else if count <= 1 {
            return Ok(false);
        }
        anyhow::ensure!(op == "index", "Multiple sources require index");
        // Check the query representation so explicit false and zero are not lost.
        let payload = build_sessiongraph_payload(self);
        if let Some((key, _)) = payload.as_object().unwrap().iter().find(|(key, value)| {
            !matches!(key.as_str(), "operation" | "source" | "force") && !value.is_null()
        }) {
            anyhow::bail!("index /sync does not support the {key} filter");
        }
        Ok(true)
    }

    fn operation(&self) -> (&str, &SessiongraphFilters) {
        use SessiongraphAction::*;
        match &self.action {
            None => (&self.op, &self.filters),
            Some(Search(a)) => ("search", a),
            Some(Recall(a)) => ("recall", a),
            Some(Session(a)) => ("session", a),
            Some(Event(a)) => ("event", a),
            Some(Trace(a)) => ("trace", a),
            Some(Timeline(a)) => ("timeline", a),
            Some(Workspaces(a)) => ("workspaces", a),
            Some(Status(a)) => ("status", a),
            Some(Touched(a)) => ("touched", a),
            Some(Index(a)) => ("index", a),
            Some(Maintenance { .. }) => ("maintenance", &self.filters),
            Some(Vault { .. }) => ("vault", &self.filters),
            Some(Context { .. }) => ("context", &self.filters),
        }
    }
}

#[derive(Args)]
struct SessiongraphFilters {
    /// Query string (required for "search" and "recall")
    query: Option<String>,
    /// Search mode ("cards" delegates search to recall)
    #[arg(long)]
    mode: Option<String>,
    /// Session ID or prefix
    #[arg(long)]
    session: Option<String>,
    /// Workspace path filter
    #[arg(long)]
    workspace: Option<String>,
    /// Filter by source. For index, repeat or separate sources with commas.
    #[arg(long = "source", visible_alias = "sources", value_delimiter = ',')]
    sources: Vec<String>,
    /// Maximum results to return
    #[arg(long)]
    limit: Option<usize>,
    /// Pagination offset
    #[arg(long)]
    offset: Option<usize>,
    /// Event sequence number (for event/trace)
    #[arg(long)]
    seq: Option<i64>,
    /// Anchor sequence number for bounded window retrieval (session op)
    #[arg(long)]
    around_seq: Option<i64>,
    /// Inclusive start sequence number (session op)
    #[arg(long)]
    start_seq: Option<i64>,
    /// Inclusive end sequence number (session op)
    #[arg(long)]
    end_seq: Option<i64>,
    /// Number of conversation turns around --around-seq (session op)
    #[arg(long)]
    window_turns: Option<usize>,
    /// Fold heavy tool payloads in session entries (server default: true)
    #[arg(long, conflicts_with = "no_fold_tools")]
    fold_tools: bool,
    /// Disable folding of heavy tool payloads in session entries (sends fold_tools: false)
    #[arg(long, conflicts_with = "fold_tools")]
    no_fold_tools: bool,
    /// Maximum UTF-8 character budget for session entries
    #[arg(long)]
    max_chars: Option<usize>,
    /// Force full re-index (when --op index)
    #[arg(long)]
    force: bool,
    /// Persist the selected sources via setup/sync (index only)
    #[arg(long)]
    save_setup: bool,
    /// Filter recall results to chunks with error signals. Omit to leave unfiltered.
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    has_errors: Option<bool>,
    /// Filter recall results to chunks touching this file path or basename
    #[arg(long)]
    file: Option<String>,
    /// Exclusive upper sequence bound for upward session pagination (use prevSeq from previous response)
    #[arg(long)]
    before_seq: Option<i64>,
    /// Federation node scope ("all", "local", or hub prefix/ID)
    #[arg(long)]
    node: Option<String>,
    /// Inclusive lower timestamp bound in milliseconds
    #[arg(long, alias = "since")]
    after: Option<i64>,
    /// Inclusive upper timestamp bound in milliseconds
    #[arg(long, alias = "until")]
    before: Option<i64>,
    /// Event kinds (including session_link), repeatable or comma-separated
    #[arg(long, value_delimiter = ',', value_parser = sessiongraph_kind)]
    kinds: Vec<String>,
    /// Explicitly enable or disable session deduplication
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    dedupe_by_session: Option<bool>,
    #[arg(long)]
    window_before: Option<usize>,
    #[arg(long)]
    window_after: Option<usize>,
    #[arg(long)]
    depth: Option<usize>,
    #[arg(long)]
    max_snippet_chars: Option<usize>,
}

#[derive(Args)]
struct SendArgs {
    /// Target peer ID (repeatable, e.g. antigravity, dsh, chatgpt, claude, grok, codebuddy_cn, zcode, qoder, kimi, pi)
    #[arg(long = "to", required = true)]
    targets: Vec<String>,
    /// Sender peer ID (defaults to "human")
    #[arg(long)]
    from: Option<String>,
    /// Sender session/conversation ID
    #[arg(long)]
    from_session: Option<String>,
    /// Room ID to post into
    #[arg(long)]
    room: Option<String>,
    /// Optional concise conversation title for the room
    #[arg(long)]
    room_title: Option<String>,
    /// Existing target session ID (sets Existing session strategy)
    #[arg(long)]
    session: Option<String>,
    /// Create a new target session (sets New session strategy)
    #[arg(long)]
    new_session: bool,
    /// Title when --new-session is used
    #[arg(long)]
    title: Option<String>,
    /// Working directory when --new-session is used
    #[arg(long)]
    cwd: Option<String>,
    /// Optional per-invocation model override (never modifies local config files)
    #[arg(long)]
    model: Option<String>,
    /// Reply-to message ID
    #[arg(long)]
    reply_to: Option<String>,
    /// Message content
    #[arg(long)]
    content: Option<String>,
    /// Positional message content if --content is omitted
    #[arg(trailing_var_arg = true)]
    message: Vec<String>,
}

#[derive(Subcommand)]
enum AgyAction {
    /// Register current Antigravity conversation LS endpoint & CSRF token in flockd memory
    RegisterEnv {
        #[arg(long, env = "ANTIGRAVITY_CONVERSATION_ID")]
        conversation_id: String,
        #[arg(long, env = "ANTIGRAVITY_LS_ADDRESS")]
        ls_address: String,
        #[arg(long, env = "ANTIGRAVITY_CSRF_TOKEN")]
        csrf_token: String,
        #[arg(long, env = "ANTIGRAVITY_PROJECT_ID")]
        project_id: Option<String>,
    },
    /// Handle an Antigravity lifecycle hook event (SessionStart, PreInvocation, Stop); strictly fail-open
    Hook {
        /// Hook event name (SessionStart, PreInvocation, Stop); inferred from stdin JSON if omitted
        #[arg(long)]
        event: Option<String>,
    },
}

#[derive(Subcommand)]
enum McpAction {
    /// List managed MCP servers
    List,
    /// Scan harness configs for unmanaged MCP servers
    Scan,
    /// Adopt an unmanaged MCP server from a harness into Flock's library
    Adopt {
        id: String,
        #[arg(long)]
        from: String,
        /// Comma-separated list of enabled peers
        #[arg(long)]
        peers: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Roll back adopted MCP server(s) to original harness configs
    Rollback {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Enable or disable a peer's access to a managed MCP server
    Toggle {
        id: String,
        #[arg(long)]
        peer: String,
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        #[arg(long, conflicts_with = "enable")]
        disable: bool,
    },
    /// Refresh cached tool definitions for a managed MCP server
    Refresh { id: String },
    /// Call a tool on a managed MCP server through the Flock gateway
    Call {
        server: String,
        tool: String,
        /// JSON arguments string (defaults to {})
        #[arg(long)]
        args: Option<String>,
    },
    /// List auto-detected external & custom MCP scan sources
    Sources,
    /// Add a custom read-only MCP config file to scan
    AddSource {
        path: String,
        #[arg(long)]
        label: String,
    },
    /// Remove a custom MCP scan source by ID
    RemoveSource { id: String },
}

#[derive(Subcommand)]
enum SkillAction {
    /// List managed Flock skills
    List,
    /// Scan harness skill directories for unmanaged skills
    Scan,
    /// Adopt an unmanaged skill from a harness into Flock's canonical skill store
    Adopt {
        id: String,
        #[arg(long)]
        from: String,
        /// Comma-separated list of enabled peers
        #[arg(long)]
        peers: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Roll back adopted skill(s) to original harness directories/symlinks
    Rollback {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Enable or disable a peer's symlink access to a managed skill
    Toggle {
        id: String,
        #[arg(long)]
        peer: String,
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        #[arg(long, conflicts_with = "enable")]
        disable: bool,
    },
    /// Import a local skill folder or SKILL.md file into Flock's canonical skill store
    Import {
        path: String,
        #[arg(long)]
        id: Option<String>,
        /// Comma-separated list of enabled peers
        #[arg(long)]
        peers: Option<String>,
    },
    /// List auto-detected external & custom Skill scan sources
    Sources,
    /// Add a custom read-only Skill directory to scan
    AddSource {
        path: String,
        #[arg(long)]
        label: String,
    },
    /// Remove a custom Skill scan source by ID
    RemoveSource { id: String },
}

struct RotatingState {
    file: Option<File>,
    current_size: u64,
}

struct RotatingFileWriter {
    path: PathBuf,
    max_bytes: u64,
    max_backups: usize,
    inner: Mutex<RotatingState>,
}

impl RotatingFileWriter {
    fn new(path: PathBuf, max_bytes: u64, max_backups: usize) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let current_size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            max_bytes: max_bytes.max(1024),
            max_backups,
            inner: Mutex::new(RotatingState {
                file: Some(file),
                current_size,
            }),
        })
    }

    fn rotate_locked(&self, state: &mut RotatingState) -> std::io::Result<()> {
        state.file = None;
        if self.max_backups > 0 {
            let oldest = backup_log_path(&self.path, self.max_backups);
            if oldest.exists() {
                let _ = std::fs::remove_file(&oldest);
            }
            for idx in (1..self.max_backups).rev() {
                let src = backup_log_path(&self.path, idx);
                let dst = backup_log_path(&self.path, idx + 1);
                if src.exists() {
                    let _ = std::fs::rename(&src, &dst);
                }
            }
            if self.path.exists() {
                let first_backup = backup_log_path(&self.path, 1);
                let _ = std::fs::rename(&self.path, &first_backup);
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        state.file = Some(file);
        state.current_size = 0;
        Ok(())
    }

    fn write_bytes(&self, buf: &[u8]) -> std::io::Result<usize> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("log mutex poisoned"))?;
        if state.current_size > 0 && state.current_size + (buf.len() as u64) > self.max_bytes {
            self.rotate_locked(&mut state)?;
        }
        if state.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            state.current_size = file.metadata().map(|m| m.len()).unwrap_or(0);
            state.file = Some(file);
        }
        let file = state.file.as_mut().expect("log file opened");
        let n = file.write(buf)?;
        state.current_size = state.current_size.saturating_add(n as u64);
        Ok(n)
    }

    fn flush_inner(&self) -> std::io::Result<()> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("log mutex poisoned"))?;
        if let Some(ref mut file) = state.file {
            file.flush()?;
        }
        Ok(())
    }
}

fn backup_log_path(base: &Path, index: usize) -> PathBuf {
    PathBuf::from(format!("{}.{index}", base.display()))
}

struct LocalChronoTimer;

impl tracing_subscriber::fmt::time::FormatTime for LocalChronoTimer {
    fn format_time(&self, w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        write!(
            w,
            "{}",
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z")
        )
    }
}

fn init_logging(is_daemon: bool) {
    let filter =
        std::env::var("RUST_LOG").unwrap_or_else(|_| "flock=info,flock_hub=info".to_string());
    if is_daemon {
        diagnostics::init(filter);
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_timer(LocalChronoTimer)
        .with_writer(std::io::stderr)
        .try_init();
}

fn cli_worker_peer() -> Option<String> {
    std::env::var("FLOCK_WORKER_PEER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("human"))
}

fn resolve_cli_auth_token() -> Option<String> {
    if let Ok(tok) = std::env::var("FLOCK_ADMIN_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let home = flock_home();
    // Spawned Flock peer workers inherit FLOCK_WORKER_PEER=<peer_id> and must NEVER
    // silently elevate to local human admin privileges via admin.token.
    if cli_worker_peer().is_none()
        && let Some(admin) = read_admin_token(&home)
    {
        return Some(admin);
    }
    if let Ok(tok) = std::env::var("FLOCK_AUTH_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    read_auth_token(&home)
}

fn build_http_client() -> Result<reqwest::Client> {
    let mut default_headers = reqwest::header::HeaderMap::new();
    if let Some(token) = resolve_cli_auth_token() {
        let header_val = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .context("invalid auth token characters for HTTP header")?;
        default_headers.insert(reqwest::header::AUTHORIZATION, header_val);
    }
    if let Some(worker_peer) = cli_worker_peer()
        && let Ok(peer_val) = reqwest::header::HeaderValue::from_str(&worker_peer)
    {
        default_headers.insert(
            reqwest::header::HeaderName::from_static("x-flock-peer"),
            peer_val,
        );
    }
    Ok(reqwest::Client::builder()
        .default_headers(default_headers)
        .timeout(Duration::from_secs(360))
        .build()?)
}

fn build_installer_registry() -> InstallerAdapterRegistry {
    flock_hub::default_installer_registry()
}

fn build_hook_request(
    event_flag: Option<&str>,
    raw_stdin: &str,
    env_conv_id: Option<String>,
    env_ls_address: Option<String>,
    env_csrf_token: Option<String>,
    env_project_id: Option<String>,
) -> AntigravityHookRequest {
    let mut payload = serde_json::from_str::<AntigravityHookPayload>(raw_stdin).unwrap_or_default();
    if payload
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        payload.conversation_id = env_conv_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    let event = event_flag
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            payload
                .hook_event_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();

    let ls_env = match (
        env_ls_address
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        env_csrf_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    ) {
        (Some(ls_address), Some(csrf_token)) => Some(AntigravityHookLsEnv {
            ls_address,
            csrf_token,
            project_id: env_project_id
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }),
        _ => None,
    };

    AntigravityHookRequest {
        event,
        payload,
        ls_env,
    }
}

fn build_hook_request_from_stdin_and_env(
    event_flag: Option<&str>,
    raw_stdin: &str,
) -> AntigravityHookRequest {
    build_hook_request(
        event_flag,
        raw_stdin,
        std::env::var("ANTIGRAVITY_CONVERSATION_ID").ok(),
        std::env::var("ANTIGRAVITY_LS_ADDRESS").ok(),
        std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok(),
        std::env::var("ANTIGRAVITY_PROJECT_ID").ok(),
    )
}

/// Executes `flock agy hook` strictly fail-open: never returns an error and always prints a valid
/// JSON object (`{}` or `{"decision":"continue","reason":"..."}`) to stdout.
async fn run_agy_hook_fail_open(base_url: &str, event: Option<&str>, raw_stdin: &str) -> String {
    let req = build_hook_request_from_stdin_and_env(event, raw_stdin);
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = resolve_cli_auth_token()
        && let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
    {
        headers.insert(reqwest::header::AUTHORIZATION, val);
    }

    let Ok(client) = reqwest::Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_millis(1500))
        .build()
    else {
        return "{}".to_string();
    };

    let url = format!("{base_url}/api/v1/adapters/antigravity/hook");
    let resp = match client.post(&url).json(&req).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<AntigravityHookResponse>()
            .await
            .unwrap_or_else(|_| AntigravityHookResponse::empty()),
        _ => AntigravityHookResponse::empty(),
    };

    serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_string())
}

fn detect_cli_source_from(
    is_hook: bool,
    is_daemon: bool,
    worker_peer: Option<String>,
    caller_env: Option<String>,
) -> String {
    if is_hook {
        return "hook".to_string();
    }
    if is_daemon {
        return "daemon".to_string();
    }
    if let Some(peer) = worker_peer {
        return format!("worker:{peer}");
    }
    if let Some(caller) = caller_env {
        let clean: String = caller
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .take(48)
            .collect();
        if !clean.is_empty() {
            return format!("caller:{clean}");
        }
    }
    "cli".to_string()
}

fn detect_cli_source(is_hook: bool, is_daemon: bool) -> String {
    detect_cli_source_from(
        is_hook,
        is_daemon,
        cli_worker_peer(),
        std::env::var("FLOCK_CALLER").ok(),
    )
}

fn infer_hook_event_label(event_flag: Option<&str>, raw_stdin: &str) -> String {
    if let Some(ev) = event_flag.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("agy hook {ev}");
    }
    if let Ok(payload) = serde_json::from_str::<AntigravityHookPayload>(raw_stdin)
        && let Some(ev) = payload
            .hook_event_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return format!("agy hook {ev}");
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_stdin) {
        for key in ["hookEventName", "hook_event_name", "event"] {
            if let Some(ev) = map
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return format!("agy hook {ev}");
            }
        }
    }
    "agy hook unknown".to_string()
}

fn command_label(cmd: &Commands) -> String {
    match cmd {
        Commands::Database { .. } => "database".to_string(),
        Commands::CloudBridge(_) => "cloud-bridge".to_string(),
        Commands::Relay { .. } => "relay".to_string(),
        Commands::Daemon { .. } => "daemon".to_string(),
        Commands::Service { action } => match action {
            ServiceAction::Install => "service install".to_string(),
            ServiceAction::Uninstall => "service uninstall".to_string(),
            ServiceAction::Restart => "service restart".to_string(),
            ServiceAction::Status => "service status".to_string(),
            ServiceAction::Logs { .. } => "service logs".to_string(),
        },
        Commands::Init { .. } => "init".to_string(),
        Commands::Web { .. } => "web".to_string(),
        Commands::SelfUpdate { .. } => "self-update".to_string(),
        Commands::Status => "status".to_string(),
        Commands::Deliveries(_) => "deliveries".to_string(),
        #[cfg(not(feature = "bundled-adapters"))]
        Commands::Adapters { .. } => "adapters".to_string(),
        Commands::Detect => "detect".to_string(),
        Commands::Apply { .. } => "apply".to_string(),
        Commands::Rollback { .. } => "rollback".to_string(),
        Commands::Doctor => "doctor".to_string(),
        Commands::Peers => "peers".to_string(),
        Commands::Rooms { action } => match action {
            Some(RoomsAction::History { .. }) => "rooms history".to_string(),
            Some(RoomsAction::CloudOptIn { .. }) => "rooms cloud-opt-in".to_string(),
            _ => "rooms list".to_string(),
        },
        Commands::Search(_) => "search".to_string(),
        Commands::Sessiongraph(args) => format!("sessiongraph {}", args.operation().0),
        Commands::Send(_) => "send".to_string(),
        Commands::Pause => "pause".to_string(),
        Commands::Resume => "resume".to_string(),
        Commands::Sleep { .. } => "sleep".to_string(),
        Commands::Wake => "wake".to_string(),
        Commands::SleepConfig { .. } => "sleep-config".to_string(),
        Commands::Agy { action } => match action {
            AgyAction::RegisterEnv { .. } => "agy register-env".to_string(),
            AgyAction::Hook { event } => format!(
                "agy hook {}",
                event.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("unknown")
            ),
        },
        Commands::WaitInbox { .. } => "wait-inbox".to_string(),
        Commands::Mcp { action } => match action {
            McpAction::List => "mcp list".to_string(),
            McpAction::Scan => "mcp scan".to_string(),
            McpAction::Adopt { .. } => "mcp adopt".to_string(),
            McpAction::Rollback { .. } => "mcp rollback".to_string(),
            McpAction::Toggle { .. } => "mcp toggle".to_string(),
            McpAction::Refresh { .. } => "mcp refresh".to_string(),
            McpAction::Call { .. } => "mcp call".to_string(),
            McpAction::Sources => "mcp sources".to_string(),
            McpAction::AddSource { .. } => "mcp add-source".to_string(),
            McpAction::RemoveSource { .. } => "mcp remove-source".to_string(),
        },
        Commands::Skill { action } => match action {
            SkillAction::List => "skill list".to_string(),
            SkillAction::Scan => "skill scan".to_string(),
            SkillAction::Adopt { .. } => "skill adopt".to_string(),
            SkillAction::Rollback { .. } => "skill rollback".to_string(),
            SkillAction::Toggle { .. } => "skill toggle".to_string(),
            SkillAction::Import { .. } => "skill import".to_string(),
            SkillAction::Sources => "skill sources".to_string(),
            SkillAction::AddSource { .. } => "skill add-source".to_string(),
            SkillAction::RemoveSource { .. } => "skill remove-source".to_string(),
        },
        Commands::Goal { action } => match action {
            GoalAction::Create { .. } => "goal create".to_string(),
            GoalAction::List { .. } => "goal list".to_string(),
            GoalAction::Get { .. } => "goal get".to_string(),
            GoalAction::Approve { .. } => "goal approve".to_string(),
            GoalAction::Answer { .. } => "goal answer".to_string(),
            GoalAction::Retry { .. } => "goal retry".to_string(),
            GoalAction::Renew { .. } => "goal renew".to_string(),
            GoalAction::Report { .. } => "goal report".to_string(),
            GoalAction::Pause { .. } => "goal pause".to_string(),
            GoalAction::Resume { .. } => "goal resume".to_string(),
            GoalAction::Cancel { .. } => "goal cancel".to_string(),
            GoalAction::Delete { .. } => "goal delete".to_string(),
        },
        Commands::Federation { action } => match action {
            FederationAction::Status => "federation status".to_string(),
            FederationAction::Enable => "federation enable".to_string(),
            FederationAction::Disable => "federation disable".to_string(),
            FederationAction::Config { .. } => "federation config".to_string(),
            FederationAction::Token { .. } => "federation token".to_string(),
            FederationAction::Hubs => "federation hubs".to_string(),
            FederationAction::Add { .. } => "federation add".to_string(),
            FederationAction::Remove { .. } => "federation remove".to_string(),
            FederationAction::Test { .. } => "federation test".to_string(),
            FederationAction::Sync { .. } => "federation sync".to_string(),
            FederationAction::Discover => "federation discover".to_string(),
            FederationAction::Pair { .. } => "federation pair".to_string(),
            FederationAction::Requests => "federation requests".to_string(),
            FederationAction::Approve { .. } => "federation approve".to_string(),
            FederationAction::Reject { .. } => "federation reject".to_string(),
            FederationAction::Invite { action } => match action {
                FederationInviteAction::Create { .. } => "federation invite create".to_string(),
                FederationInviteAction::List => "federation invite list".to_string(),
                FederationInviteAction::Revoke { .. } => "federation invite revoke".to_string(),
            },
            FederationAction::Connect { .. } => "federation connect".to_string(),
            FederationAction::Iroh { action } => match action {
                FederationIrohAction::Status => "federation iroh status".to_string(),
                FederationIrohAction::Install => "federation iroh install".to_string(),
                FederationIrohAction::Update => "federation iroh update".to_string(),
                FederationIrohAction::Uninstall => "federation iroh uninstall".to_string(),
            },
        },
        Commands::Workspace { action } => match action {
            WorkspaceAction::Preview { .. } => "workspace preview".to_string(),
            WorkspaceAction::Seed { .. } => "workspace seed".to_string(),
            WorkspaceAction::Status { .. } => "workspace status".to_string(),
            WorkspaceAction::Diff { .. } => "workspace diff".to_string(),
            WorkspaceAction::Apply { .. } => "workspace apply".to_string(),
            WorkspaceAction::Rollback { .. } => "workspace rollback".to_string(),
            WorkspaceAction::Storage => "workspace storage".to_string(),
            WorkspaceAction::Gc => "workspace gc".to_string(),
            WorkspaceAction::Delete { .. } => "workspace delete".to_string(),
        },
        Commands::Worktree { action } => match action {
            worktree::WorktreeAction::Create { .. } => "worktree create".to_string(),
            worktree::WorktreeAction::List { .. } => "worktree list".to_string(),
            worktree::WorktreeAction::Status { .. } => "worktree status".to_string(),
            worktree::WorktreeAction::Merge { .. } => "worktree merge".to_string(),
            worktree::WorktreeAction::Remove { .. } => "worktree remove".to_string(),
            worktree::WorktreeAction::Gc { .. } => "worktree gc".to_string(),
        },
        Commands::Module { action } => modules::command_label(action),
        Commands::Webhook { action } => webhook::command_label(action),
        Commands::Schedule { action } => match action {
            schedules::ScheduleAction::List => "schedule list".to_string(),
            schedules::ScheduleAction::Create { .. } => "schedule create".to_string(),
            schedules::ScheduleAction::Get { .. } => "schedule get".to_string(),
            schedules::ScheduleAction::Update { .. } => "schedule update".to_string(),
            schedules::ScheduleAction::Enable { .. } => "schedule enable".to_string(),
            schedules::ScheduleAction::Disable { .. } => "schedule disable".to_string(),
            schedules::ScheduleAction::Delete { .. } => "schedule delete".to_string(),
            schedules::ScheduleAction::Run { .. } => "schedule run".to_string(),
            schedules::ScheduleAction::Runs { .. } => "schedule runs".to_string(),
        },
    }
}

fn format_command_line(raw_args: &[String]) -> String {
    let clean_args = sanitize_argv(raw_args);
    let mut parts = Vec::with_capacity(clean_args.len() + 1);
    parts.push("flock".to_string());
    for arg in &clean_args {
        if arg.is_empty()
            || arg.chars().any(|c| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '$' | '`' | '&' | '|' | ';')
            })
        {
            parts.push(format!("{arg:?}"));
        } else {
            parts.push(arg.clone());
        }
    }
    truncate_utf8_bytes(
        &redact_secrets(&parts.join(" ")),
        COMMAND_LOG_MAX_COMMAND_LINE_BYTES,
    )
}

fn record_command_log_best_effort(
    store_path: Option<&Path>,
    entry: CommandLogEntry,
    busy_timeout_ms: u64,
    allow_prune: bool,
) {
    let path = store_path
        .map(Path::to_path_buf)
        .unwrap_or_else(command_log_db_path);
    let store = CommandLogStore::open_at_lazy(path);
    let _ = store.append_with_options(&entry, busy_timeout_ms, allow_prune);
}

async fn run_cli_command(cli: Cli, base_url: &str) -> Result<()> {
    let json_errors = cli.json && matches!(&cli.command, Commands::Doctor | Commands::Sessiongraph(_));
    let result = match build_http_client() {
        Ok(client) => execute_command(cli.command, cli.json, &client, base_url).await,
        Err(err) => Err(err),
    };
    // Emit one document outside command history, including failures before the first request.
    if json_errors && let Err(err) = &result {
        if let Some(http) = err.downcast_ref::<SessiongraphHttpError>() {
            ::std::println!("{}", http.document);
        } else {
            ::std::println!("{}", json!({"error": redact_secrets(&err.to_string())}));
        }
    }
    result
}

#[tokio::main]
async fn main() -> Result<()> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let started = Instant::now();
    let timestamp_ms = now_unix_ms();
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string());
    let pid = std::process::id();

    // In debug builds clap's nested command builders can exhaust the 1 MiB
    // MSVC main stack while the Tokio entry point is still on it.
    #[cfg(debug_assertions)]
    let cli = std::thread::Builder::new()
        .name("flock-cli-parse".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(Cli::try_parse)
        .context("start CLI argument parser")?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .unwrap_or_else(|err| err.exit());
    #[cfg(not(debug_assertions))]
    let cli = Cli::parse();
    // Location settings must remain available even if the daemon cannot boot.
    if let Commands::Database { action } = cli.command {
        anyhow::ensure!(cli.url.is_none(), "Database settings are local. Omit --url.");
        return database::run(action, cli.json);
    }
    // Keep the relay isolated from daemon credentials and command logs.
    if let Commands::Relay { bind, cert, key, token_file } = cli.command {
        let listener = TcpListener::bind(bind).await.context("bind WSS relay")?;
        return flock_hub::relay::serve(listener, &cert, &key, &token_file).await;
    }
    let base_url = cli
        .url
        .as_deref()
        .map(|u| u.trim_end_matches('/').to_string())
        .unwrap_or_else(flock_base_url);

    // The bridge uses two dedicated credentials. Never load the CLI admin client.
    if let Commands::CloudBridge(args) = cli.command {
        return cloud_bridge::run(args, &base_url).await;
    }

    // Strictly fail-open fast path for Antigravity lifecycle hooks: never pollute stdout or exit non-zero.
    if let Commands::Agy {
        action: AgyAction::Hook { ref event },
    } = cli.command
    {
        let mut raw_stdin = String::new();
        let _ = std::io::stdin().read_to_string(&mut raw_stdin);
        let out = run_agy_hook_fail_open(&base_url, event.as_deref(), &raw_stdin).await;
        ::std::println!("{out}");
        let entry = CommandLogEntry {
            seq: 0,
            id: format!("cmd-{}", Uuid::new_v4()),
            timestamp_ms,
            command: infer_hook_event_label(event.as_deref(), &raw_stdin),
            argv: sanitize_argv(&raw_args),
            command_line: format_command_line(&raw_args),
            cwd,
            source: detect_cli_source(true, false),
            pid,
            exit_code: 0,
            ok: true,
            duration_ms: started.elapsed().as_millis() as u64,
            output: truncate_utf8_bytes(&redact_secrets(&out), 4096),
            error: None,
        };
        record_command_log_best_effort(None, entry, 100, false);
        return Ok(());
    }

    let is_daemon = matches!(cli.command, Commands::Daemon { .. });
    init_logging(is_daemon);

    if let Commands::Daemon { addr } = cli.command {
        let cmd_line = format_command_line(&raw_args);
        let clean_argv = sanitize_argv(&raw_args);
        let entry = CommandLogEntry {
            seq: 0,
            id: format!("cmd-{}", Uuid::new_v4()),
            timestamp_ms,
            command: "daemon".to_string(),
            argv: clean_argv.clone(),
            command_line: cmd_line.clone(),
            cwd: cwd.clone(),
            source: detect_cli_source(false, true),
            pid,
            exit_code: 0,
            ok: true,
            duration_ms: started.elapsed().as_millis() as u64,
            output: format!("Starting flockd (addr={})", addr.as_deref().unwrap_or("default")),
            error: None,
        };
        record_command_log_best_effort(None, entry, 500, true);
        let daemon_res = run_daemon(addr).await;
        if let Err(ref err) = daemon_res {
            let err_entry = CommandLogEntry {
                seq: 0,
                id: format!("cmd-{}", Uuid::new_v4()),
                timestamp_ms: now_unix_ms(),
                command: "daemon".to_string(),
                argv: clean_argv,
                command_line: cmd_line,
                cwd,
                source: detect_cli_source(false, true),
                pid,
                exit_code: 1,
                ok: false,
                duration_ms: started.elapsed().as_millis() as u64,
                output: String::new(),
                error: Some(truncate_utf8_bytes(
                    &redact_secrets(&format!("{err:#}")),
                    COMMAND_LOG_MAX_OUTPUT_BYTES,
                )),
            };
            record_command_log_best_effort(None, err_entry, 500, true);
        }
        flock_store::flush_diagnostics();
        return daemon_res;
    }

    // Diagnostics must not initialize or modify the command log.
    if matches!(cli.command, Commands::Doctor) {
        return run_cli_command(cli, &base_url).await;
    }

    let cmd_label = command_label(&cli.command);
    // Do not persist vault contents or generated context in command history.
    let private_memory = matches!(
        &cli.command,
        Commands::Sessiongraph(args)
            if matches!(
                &args.action,
                Some(SessiongraphAction::Vault { .. } | SessiongraphAction::Context { .. })
            )
    );
    let raw_args = if private_memory {
        cmd_label.split_whitespace().map(str::to_owned).collect()
    } else {
        raw_args
    };
    let source = detect_cli_source(false, false);
    let result = run_cli_command(cli, &base_url).await;

    let output = if private_memory {
        String::new()
    } else {
        take_cli_stdout()
    };
    let (exit_code, ok, error) = match &result {
        Ok(()) => (0, true, None),
        Err(err) => (
            1,
            false,
            Some(truncate_utf8_bytes(
                &redact_secrets(&format!("{err:#}")),
                COMMAND_LOG_MAX_OUTPUT_BYTES,
            )),
        ),
    };
    let entry = CommandLogEntry {
        seq: 0,
        id: format!("cmd-{}", Uuid::new_v4()),
        timestamp_ms,
        command: cmd_label,
        argv: sanitize_argv(&raw_args),
        command_line: format_command_line(&raw_args),
        cwd,
        source,
        pid,
        exit_code,
        ok,
        duration_ms: started.elapsed().as_millis() as u64,
        output,
        error,
    };
    record_command_log_best_effort(None, entry, 500, true);

    result
}

fn doctor_probe_error(err: reqwest::Error) -> anyhow::Error {
    if err.is_timeout() {
        anyhow::anyhow!("probe timed out after 2 seconds")
    } else if err.is_connect() {
        anyhow::anyhow!("daemon offline or unreachable, check --url or start 'flock daemon'")
    } else if err.is_decode() {
        anyhow::anyhow!("Invalid JSON from federation status")
    } else {
        err.without_url().into()
    }
}

async fn doctor_get(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
) -> Result<reqwest::Response> {
    let response = client
        .get(format!("{base_url}{path}"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .map_err(doctor_probe_error)?;
    let status = response.status();
    anyhow::ensure!(status.is_success(), "HTTP {status} at {path}");
    Ok(response)
}

async fn doctor_iroh(client: &reqwest::Client, base_url: &str) -> Result<String> {
    let fed: Value = doctor_get(client, base_url, "/api/v1/federation/status")
        .await?
        .json()
        .await
        .map_err(doctor_probe_error)?;
    let flag = |path: &str| {
        fed.pointer(path).and_then(Value::as_bool).with_context(|| {
            let key = path.trim_start_matches('/').replace('/', ".");
            format!("Invalid federation status: missing or non-boolean {key}")
        })
    };
    let installed = flag("/iroh_module_installed")?;
    let enabled = flag("/config/enabled")?;
    let iroh_enabled = flag("/config/iroh_enabled")?;
    let online = flag("/iroh_online")?;
    if !installed {
        return Ok("optional iroh gateway module not installed (download in Federation UI or run `flock federation iroh install`)".to_owned());
    }
    if !enabled || !iroh_enabled {
        return Ok("optional iroh gateway module installed but inactive (federation or iroh disabled)".to_owned());
    }
    if let Some(err) = fed["iroh_error"].as_str().filter(|s| !s.is_empty()) {
        anyhow::bail!("iroh gateway module error: {err}");
    }
    anyhow::ensure!(
        online,
        "iroh gateway module installed and enabled but endpoint is not yet bound"
    );
    let url = fed["iroh_url"].as_str().unwrap_or("");
    let relay = fed["iroh_home_relay"].as_str().unwrap_or("none");
    Ok(format!("iroh gateway module online ({url}, relay={relay})"))
}

async fn execute_command(
    command: Commands,
    json_out: bool,
    client: &reqwest::Client,
    base_url: &str,
) -> Result<()> {
    match command {
        Commands::Database { .. } => unreachable!("handled locally in main"),
        Commands::CloudBridge(_) | Commands::Relay { .. } | Commands::Daemon { .. } => unreachable!("handled in main"),
        Commands::Service { action } => run_service(action, client, base_url, json_out).await,
        Commands::Init {
            yes,
            dry_run,
            no_service,
        } => run_init(yes, dry_run, no_service, client, base_url, json_out).await,
        Commands::Web { no_open, no_start } => run_web(no_open, no_start, client, base_url, json_out).await,
        Commands::SelfUpdate { check } => run_self_update(check, json_out).await,
        Commands::Status => {
            let v: Value = get_json(client, &format!("{base_url}/api/v1/status?passive=1")).await?;
            print_output(&v, json_out, |val| {
                let sleeping = val["sleeping"].as_bool().unwrap_or(false);
                let idle_mins = val["idle_sleep_minutes"].as_u64().unwrap_or(30);
                let remote_waiting = val["remote_waiting_deliveries"].as_u64().unwrap_or(0);
                let stalled_count = val["stalled_sessions"]
                    .as_array()
                    .map_or(0, |a| a.len());
                println!(
                    "paused: {} | sleeping: {} (auto: {}m) | uptime: {}s | peers_online: {} | queued_deliveries: {} | remote_waiting: {} | stalled_sessions: {}",
                    val["paused"],
                    sleeping,
                    idle_mins,
                    val["uptime_secs"],
                    val["peers_online"],
                    val["queued_deliveries"],
                    remote_waiting,
                    stalled_count
                );
                if let Some(peers) = val["peers"].as_array() {
                    for p in peers {
                        let busy_s = p["busy_sessions"].as_u64().unwrap_or(0);
                        let stalled_s = p["stalled_sessions"].as_u64().unwrap_or(0);
                        let rw = p["remote_waiting_deliveries"].as_u64().unwrap_or(0);
                        let mut extra = String::new();
                        if busy_s > 0 {
                            extra.push_str(&format!(" busy={busy_s}"));
                        }
                        if stalled_s > 0 {
                            extra.push_str(&format!(" stalled={stalled_s}"));
                        }
                        if rw > 0 {
                            extra.push_str(&format!(" remote_waiting={rw}"));
                        }
                        println!(
                            "  - {} ({}) online={} active_sessions={} queued={}{}",
                            p["id"].as_str().unwrap_or(""),
                            p["display_name"].as_str().unwrap_or(""),
                            p["online"],
                            p["active_sessions"],
                            p["queued_deliveries"],
                            extra
                        );
                    }
                }
                if let Some(stalled) = val["stalled_sessions"].as_array()
                    && !stalled.is_empty()
                {
                    let now_secs = flock_core::now_unix_secs();
                    println!("stalled_sessions:");
                    for s in stalled {
                        let busy_since = s["busy_since"].as_i64().unwrap_or(0);
                        let age = if busy_since > 0 {
                            format!("{}s", now_secs.saturating_sub(busy_since))
                        } else {
                            "?".to_string()
                        };
                        println!(
                            "  ! {} session={} stuck_for={} title={}",
                            s["peer_id"].as_str().unwrap_or(""),
                            s["session_id"].as_str().unwrap_or(""),
                            age,
                            s["title"].as_str().unwrap_or("-")
                        );
                    }
                }
                if let Some(blocked) = val["blocked_deliveries"].as_array()
                    && !blocked.is_empty()
                {
                    println!("blocked_deliveries:");
                    for d in blocked {
                        let status = d["status"].as_str().unwrap_or("");
                        let remote_status = d["remote_status"]
                            .as_str()
                            .map(|rs| format!(" (remote={rs})"))
                            .unwrap_or_default();
                        let reason = d["remote_wait_reason"]
                            .as_str()
                            .or_else(|| d["wait_reason"].as_str())
                            .or_else(|| d["last_error"].as_str())
                            .unwrap_or("-");
                        println!(
                            "  * {} -> {} session={} status={}{} reason={}",
                            d["id"].as_str().unwrap_or(""),
                            d["target_peer"].as_str().unwrap_or(""),
                            d["target_session"].as_str().unwrap_or("-"),
                            status,
                            remote_status,
                            reason
                        );
                    }
                }
            });
            Ok(())
        }
        Commands::Deliveries(args) => {
            let mut query_parts = vec![format!("limit={}", args.limit.clamp(1, 1000))];
            if let Some(ref st) = args.status {
                query_parts.push(format!("status={}", urlencode_simple(st.trim())));
            }
            if let Some(ref peer) = args.peer {
                query_parts.push(format!("peer={}", urlencode_simple(peer.trim())));
            }
            if let Some(ref room) = args.room {
                query_parts.push(format!("room_id={}", urlencode_simple(room.trim())));
            }
            if args.pending {
                query_parts.push("pending_only=true".to_string());
            }
            let url = format!("{base_url}/api/v1/deliveries?{}", query_parts.join("&"));
            let v: Value = get_json(client, &url).await?;
            print_output(&v, json_out, |val| {
                let Some(arr) = val.as_array() else {
                    println!("(no deliveries)");
                    return;
                };
                if arr.is_empty() {
                    println!("(no matching deliveries)");
                    return;
                }
                let now_ms = flock_core::now_unix_ms();
                for d in arr {
                    let status = d["status"].as_str().unwrap_or("");
                    let remote_st = d["remote_status"]
                        .as_str()
                        .map(|s| format!(" (remote={s})"))
                        .unwrap_or_default();
                    let created_ms = d["created_at"].as_i64().unwrap_or(now_ms);
                    let age_s = now_ms.saturating_sub(created_ms) / 1000;
                    let reason = d["remote_wait_reason"]
                        .as_str()
                        .or_else(|| d["wait_reason"].as_str())
                        .or_else(|| d["last_error"].as_str())
                        .unwrap_or("");
                    let reason_part = if reason.is_empty() {
                        String::new()
                    } else {
                        format!(" | reason={reason}")
                    };
                    println!(
                        "{} status={}{} peer={} session={} attempts={} age={}s room={}{}",
                        d["id"].as_str().unwrap_or(""),
                        status,
                        remote_st,
                        d["target_peer"].as_str().unwrap_or(""),
                        d["target_session"].as_str().unwrap_or("-"),
                        d["attempts"].as_u64().unwrap_or(0),
                        age_s,
                        d["room_id"].as_str().unwrap_or(""),
                        reason_part
                    );
                }
            });
            Ok(())
        }
        #[cfg(not(feature = "bundled-adapters"))]
        Commands::Adapters { action } => adapters::run(action, json_out),
        Commands::Detect => {
            let detections = build_installer_registry().detect_all(&InstallerPaths::from_env())?;
            let v = serde_json::to_value(&detections)?;
            print_output(&v, json_out, |_| {
                for d in &detections {
                    let running_label = match (d.running_gui, d.running_cli) {
                        (true, true) => "app+cli",
                        (true, false) => "app",
                        (false, true) => "cli",
                        (false, false) => "false",
                    };
                    println!(
                        "{:<14} installed={:<5} applied={:<5} running={:<7} phase2={:<5} | {}",
                        d.id, d.installed, d.applied, running_label, d.phase2, d.details
                    );
                }
            });
            Ok(())
        }
        Commands::Apply { target, dry_run } => {
            let res = build_installer_registry().apply_target(
                &InstallerPaths::from_env(),
                target.into(),
                dry_run,
            )?;
            let v = serde_json::to_value(&res)?;
            print_output(&v, json_out, |_| {
                println!(
                    "apply target={} dry_run={} changed={} needs_restart={}",
                    res.target, res.dry_run, res.changed, res.needs_restart
                );
                println!("{}", res.message);
                if let Some(ref bp) = res.backup_path {
                    println!("backup: {bp}");
                }
                if !res.diff_preview.is_empty() {
                    println!("\n{}", res.diff_preview);
                }
            });
            Ok(())
        }
        Commands::Rollback { target, dry_run } => {
            let res = build_installer_registry().rollback_target(
                &InstallerPaths::from_env(),
                target.into(),
                dry_run,
            )?;
            let v = serde_json::to_value(&res)?;
            print_output(&v, json_out, |_| {
                println!(
                    "rollback target={} dry_run={} changed={} needs_restart={}",
                    res.target, res.dry_run, res.changed, res.needs_restart
                );
                println!("{}", res.message);
                if !res.diff_preview.is_empty() {
                    println!("\n{}", res.diff_preview);
                }
            });
            Ok(())
        }
        Commands::Doctor => {
            let mut report = build_installer_registry().doctor(&InstallerPaths::from_env())?;
            let health = doctor_get(client, base_url, "/healthz").await;
            let daemon_ok = health.is_ok();
            let (name, outcome) = match health {
                Err(err) => ("daemon_health", Err(err)),
                Ok(_) => ("federation_iroh", doctor_iroh(client, base_url).await),
            };
            report.checks.push(flock_installer::DoctorCheck {
                name: name.to_owned(),
                ok: outcome.is_ok(),
                message: outcome.unwrap_or_else(|err| err.to_string()),
                target: None,
            });
            let v = json!({
                "daemon_reachable": daemon_ok,
                "checks": report.checks,
            });
            print_output(&v, json_out, |_| {
                println!("daemon_reachable: {daemon_ok}");
                for c in &report.checks {
                    let badge = if c.ok { "OK  " } else { "FAIL" };
                    println!("[{badge}] {}: {}", c.name, c.message);
                }
            });
            Ok(())
        }
        Commands::Peers => {
            let v: Value = get_json(client, &format!("{base_url}/api/v1/peers")).await?;
            print_output(&v, json_out, |val| {
                if let Some(arr) = val.as_array() {
                    for p in arr {
                        println!(
                            "{} ({}) [{}] online={} caps={}",
                            p["id"].as_str().unwrap_or(""),
                            p["display_name"].as_str().unwrap_or(""),
                            p["harness_kind"].as_str().unwrap_or(""),
                            p["online"],
                            p["capabilities"]
                        );
                    }
                }
            });
            Ok(())
        }
        Commands::Rooms { action } => match action.unwrap_or(RoomsAction::List) {
            RoomsAction::List => {
                let v: Value = get_json(client, &format!("{base_url}/api/v1/rooms")).await?;
                print_output(&v, json_out, |val| {
                    if let Some(arr) = val.as_array() {
                        for r in arr {
                            let archived = if r["archived"].as_bool().unwrap_or(false) {
                                " [archived]"
                            } else {
                                ""
                            };
                            println!(
                                "{}  {}{}",
                                r["id"].as_str().unwrap_or(""),
                                r["title"].as_str().unwrap_or(""),
                                archived
                            );
                        }
                    }
                });
                Ok(())
            }
            RoomsAction::History { room_id, limit } => {
                let v: Value = get_json(
                    client,
                    &format!("{base_url}/api/v1/rooms/{room_id}/messages?limit={limit}"),
                )
                .await?;
                print_output(&v, json_out, |val| {
                    println!(
                        "Room: {} ({})",
                        val["room"]["title"].as_str().unwrap_or(""),
                        val["room"]["id"].as_str().unwrap_or("")
                    );
                    if let Some(msgs) = val["messages"].as_array() {
                        for m in msgs {
                            println!(
                                "[{}] {}: {}",
                                m["id"].as_str().unwrap_or(""),
                                m["from_peer"].as_str().unwrap_or(""),
                                m["content"].as_str().unwrap_or("")
                            );
                        }
                    }
                });
                Ok(())
            }
            RoomsAction::CloudOptIn {
                room_id,
                peer_id,
                off,
            } => {
                let rooms = get_json(client, &format!("{base_url}/api/v1/rooms")).await?;
                let room = rooms
                    .as_array()
                    .and_then(|arr| {
                        arr.iter()
                            .find(|r| r["id"].as_str() == Some(room_id.as_str()))
                    })
                    .ok_or_else(|| anyhow::anyhow!("unknown room '{room_id}'"))?;
                let mut opt_in: Vec<String> = room["cloud_opt_in_peers"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if off {
                    opt_in.retain(|p| p != &peer_id);
                } else if !opt_in.iter().any(|p| p == &peer_id) {
                    opt_in.push(peer_id.clone());
                }
                let body = json!({ "cloud_opt_in_peers": opt_in });
                let url = format!(
                    "{base_url}/api/v1/rooms/{}",
                    urlencoding_simple(&room_id)
                );
                let v: Value =
                    send_json(client, reqwest::Method::PATCH, &url, Some(&body)).await?;
                print_output(&v, json_out, |val| {
                    let peers: Vec<&str> = match val["cloud_opt_in_peers"].as_array() {
                        Some(arr) => arr.iter().filter_map(|x| x.as_str()).collect(),
                        None => opt_in.iter().map(String::as_str).collect(),
                    };
                    if peers.is_empty() {
                        println!("Cloud opt-in peers for room {room_id}: (none)");
                    } else {
                        println!(
                            "Cloud opt-in peers for room {room_id}: {}",
                            peers.join(", ")
                        );
                    }
                });
                Ok(())
            }
        },
        Commands::Search(args) => {
            let mut url = format!(
                "{base_url}/api/v1/messages/search?q={}&limit={}",
                urlencoding_simple(&args.query),
                args.limit
            );
            if let Some(ref rid) = args.room {
                url.push_str(&format!("&room_id={}", urlencoding_simple(rid)));
            }
            let v: Value = get_json(client, &url).await?;
            print_output(&v, json_out, |val| {
                if let Some(arr) = val.as_array() {
                    if arr.is_empty() {
                        println!("No matching messages.");
                    } else {
                        for hit in arr {
                            let msg = &hit["message"];
                            let snippet = hit["snippet"].as_str().unwrap_or("");
                            println!(
                                "[room:{}] @{} ({}): {}",
                                msg["room_id"].as_str().unwrap_or(""),
                                msg["from_peer"].as_str().unwrap_or(""),
                                msg["id"].as_str().unwrap_or(""),
                                snippet
                            );
                        }
                    }
                }
            });
            Ok(())
        }
        Commands::Sessiongraph(args) => {
            let value = run_sessiongraph(client, base_url, &args, |request| {
                send_sessiongraph(client, request)
            })
            .await?;
            println!("{}", render_sessiongraph(&args, &value, json_out));
            Ok(())
        }
        Commands::Send(args) => {
            let content = args
                .content
                .unwrap_or_else(|| args.message.join(" "))
                .trim()
                .to_string();
            anyhow::ensure!(!content.is_empty(), "provide --content or message text");

            let strategy = if let Some(sid) = args.session {
                SessionStrategy::Existing { session_id: sid, fallback_to_new: false }
            } else if args.new_session {
                SessionStrategy::New {
                    title: args.title,
                    cwd: args.cwd,
                }
            } else {
                SessionStrategy::Auto
            };

            let targets = args
                .targets
                .into_iter()
                .map(|peer_id| TargetRoute {
                    peer_id,
                    session_strategy: strategy.clone(),
                    model: args.model.clone(),
                })
                .collect();

            let req = SendMessageRequest {
                from_peer: args.from,
                from_session: args.from_session,
                room_id: args.room,
                room_title: args.room_title,
                targets,
                content,
                reply_to: args.reply_to,
                attachments: None,
            };
            let v: Value = post_json(client, &format!("{base_url}/api/v1/messages"), &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "sent message_id={} room_id={} deliveries={}",
                    val["message_id"].as_str().unwrap_or(""),
                    val["room_id"].as_str().unwrap_or(""),
                    val["deliveries"].as_array().map_or(0, |a| a.len())
                );
            });
            Ok(())
        }
        Commands::Pause => {
            let v: Value =
                post_json(client, &format!("{base_url}/api/v1/control/pause"), &json!({})).await?;
            print_output(&v, json_out, |_| println!("Flock global pause ACTIVATED"));
            Ok(())
        }
        Commands::Resume => {
            let v: Value =
                post_json(client, &format!("{base_url}/api/v1/control/resume"), &json!({}))
                    .await?;
            print_output(&v, json_out, |_| println!("Flock global pause RESUMED"));
            Ok(())
        }
        Commands::Sleep { force } => {
            let v: Value = post_json(
                client,
                &format!("{base_url}/api/v1/control/sleep"),
                &json!({ "force": force }),
            )
            .await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Flock deep sleep ACTIVE (sleeping={}, idle_sleep_minutes={})",
                    val["sleeping"], val["idle_sleep_minutes"]
                );
            });
            Ok(())
        }
        Commands::Wake => {
            let v: Value =
                post_json(client, &format!("{base_url}/api/v1/control/wake"), &json!({})).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Flock AWAKE (sleeping={}, idle_sleep_minutes={})",
                    val["sleeping"], val["idle_sleep_minutes"]
                );
            });
            Ok(())
        }
        Commands::SleepConfig { minutes } => {
            let v: Value = match minutes {
                Some(m) => {
                    put_json(
                        client,
                        &format!("{base_url}/api/v1/control/sleep-config"),
                        &json!({ "idle_sleep_minutes": m }),
                    )
                    .await?
                }
                None => get_json(client, &format!("{base_url}/api/v1/control/sleep")).await?,
            };
            print_output(&v, json_out, |val| {
                println!(
                    "sleeping: {} | idle_sleep_minutes: {} | active_blockers: {}",
                    val["sleeping"],
                    val["idle_sleep_minutes"],
                    val["active_blockers"]
                );
            });
            Ok(())
        }
        Commands::Agy { action } => match action {
            AgyAction::RegisterEnv {
                conversation_id,
                ls_address,
                csrf_token,
                project_id,
            } => {
                let req = RegisterAntigravityEnvRequest {
                    conversation_id,
                    ls_address,
                    csrf_token,
                    project_id,
                };
                let v: Value = post_json(
                    client,
                    &format!("{base_url}/api/v1/adapters/antigravity/register-env"),
                    &req,
                )
                .await?;
                print_output(&v, json_out, |val| {
                    println!(
                        "registered Antigravity env in flockd memory for conversation {}",
                        val["conversation_id"].as_str().unwrap_or("")
                    );
                });
                Ok(())
            }
            AgyAction::Hook { .. } => unreachable!("handled in fail-open fast path"),
        },
        Commands::WaitInbox {
            peer,
            session,
            room,
            goal,
            after,
            timeout,
        } => {
            let clamped_timeout = timeout.clamp(1, 1800);
            if let Some(goal_id) = goal.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let mut url = format!(
                    "{base_url}/api/v1/goals/{}/wait?timeout_secs={clamped_timeout}",
                    urlencoding_simple(goal_id)
                );
                let trimmed_peer = peer.trim();
                if !trimmed_peer.is_empty() {
                    url.push_str("&exclude_peer=");
                    url.push_str(&urlencoding_simple(trimmed_peer));
                }
                if let Some(sid) = session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    url.push_str("&session_id=");
                    url.push_str(&urlencoding_simple(sid));
                }
                if let Some(aid) = after.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    url.push_str("&after_message_id=");
                    url.push_str(&urlencoding_simple(aid));
                }
                let v: Value = get_json_with_timeout(
                    client,
                    &url,
                    Duration::from_secs(clamped_timeout.saturating_add(30)),
                )
                .await?;
                print_output(&v, json_out, |_| {
                    let msgs = v["messages"].as_array().cloned().unwrap_or_default();
                    let goal_status = v["goal"]["goal"]["status"].as_str().unwrap_or("unknown");
                    if msgs.is_empty() {
                        println!(
                            "No Goal updates received (timed_out={}, goal_status={goal_status})",
                            v["timed_out"].as_bool().unwrap_or(false)
                        );
                        if let Some(hint) = v["status_snapshot"]["hint"].as_str() {
                            println!("Hint: {hint}");
                        }
                    } else {
                        for m in &msgs {
                            println!(
                                "[goal:{} status={goal_status}] @{} ({}): {}",
                                v["goal_id"].as_str().unwrap_or(goal_id),
                                m["from_peer"].as_str().unwrap_or("unknown"),
                                m["message_id"].as_str().unwrap_or(""),
                                m["content"].as_str().unwrap_or("")
                            );
                        }
                    }
                });
                return Ok(());
            }

            if let Some(room_id) = room.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let mut url = format!(
                    "{base_url}/api/v1/rooms/{}/wait?timeout_secs={clamped_timeout}",
                    urlencoding_simple(room_id)
                );
                let trimmed_peer = peer.trim();
                if !trimmed_peer.is_empty() {
                    url.push_str("&exclude_peer=");
                    url.push_str(&urlencoding_simple(trimmed_peer));
                }
                if let Some(sid) = session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    url.push_str("&session_id=");
                    url.push_str(&urlencoding_simple(sid));
                }
                if let Some(aid) = after.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    url.push_str("&after_message_id=");
                    url.push_str(&urlencoding_simple(aid));
                }
                let v: Value = get_json_with_timeout(
                    client,
                    &url,
                    Duration::from_secs(clamped_timeout.saturating_add(30)),
                )
                .await?;
                print_output(&v, json_out, |_| {
                    let msgs = v["messages"].as_array().cloned().unwrap_or_default();
                    if msgs.is_empty() {
                        println!(
                            "No messages received (timed_out={})",
                            v["timed_out"].as_bool().unwrap_or(false)
                        );
                        if let Some(hint) = v["status_snapshot"]["hint"].as_str() {
                            println!("Hint: {hint}");
                        }
                    } else {
                        for m in &msgs {
                            println!(
                                "[room:{}] @{} ({}): {}",
                                m["room_id"].as_str().unwrap_or(room_id),
                                m["from_peer"].as_str().unwrap_or("unknown"),
                                m["message_id"].as_str().unwrap_or(""),
                                m["content"].as_str().unwrap_or("")
                            );
                        }
                    }
                });
                return Ok(());
            }

            let normalized_peer = peer.trim().to_ascii_lowercase();
            anyhow::ensure!(
                normalized_peer == "antigravity",
                "wait-inbox is only supported for peer 'antigravity' unless --room or --goal is specified (got '{peer}')"
            );
            let session = session
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("--session (or ANTIGRAVITY_CONVERSATION_ID) is required for antigravity wait-inbox"))?;
            let url = format!(
                "{base_url}/api/v1/adapters/antigravity/wait-inbox?session={}&timeout_secs={clamped_timeout}",
                urlencoding_simple(session)
            );
            let v: Value = get_json_with_timeout(
                client,
                &url,
                Duration::from_secs(clamped_timeout.saturating_add(30)),
            )
            .await?;
            let parsed: WaitInboxResponse =
                serde_json::from_value(v.clone()).context("invalid wait-inbox response payload")?;
            print_output(&v, json_out, |_| {
                if parsed.messages.is_empty() {
                    println!("No messages received (timed_out={})", parsed.timed_out);
                } else {
                    for m in &parsed.messages {
                        println!(
                            "[room:{}] @{} ({}): {}",
                            m.room_id, m.from_peer, m.id, m.content
                        );
                    }
                }
            });
            Ok(())
        }
        Commands::Mcp { action } => run_mcp(action, client, base_url, json_out).await,
        Commands::Skill { action } => run_skill(action, client, base_url, json_out).await,
        Commands::Goal { action } => run_goal(action, client, base_url, json_out).await,
        Commands::Federation { action } => run_federation(action, client, base_url, json_out).await,
        Commands::Workspace { action } => run_workspace(action, client, base_url, json_out).await,
        Commands::Worktree { action } => {
            let token = resolve_cli_auth_token();
            worktree::handle_worktree_command(action, base_url, token.as_deref(), json_out).await
        }
        Commands::Module { action } => {
            let token = resolve_cli_auth_token();
            modules::handle_module_command(action, base_url, token.as_deref(), json_out).await
        }
        Commands::Webhook { action } => {
            let token = resolve_cli_auth_token();
            webhook::handle_webhook_command(action, &client, base_url, token.as_deref(), json_out)
                .await
        }
        Commands::Schedule { action } => {
            let token = resolve_cli_auth_token();
            schedules::handle_schedule_command(action, base_url, token.as_deref(), json_out).await
        }
    }
}

fn resolve_cli_text_input(
    positional: Option<String>,
    use_stdin: bool,
    text_file: Option<PathBuf>,
    label: &str,
) -> Result<String> {
    let sources = usize::from(positional.as_deref().is_some_and(|s| !s.trim().is_empty()))
        + usize::from(use_stdin)
        + usize::from(text_file.is_some());
    if sources == 0 {
        anyhow::bail!("{label} text required: pass positional <TEXT>, --stdin, or --text-file <PATH>");
    }
    if sources > 1 {
        anyhow::bail!("specify only one of positional <TEXT>, --stdin, or --text-file");
    }
    let raw = if let Some(path) = text_file {
        std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read --text-file {}", path.display()))?
    } else if use_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("failed to read UTF-8 text from stdin")?;
        buf
    } else {
        positional.unwrap_or_default()
    };
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        anyhow::bail!("{label} text cannot be empty");
    }
    Ok(trimmed)
}

async fn run_goal(
    action: GoalAction,
    client: &reqwest::Client,
    base_url: &str,
    json_out: bool,
) -> Result<()> {
    match action {
        GoalAction::Create { file } => {
            let mut req: flock_core::CreateGoalRequest = serde_json::from_slice(&std::fs::read(file)?)?;
            if let Some(peer) = cli_worker_peer() {
                req.from_peer = Some(peer);
            }
            let value: Value = post_json(client, &format!("{base_url}/api/v1/goals"), &req).await?;
            print_output(&value, json_out, |v| {
                println!("Goal {} ({})", v["goal"]["id"].as_str().unwrap_or(""),
                    v["goal"]["status"].as_str().unwrap_or(""));
            });
            Ok(())
        }
        GoalAction::List { status } => {
            let mut url = format!("{base_url}/api/v1/goals");
            if let Some(st) = status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                url.push_str(&format!("?status={}", urlencoding_simple(st)));
            }
            let v: Value = get_json(client, &url).await?;
            print_output(&v, json_out, |val| {
                let list: Vec<GoalDetail> =
                    serde_json::from_value(val.clone()).unwrap_or_default();
                if list.is_empty() {
                    println!("No goals found.");
                } else {
                    for d in &list {
                        let done = d
                            .tasks
                            .iter()
                            .filter(|t| t.status == GoalTaskStatus::Done)
                            .count();
                        println!(
                            "{} [{}] {} ({}/{} done) origin={} room={}",
                            d.goal.id,
                            d.goal.status,
                            d.goal.title,
                            done,
                            d.tasks.len(),
                            d.goal.origin_peer,
                            d.goal.room_id
                        );
                    }
                }
            });
            Ok(())
        }
        GoalAction::Get { goal_id } => {
            let url = format!("{base_url}/api/v1/goals/{}", urlencoding_simple(&goal_id));
            let v: Value = get_json(client, &url).await?;
            print_output(&v, json_out, |val| {
                if let Ok(d) = serde_json::from_value::<GoalDetail>(val.clone()) {
                    println!(
                        "{} [{}] {}\nworkspace: {}\norigin: {} | room: {} | lease_timeout: {}s",
                        d.goal.id,
                        d.goal.status,
                        d.goal.title,
                        d.goal.workspace_path,
                        d.goal.origin_peer,
                        d.goal.room_id,
                        d.goal.lease_timeout_secs
                    );
                    if let Some(ref pgid) = d.goal.parent_goal_id {
                        println!(
                            "parent_goal: {} | parent_task: {} | depth: {}",
                            pgid,
                            d.goal.parent_task_id.as_deref().unwrap_or("-"),
                            d.goal.depth
                        );
                    }
                    for t in &d.tasks {
                        println!(
                            "  - [{}] {} ({}) @{} deps=[{}]",
                            t.status,
                            t.key,
                            t.id,
                            t.assignee_peer,
                            t.blocked_by.join(",")
                        );
                        if let Some(ref lk) = t.lock_key {
                            println!("      lock_key: {lk}");
                        }
                        if let Some(ref holder) = t.blocked_by_lock_holder {
                            println!("      blocked_by_lock_holder: {holder}");
                        }
                        if let Some(ref vc) = t.verify_cmd {
                            println!("      verify_cmd: {vc}");
                        }
                        if let Some(run) = &t.loop_state {
                            let rotation = run.config.rotation.iter().map(|s|
                                format!("{} ({}, {})", s.peer, s.role, s.model.as_deref().unwrap_or("default"))
                            ).collect::<Vec<_>>().join(" -> ");
                            println!("      loop: {:?} completed={}/{} duration={}s deadline_ms={:?} stop={}",
                                run.phase, run.completed_rounds, run.round_limit(),
                                run.config.max_duration_secs + run.extra_seconds, run.deadline,
                                run.stop_reason.as_deref().unwrap_or("-"));
                            println!("      rotation: {} | fresh_session={} | stop_file={}",
                                if rotation.is_empty() { &t.assignee_peer } else { &rotation },
                                run.config.fresh_session, run.config.stop_file.as_deref().unwrap_or("-"));
                            if t.verify_cmd.is_none() {
                                println!("      verify_cmd: (none)");
                            }
                        }
                        if let Some(ref src) = t.completion_source {
                            println!(
                                "      completion_source: {src}{}",
                                t.approved_by
                                    .as_deref()
                                    .map(|a| format!(" (approved_by={a})"))
                                    .unwrap_or_default()
                            );
                        }
                        if let Some(ref sid) = t.worker_session_id {
                            println!("      worker_session_id: {sid}");
                        }
                        if let Some(exp) = t.lease_expires_at {
                            println!("      lease_expires_at_ms: {exp}");
                        }
                        if let Some(ref q) = t.question {
                            println!("      question: {q}");
                        }
                        if let Some(ref s) = t.summary {
                            println!("      summary: {s}");
                        }
                        if let Some(ref vo) = t.verify_output {
                            println!("      verify_output: {}", vo.replace('\n', " | "));
                        }
                    }
                }
            });
            Ok(())
        }
        GoalAction::Approve {
            goal_id,
            task,
            skip_verify,
            note,
        } => {
            if skip_verify && task.is_some() {
                anyhow::bail!("--skip-verify cannot be combined with --task");
            }
            let req = GoalControlRequest {
                action: if skip_verify { "skip_verify" } else { "approve" }.to_string(),
                task_id: task,
                text: note,
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Goal {} status={}",
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Answer {
            goal_id,
            task_id,
            text,
            stdin,
            text_file,
        } => {
            let resolved_text = resolve_cli_text_input(text, stdin, text_file, "answer")?;
            let req = GoalControlRequest {
                action: "answer".to_string(),
                task_id: Some(task_id),
                text: Some(resolved_text),
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Goal {} answered; status={}",
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Retry { goal_id, task_id, text } => {
            let req = GoalControlRequest {
                action: "retry".to_string(),
                task_id: Some(task_id.clone()),
                text,
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Retried task {} in Goal {} (status={})",
                    task_id,
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Renew {
            goal_id,
            task_id,
            secs,
        } => {
            let req = GoalControlRequest {
                action: "renew_lease".to_string(),
                task_id: Some(task_id.clone()),
                text: secs.map(|s| s.to_string()),
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Renewed lease for task {} in Goal {} (status={})",
                    task_id,
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Report {
            task_id,
            status,
            handoff,
            summary,
            question,
            session_id,
        } => {
            let parsed_status = GoalTaskStatus::parse_str(&status).ok_or_else(|| {
                anyhow::anyhow!("invalid --status '{status}'; expected done, continue, needs_input, or failed")
            })?;
            let req = GoalTaskReportRequest {
                status: parsed_status,
                handoff,
                summary,
                question,
                session_id,
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/tasks/{}/report",
                urlencoding_simple(&task_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Reported task {} as {}; goal {} status={}",
                    task_id,
                    parsed_status,
                    val["goal"]["id"].as_str().unwrap_or(""),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Pause { goal_id } => {
            let req = GoalControlRequest {
                action: "pause".to_string(),
                task_id: None,
                text: None,
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Goal {} status={}",
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Resume { goal_id } => {
            let req = GoalControlRequest {
                action: "resume".to_string(),
                task_id: None,
                text: None,
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Goal {} status={}",
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Cancel {
            goal_id,
            reason,
            reason_file,
        } => {
            let resolved_reason = if let Some(path) = reason_file {
                let raw = std::fs::read_to_string(&path)
                    .with_context(|| format!("failed to read --reason-file {}", path.display()))?;
                let trimmed = raw.trim().to_string();
                (!trimmed.is_empty()).then_some(trimmed)
            } else {
                reason
            };
            let req = GoalControlRequest {
                action: "cancel".to_string(),
                task_id: None,
                text: resolved_reason,
                from_peer: cli_worker_peer(),
            };
            let url = format!(
                "{base_url}/api/v1/goals/{}/control",
                urlencoding_simple(&goal_id)
            );
            let v: Value = post_json(client, &url, &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Goal {} status={}",
                    val["goal"]["id"].as_str().unwrap_or(&goal_id),
                    val["goal"]["status"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        GoalAction::Delete { goal_id } => {
            let url = format!("{base_url}/api/v1/goals/{}", urlencoding_simple(&goal_id));
            let v: Value = send_json(client, reqwest::Method::DELETE, &url, Option::<&()>::None).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Deleted Goal {}",
                    val["id"].as_str().unwrap_or(&goal_id)
                );
            });
            Ok(())
        }
    }
}

async fn run_workspace(
    action: WorkspaceAction,
    client: &reqwest::Client,
    base_url: &str,
    json_out: bool,
) -> anyhow::Result<()> {
    let fmt_bytes = |b: u64| -> String {
        if b < 1024 {
            format!("{b} B")
        } else if b < 1024 * 1024 {
            format!("{:.1} KB", b as f64 / 1024.0)
        } else if b < 1024 * 1024 * 1024 {
            format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
        } else {
            format!("{:.2} GB", b as f64 / (1024.0 * 1024.0 * 1024.0))
        }
    };
    match action {
        WorkspaceAction::Preview { workspace, id } => {
            let v: Value = post_json(
                client,
                &format!("{base_url}/api/v1/workspaces/projections/preview"),
                &json!({ "workspace_path": workspace, "projection_id": id }),
            )
            .await?;
            print_output(&v, json_out, |val| {
                println!(
                    "projection={} files={} size={} denied={} skipped={} secrets={} confirm={}",
                    val["projection_id"].as_str().unwrap_or(""),
                    val["total_files"],
                    fmt_bytes(val["total_bytes"].as_u64().unwrap_or(0)),
                    val["denied_count"],
                    val["skipped_count"],
                    val["secret_findings"].as_array().map(|a| a.len()).unwrap_or(0),
                    val["requires_confirmation"],
                );
                if let Some(findings) = val["secret_findings"].as_array() {
                    for f in findings {
                        println!(
                            "  [SECRET] {}:{} ({})",
                            f["path"].as_str().unwrap_or(""),
                            f["line"],
                            f["rule"].as_str().unwrap_or(""),
                        );
                    }
                }
            });
            Ok(())
        }
        WorkspaceAction::Seed {
            workspace,
            hub,
            id,
            confirm,
            no_git_init,
        } => {
            let v: Value = post_json(
                client,
                &format!("{base_url}/api/v1/workspaces/projections/seed"),
                &json!({
                    "workspace_path": workspace,
                    "peer_hub_id": hub,
                    "projection_id": id,
                    "confirmed": confirm,
                    "init_git_baseline": !no_git_init,
                }),
            )
            .await?;
            print_output(&v, json_out, |val| {
                if val["requires_confirmation"].as_bool() == Some(true) {
                    let p = &val["preview"];
                    println!(
                        "Confirmation required before seeding projection '{}' ({} files, {}, {} secret warning(s)). Re-run with --confirm.",
                        p["projection_id"].as_str().unwrap_or(""),
                        p["total_files"],
                        fmt_bytes(p["total_bytes"].as_u64().unwrap_or(0)),
                        p["secret_findings"].as_array().map(|a| a.len()).unwrap_or(0),
                    );
                } else {
                    println!(
                        "Seeded projection '{}' rev={} files={} size={} blobs={} archive={}",
                        val["projection_id"].as_str().unwrap_or(""),
                        val["revision"].as_str().unwrap_or(""),
                        val["file_count"],
                        fmt_bytes(val["size_bytes"].as_u64().unwrap_or(0)),
                        val["transferred_blobs"],
                        val["used_full_archive"],
                    );
                }
            });
            Ok(())
        }
        WorkspaceAction::Status { id } => {
            let v: Value =
                get_json(client, &format!("{base_url}/api/v1/workspaces/projections")).await?;
            if let Some(target_id) = id.as_deref() {
                let found = v
                    .as_array()
                    .and_then(|arr| arr.iter().find(|i| i["id"].as_str() == Some(target_id)));
                if found.is_none() {
                    anyhow::bail!("unknown workspace projection '{target_id}'");
                }
            }
            print_output(&v, json_out, |val| {
                if let Some(items) = val.as_array() {
                    let filtered: Vec<&Value> = items
                        .iter()
                        .filter(|i| id.as_deref().is_none_or(|t| i["id"].as_str() == Some(t)))
                        .collect();
                    if filtered.is_empty() {
                        println!("No workspace projections.");
                    } else {
                        for item in filtered {
                            println!(
                                "{} role={} status={} files={} size={} rev={} path={}",
                                item["id"].as_str().unwrap_or(""),
                                item["role"].as_str().unwrap_or(""),
                                item["status"].as_str().unwrap_or(""),
                                item["file_count"],
                                fmt_bytes(item["size_bytes"].as_u64().unwrap_or(0)),
                                item["head_revision"].as_str().unwrap_or("-"),
                                item["sandbox_path"]
                                    .as_str()
                                    .or_else(|| item["origin_workspace"].as_str())
                                    .unwrap_or("-"),
                            );
                        }
                    }
                }
            });
            Ok(())
        }
        WorkspaceAction::Diff { id, cached } => {
            let refresh = if cached { "false" } else { "true" };
            let v: Value = get_json(
                client,
                &format!(
                    "{base_url}/api/v1/workspaces/projections/{}/diff?refresh={refresh}",
                    urlencoding_simple(&id)
                ),
            )
            .await?;
            print_output(&v, json_out, |val| {
                let diffs = val["diffs"].as_array().cloned().unwrap_or_default();
                let conflicts = val["conflicts"].as_array().cloned().unwrap_or_default();
                println!(
                    "projection={} rev={} changes={} conflicts={}",
                    val["projection_id"].as_str().unwrap_or(""),
                    val["revision"].as_str().unwrap_or(""),
                    diffs.len(),
                    conflicts.len(),
                );
                for c in &conflicts {
                    println!(
                        "  [CONFLICT] {} ({})",
                        c["path"].as_str().unwrap_or(""),
                        c["reason"].as_str().unwrap_or("")
                    );
                }
                for d in &diffs {
                    println!(
                        "  [{}] {}",
                        d["change"].as_str().unwrap_or(""),
                        d["path"].as_str().unwrap_or("")
                    );
                }
            });
            Ok(())
        }
        WorkspaceAction::Apply { id } => {
            let v: Value = post_json(
                client,
                &format!(
                    "{base_url}/api/v1/workspaces/projections/{}/apply",
                    urlencoding_simple(&id)
                ),
                &json!({}),
            )
            .await?;
            print_output(&v, json_out, |val| {
                if val["applied"].as_bool() == Some(true) {
                    println!(
                        "Applied projection '{}' (written={} deleted={} backup={})",
                        id,
                        val["written_files"],
                        val["deleted_files"],
                        val["backup_dir"].as_str().unwrap_or("-")
                    );
                } else {
                    println!(
                        "Apply halted for projection '{}' due to {} conflict(s).",
                        id,
                        val["conflicts"].as_array().map(|a| a.len()).unwrap_or(0)
                    );
                }
            });
            Ok(())
        }
        WorkspaceAction::Rollback { id } => {
            let v: Value = post_json(
                client,
                &format!(
                    "{base_url}/api/v1/workspaces/projections/{}/rollback",
                    urlencoding_simple(&id)
                ),
                &json!({}),
            )
            .await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Rolled back projection '{}' ({} files restored).",
                    id, val["restored_files"]
                );
            });
            Ok(())
        }
        WorkspaceAction::Storage => {
            let v: Value =
                get_json(client, &format!("{base_url}/api/v1/workspaces/storage")).await?;
            print_output(&v, json_out, |val| {
                println!("sandboxes_root: {}", val["root_path"].as_str().unwrap_or(""));
                println!(
                    "blob_cache:     {} ({})",
                    val["blob_cache_path"].as_str().unwrap_or(""),
                    fmt_bytes(val["blob_cache_bytes"].as_u64().unwrap_or(0))
                );
                println!(
                    "total_usage:    {} / {}",
                    fmt_bytes(val["total_bytes"].as_u64().unwrap_or(0)),
                    fmt_bytes(val["quota_total_bytes"].as_u64().unwrap_or(0))
                );
                if let Some(items) = val["items"].as_array() {
                    for it in items {
                        println!(
                            "  - {} [{} | {}] {} ({} files) path={}",
                            it["projection_id"].as_str().unwrap_or(""),
                            it["role"].as_str().unwrap_or(""),
                            it["status"].as_str().unwrap_or(""),
                            fmt_bytes(it["size_bytes"].as_u64().unwrap_or(0)),
                            it["file_count"],
                            it["local_path"].as_str().unwrap_or("-"),
                        );
                    }
                }
            });
            Ok(())
        }
        WorkspaceAction::Gc => {
            let v: Value = post_json(
                client,
                &format!("{base_url}/api/v1/workspaces/storage/gc"),
                &json!({}),
            )
            .await?;
            print_output(&v, json_out, |val| {
                println!(
                    "GC complete: deleted_sandboxes={} removed_blobs={} reclaimed={}",
                    val["deleted_sandboxes"].as_array().map(|a| a.len()).unwrap_or(0),
                    val["removed_blobs"],
                    fmt_bytes(val["reclaimed_bytes"].as_u64().unwrap_or(0))
                );
            });
            Ok(())
        }
        WorkspaceAction::Delete { id } => {
            let v: Value = delete_json(
                client,
                &format!(
                    "{base_url}/api/v1/workspaces/projections/{}",
                    urlencoding_simple(&id)
                ),
            )
            .await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Deleted projection '{}': removed_sandboxes={} removed_blobs={} reclaimed={}",
                    id,
                    val["deleted_sandboxes"].as_array().map(|a| a.len()).unwrap_or(0),
                    val["removed_blobs"],
                    fmt_bytes(val["reclaimed_bytes"].as_u64().unwrap_or(0))
                );
            });
            Ok(())
        }
    }
}

async fn run_federation(
    action: FederationAction,
    client: &reqwest::Client,
    base_url: &str,
    json_out: bool,
) -> Result<()> {
    match action {
        FederationAction::Status => {
            let v: Value = get_json(
                client,
                &format!("{base_url}/api/v1/federation/status?check_update=1"),
            )
            .await?;
            print_output(&v, json_out, |val| {
                let cfg = &val["config"];
                println!(
                    "node_id={} name=\"{}\" enabled={} listen_mode={} bind={} discovery_port={}",
                    cfg["node_id"].as_str().unwrap_or(""),
                    cfg["display_name"].as_str().unwrap_or(""),
                    cfg["enabled"],
                    cfg["listen_mode"].as_str().unwrap_or(""),
                    val["bind_addr"].as_str().unwrap_or(""),
                    val["discovery_port"],
                );
                if let Some(ext) = cfg["external_url"].as_str() {
                    println!("external_url: {ext}");
                }
                if let Some(origin) = cfg["relay_url"].as_str() {
                    println!("relay_url={origin}");
                }
                let iroh_enabled = cfg["iroh_enabled"].as_bool().unwrap_or(true);
                let iroh_mode = cfg["iroh_relay_mode"].as_str().unwrap_or("default");
                let iroh_installed = val["iroh_module_installed"].as_bool().unwrap_or(false);
                let iroh_online = val["iroh_online"].as_bool().unwrap_or(false);
                let mut iroh_line = format!(
                    "iroh: installed={iroh_installed} enabled={iroh_enabled} online={iroh_online} relay_mode={iroh_mode}"
                );
                if let Some(ver) = val["iroh_module_version"].as_str() {
                    iroh_line.push_str(&format!(" version={ver}"));
                }
                if let Some(iu) = val["iroh_url"].as_str() {
                    iroh_line.push_str(&format!(" url={iu}"));
                }
                if let Some(hr) = val["iroh_home_relay"].as_str() {
                    iroh_line.push_str(&format!(" home_relay={hr}"));
                }
                if let Some(ie) = val["iroh_error"].as_str() {
                    iroh_line.push_str(&format!(" error=\"{ie}\""));
                }
                println!("{iroh_line}");
                print_iroh_update_hint(val);
                if let Some(urls) = val["lan_urls"].as_array()
                    && !urls.is_empty()
                {
                    let joined: Vec<&str> = urls.iter().filter_map(|u| u.as_str()).collect();
                    println!("lan_urls: {}", joined.join(", "));
                }
                if let Some(hubs) = val["hubs"].as_array() {
                    println!("remote_hubs ({}):", hubs.len());
                    for h in hubs {
                        let transport = h["transport_kind"]
                            .as_str()
                            .map(|t| format!(" transport={t}"))
                            .unwrap_or_default();
                        let rtt = h["latency_ms"]
                            .as_u64()
                            .map(|ms| format!(" rtt={ms}ms"))
                            .unwrap_or_default();
                        println!(
                            "  - {} [{}] prefix={} online={}{}{} url={} peers={}",
                            h["id"].as_str().unwrap_or(""),
                            h["display_name"].as_str().unwrap_or(""),
                            h["peer_prefix"].as_str().unwrap_or(""),
                            h["online"],
                            transport,
                            rtt,
                            h["url"].as_str().unwrap_or(""),
                            h["remote_peers"].as_array().map_or(0, |a| a.len()),
                        );
                    }
                }
                if let Some(lan) = val["discovered_lan_nodes"].as_array()
                    && !lan.is_empty()
                {
                    println!("discovered_lan_nodes ({}):", lan.len());
                    for n in lan {
                        println!(
                            "  - {} \"{}\" ({}) url={} peers={} paired={}",
                            n["node_id"].as_str().unwrap_or(""),
                            n["display_name"].as_str().unwrap_or(""),
                            n["os"].as_str().unwrap_or(""),
                            n["url"].as_str().unwrap_or(""),
                            n["peer_count"],
                            n["already_paired"],
                        );
                    }
                }
                if let Some(reqs) = val["pending_pair_requests"].as_array()
                    && !reqs.is_empty()
                {
                    println!("pending_pair_requests ({}):", reqs.len());
                    for r in reqs {
                        println!(
                            "  - {} from \"{}\" ({}) code={} url={}",
                            r["request_id"].as_str().unwrap_or(""),
                            r["from_name"].as_str().unwrap_or(""),
                            r["from_ip"].as_str().unwrap_or(""),
                            r["verification_code"].as_str().unwrap_or(""),
                            r["from_url"].as_str().unwrap_or(""),
                        );
                    }
                }
            });
            Ok(())
        }
        FederationAction::Enable | FederationAction::Disable => {
            let enabled = matches!(action, FederationAction::Enable);
            let req = UpdateFederationConfigRequest {
                enabled: Some(enabled),
                ..Default::default()
            };
            let v: Value =
                put_json(client, &format!("{base_url}/api/v1/federation/config"), &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Federation enabled={} (listen_mode={})",
                    val["enabled"],
                    val["listen_mode"].as_str().unwrap_or("")
                );
            });
            Ok(())
        }
        FederationAction::Config {
            name,
            listen,
            discoverable,
            allow_lan_pairing,
            external_url,
            clear_external_url,
            allow_any_tunnel_host,
            allow_remote_verify_cmd,
            allow_unbound_node_identity,
            allowed_hosts,
            iroh,
            iroh_relay_mode,
            iroh_relay_url,
            clear_iroh_relay_url,
            relay_url,
            clear_relay_url,
            workspace_projection,
            projection_max_mb,
            projection_total_max_mb,
            projection_ttl_hours,
            projection_auto_apply,
        } => {
            let listen_mode = match listen.as_deref().map(str::trim) {
                None => None,
                Some("loopback") | Some("loopback_only") => {
                    Some(FederationListenMode::LoopbackOnly)
                }
                Some("lan") | Some("lan_all_interfaces") | Some("all") => {
                    Some(FederationListenMode::LanAllInterfaces)
                }
                Some(other) => {
                    anyhow::bail!("invalid --listen '{other}'; expected loopback | lan")
                }
            };
            let relay_mode_patch = match iroh_relay_mode.as_deref().map(str::trim) {
                None => None,
                Some(raw) => match IrohRelayMode::parse_str(raw) {
                    Some(m) => Some(m),
                    None => anyhow::bail!(
                        "invalid --iroh-relay-mode '{raw}'; expected default | custom | disabled"
                    ),
                },
            };
            let ext_patch = if clear_external_url {
                Some(None)
            } else {
                external_url.map(Some)
            };
            let iroh_relay_url_patch = if clear_iroh_relay_url {
                Some(None)
            } else {
                iroh_relay_url.map(Some)
            };
            let hosts_patch = allowed_hosts.map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            });
            let req = UpdateFederationConfigRequest {
                display_name: name,
                enabled: None,
                listen_mode,
                discoverable,
                allow_lan_pairing,
                external_url: ext_patch,
                allowed_hosts: hosts_patch,
                allow_any_tunnel_host,
                allow_remote_verify_cmd,
                iroh_enabled: iroh,
                iroh_relay_mode: relay_mode_patch,
                iroh_custom_relay_url: iroh_relay_url_patch,
                relay_url: if clear_relay_url { Some(String::new()) } else { relay_url },
                allow_query_token_grace: None,
                allow_unbound_node_identity,
                workspace_projection_enabled: workspace_projection,
                projection_max_file_bytes: None,
                projection_max_bytes: projection_max_mb.map(|mb| mb.saturating_mul(1024 * 1024)),
                projection_max_total_bytes: projection_total_max_mb
                    .map(|mb| mb.saturating_mul(1024 * 1024)),
                projection_max_file_count: None,
                projection_sandbox_ttl_secs: projection_ttl_hours.map(|h| h.saturating_mul(3600)),
                projection_auto_apply,
            };
            let v: Value =
                put_json(client, &format!("{base_url}/api/v1/federation/config"), &req).await?;
            let status_after: Option<Value> = if listen_mode.is_some() {
                get_json(client, &format!("{base_url}/api/v1/federation/status"))
                    .await
                    .ok()
            } else {
                None
            };
            print_output(&v, json_out, |val| {
                println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
                if let Some(st) = &status_after {
                    if let Some(bind_addr) = st.get("bind_addr").and_then(|b| b.as_str()) {
                        println!("Live bind address: {bind_addr}");
                    }
                    if let Some(err) = st.get("bind_error").and_then(|e| e.as_str()) {
                        println!("Warning: {err}");
                    }
                }
            });
            Ok(())
        }
        FederationAction::Token { action } => match action {
            FederationTokenAction::List => {
                let v: Value =
                    get_json(client, &format!("{base_url}/api/v1/federation/status")).await?;
                let tokens = v["config"]["inbound_tokens"].clone();
                print_output(&tokens, json_out, |val| {
                    if let Some(arr) = val.as_array() {
                        if arr.is_empty() {
                            println!("No federation tokens configured.");
                        } else {
                            for t in arr {
                                let scopes = t["scopes"]
                                    .as_array()
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|x| x.as_str())
                                            .collect::<Vec<_>>()
                                            .join(",")
                                    })
                                    .unwrap_or_default();
                                println!(
                                    "{}  {}  {}  node={}  scopes=[{}]",
                                    t["id"].as_str().unwrap_or(""),
                                    t["label"].as_str().unwrap_or(""),
                                    t["token_preview"].as_str().unwrap_or(""),
                                    t["remote_node_id"].as_str().unwrap_or("-"),
                                    scopes,
                                );
                            }
                        }
                    }
                });
                Ok(())
            }
            FederationTokenAction::Create {
                label,
                node_id,
                scopes,
                preset,
            } => {
                let mut scopes_patch: Option<Vec<String>> = match (scopes, preset.as_deref()) {
                    (Some(_), Some(_)) => {
                        anyhow::bail!("use either --scopes or --preset, not both")
                    }
                    (Some(raw), None) => {
                        let parsed: Vec<String> = raw
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if parsed.is_empty() {
                            anyhow::bail!("--scopes requires at least one comma-separated scope");
                        }
                        Some(parsed)
                    }
                    (None, Some(preset_str)) => match preset_str.trim().to_ascii_lowercase().as_str() {
                        "full" => Some(vec![FEDERATION_FULL.to_string()]),
                        "cloud-peer" | "cloud_peer" => Some(
                            CLOUD_PEER_MINIMAL_SCOPES
                                .iter()
                                .map(|s| (*s).to_string())
                                .collect(),
                        ),
                        other => anyhow::bail!(
                            "unknown --preset '{other}' (expected: full | cloud-peer)"
                        ),
                    },
                    (None, None) => None,
                };
                if let Some(raw_scopes) = scopes_patch.take() {
                    scopes_patch = Some(
                        normalize_federation_scopes(Some(raw_scopes))
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?,
                    );
                }
                let req = CreateFederationTokenRequest {
                    label,
                    remote_node_id: node_id,
                    scopes: scopes_patch,
                    preset,
                };
                let v: Value =
                    post_json(client, &format!("{base_url}/api/v1/federation/tokens"), &req)
                        .await?;
                print_output(&v, json_out, |val| {
                    let scopes_display = val["summary"]["scopes"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    println!(
                        "Created token id={} label=\"{}\" node={} scopes=[{}]\nToken (save now, shown once): {}",
                        val["summary"]["id"].as_str().unwrap_or(""),
                        val["summary"]["label"].as_str().unwrap_or(""),
                        val["summary"]["remote_node_id"].as_str().unwrap_or("-"),
                        scopes_display,
                        val["token"].as_str().unwrap_or(""),
                    );
                });
                Ok(())
            }
            FederationTokenAction::Revoke { id } => {
                let url = format!(
                    "{base_url}/api/v1/federation/tokens/{}",
                    urlencoding_simple(&id)
                );
                let v: Value =
                    send_json(client, reqwest::Method::DELETE, &url, Option::<&()>::None).await?;
                print_output(&v, json_out, |_| println!("Revoked token {id}"));
                Ok(())
            }
        },
        FederationAction::Hubs => {
            let v: Value =
                get_json(client, &format!("{base_url}/api/v1/federation/hubs")).await?;
            print_output(&v, json_out, |val| {
                if let Some(arr) = val.as_array() {
                    if arr.is_empty() {
                        println!("No remote hubs configured.");
                    } else {
                        for h in arr {
                            println!(
                                "{}  {}  prefix={}  online={}  latency={:?}ms  url={}",
                                h["id"].as_str().unwrap_or(""),
                                h["display_name"].as_str().unwrap_or(""),
                                h["peer_prefix"].as_str().unwrap_or(""),
                                h["online"],
                                h["latency_ms"].as_u64(),
                                h["url"].as_str().unwrap_or(""),
                            );
                        }
                    }
                }
            });
            Ok(())
        }
        FederationAction::Add {
            name,
            hub_url,
            token,
            prefix,
            fallback_urls,
            no_auto_sync,
        } => {
            let req = CreateRemoteHubRequest {
                display_name: name,
                url: hub_url,
                fallback_urls,
                auth_token: token,
                peer_prefix: prefix,
                enabled: true,
                auto_sync_peers: !no_auto_sync,
                exposed_remote_peers: None,
            };
            let v: Value =
                post_json(client, &format!("{base_url}/api/v1/federation/hubs"), &req).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Added remote hub {} ({}) prefix={} online={}",
                    val["id"].as_str().unwrap_or(""),
                    val["display_name"].as_str().unwrap_or(""),
                    val["peer_prefix"].as_str().unwrap_or(""),
                    val["online"],
                );
            });
            Ok(())
        }
        FederationAction::Remove { id } => {
            let url = format!(
                "{base_url}/api/v1/federation/hubs/{}",
                urlencoding_simple(&id)
            );
            let v: Value =
                send_json(client, reqwest::Method::DELETE, &url, Option::<&()>::None).await?;
            print_output(&v, json_out, |_| println!("Removed remote hub {id}"));
            Ok(())
        }
        FederationAction::Test { id } => {
            let url = format!(
                "{base_url}/api/v1/federation/hubs/{}/test",
                urlencoding_simple(&id)
            );
            let v: Value = post_json(client, &url, &json!({})).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "ok={} connected_url={} latency={}ms peers={}",
                    val["ok"],
                    val["connected_url"].as_str().unwrap_or("-"),
                    val["latency_ms"],
                    val["remote_peers"].as_array().map_or(0, |a| a.len()),
                );
                if let Some(err) = val["error"].as_str() {
                    println!("error: {err}");
                }
            });
            Ok(())
        }
        FederationAction::Sync { id } => {
            let url = format!(
                "{base_url}/api/v1/federation/hubs/{}/sync",
                urlencoding_simple(&id)
            );
            let v: Value = post_json(client, &url, &json!({})).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "synced ok={} peers={}",
                    val["ok"],
                    val["remote_peers"].as_array().map_or(0, |a| a.len()),
                );
            });
            Ok(())
        }
        FederationAction::Discover => {
            let v: Value =
                get_json(client, &format!("{base_url}/api/v1/federation/lan-nodes")).await?;
            print_output(&v, json_out, |val| {
                if let Some(arr) = val.as_array() {
                    if arr.is_empty() {
                        println!("No LAN Flock nodes discovered yet.");
                    } else {
                        for n in arr {
                            println!(
                                "{}  \"{}\"  ({})  {}  peers={}  paired={}",
                                n["node_id"].as_str().unwrap_or(""),
                                n["display_name"].as_str().unwrap_or(""),
                                n["os"].as_str().unwrap_or(""),
                                n["url"].as_str().unwrap_or(""),
                                n["peer_count"],
                                n["already_paired"],
                            );
                        }
                    }
                }
            });
            Ok(())
        }
        FederationAction::Pair { target, prefix } => {
            let target_url = if target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with("iroh://")
            {
                target
            } else {
                let nodes: Value =
                    get_json(client, &format!("{base_url}/api/v1/federation/lan-nodes")).await?;
                nodes
                    .as_array()
                    .and_then(|arr| {
                        arr.iter().find(|n| {
                            n["node_id"].as_str() == Some(target.as_str())
                                || n["display_name"].as_str() == Some(target.as_str())
                        })
                    })
                    .and_then(|n| n["url"].as_str())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        anyhow::anyhow!("no discovered LAN node matching '{target}' (or pass http://ip:port)")
                    })?
            };
            let req = PairInitiateRequest {
                target_url,
                peer_prefix: prefix,
            };
            let v: Value = post_json(
                client,
                &format!("{base_url}/api/v1/federation/pair/initiate"),
                &req,
            )
            .await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Pairing requested to \"{}\" ({})\nVerification code: {}\nRequest ID: {}",
                    val["target_name"].as_str().unwrap_or(""),
                    val["target_url"].as_str().unwrap_or(""),
                    val["verification_code"].as_str().unwrap_or(""),
                    val["request_id"].as_str().unwrap_or(""),
                );
            });
            Ok(())
        }
        FederationAction::Requests => {
            let v: Value =
                get_json(client, &format!("{base_url}/api/v1/federation/pair/requests")).await?;
            print_output(&v, json_out, |val| {
                println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
            });
            Ok(())
        }
        FederationAction::Approve { request_id } => {
            let url = format!(
                "{base_url}/api/v1/federation/pair/requests/{}/approve",
                urlencoding_simple(&request_id)
            );
            let v: Value = post_json(client, &url, &json!({})).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Approved pairing request {} from \"{}\"",
                    val["request_id"].as_str().unwrap_or(&request_id),
                    val["from_name"].as_str().unwrap_or(""),
                );
            });
            Ok(())
        }
        FederationAction::Reject { request_id } => {
            let url = format!(
                "{base_url}/api/v1/federation/pair/requests/{}/reject",
                urlencoding_simple(&request_id)
            );
            let v: Value = post_json(client, &url, &json!({})).await?;
            print_output(&v, json_out, |val| {
                println!(
                    "Rejected pairing request {}",
                    val["request_id"].as_str().unwrap_or(&request_id),
                );
            });
            Ok(())
        }
        FederationAction::Invite { action } => match action {
            FederationInviteAction::Create { label, ttl } => {
                let req = CreateFederationInviteRequest {
                    label,
                    ttl_secs: Some(ttl),
                };
                let v: Value =
                    post_json(client, &format!("{base_url}/api/v1/federation/invites"), &req)
                        .await?;
                print_output(&v, json_out, |val| {
                    let invite_id = val["summary"]["invite_id"].as_str().unwrap_or("");
                    let invite_label = val["summary"]["label"].as_str().unwrap_or("");
                    let expires_at = val["summary"]["expires_at"].as_i64().unwrap_or(0);
                    let code = val["invite_code"].as_str().unwrap_or("");
                    println!("Created one-time federation invite {invite_id} (label={invite_label}, expires_at={expires_at})");
                    println!("{code}");
                });
                Ok(())
            }
            FederationInviteAction::List => {
                let v: Value =
                    get_json(client, &format!("{base_url}/api/v1/federation/invites")).await?;
                print_output(&v, json_out, |val| {
                    if let Some(arr) = val.as_array() {
                        if arr.is_empty() {
                            println!("No active federation invites.");
                        } else {
                            for item in arr {
                                println!(
                                    "{}  label=\"{}\"  expires_at={}  consumed={}  url={}",
                                    item["invite_id"].as_str().unwrap_or(""),
                                    item["label"].as_str().unwrap_or(""),
                                    item["expires_at"],
                                    item["consumed"],
                                    item["url"].as_str().unwrap_or(""),
                                );
                            }
                        }
                    }
                });
                Ok(())
            }
            FederationInviteAction::Revoke { id } => {
                let url = format!(
                    "{base_url}/api/v1/federation/invites/{}",
                    urlencoding_simple(&id)
                );
                let v: Value = delete_json(client, &url).await?;
                print_output(&v, json_out, |val| {
                    println!(
                        "Revoked federation invite {} (revoked={})",
                        val["id"].as_str().unwrap_or(&id),
                        val["revoked"],
                    );
                });
                Ok(())
            }
        },
        FederationAction::Connect {
            invite_code,
            prefix,
        } => {
            let req = RedeemFederationInviteClientRequest {
                invite_code,
                peer_prefix: prefix,
            };
            let v: Value = post_json(
                client,
                &format!("{base_url}/api/v1/federation/invites/connect"),
                &req,
            )
            .await?;
            print_output(&v, json_out, |val| {
                let hub_name = val["hub"]["name"].as_str().unwrap_or("");
                let hub_id = val["hub"]["id"].as_str().unwrap_or("");
                let prefix_out = val["hub"]["peer_prefix"].as_str().unwrap_or("");
                let synced = val["synced_peers"].as_u64().unwrap_or(0);
                let bidirectional = val["bidirectional"].as_bool().unwrap_or(false);
                println!(
                    "Connected to \"{hub_name}\" ({hub_id}, prefix={prefix_out}, synced_peers={synced}, bidirectional={bidirectional})"
                );
            });
            Ok(())
        }
        FederationAction::Iroh { action } => match action {
            FederationIrohAction::Status => {
                let v: Value = get_json(
                    client,
                    &format!("{base_url}/api/v1/federation/status?check_update=1"),
                )
                .await?;
                let summary = json!({
                    "installed": v["iroh_module_installed"],
                    "path": v["iroh_module_path"],
                    "version": v["iroh_module_version"],
                    "downloading": v["iroh_module_downloading"],
                    "download_progress": v["iroh_module_download_progress"],
                    "download_error": v["iroh_module_download_error"],
                    "update_available": v["iroh_module_update_available"],
                    "latest_version": v["iroh_module_latest_version"],
                    "enabled": v["config"]["iroh_enabled"],
                    "relay_mode": v["config"]["iroh_relay_mode"],
                    "online": v["iroh_online"],
                    "iroh_url": v["iroh_url"],
                    "home_relay": v["iroh_home_relay"],
                    "error": v["iroh_error"],
                });
                print_output(&summary, json_out, |val| {
                    println!(
                        "installed={} enabled={} online={} relay_mode={}",
                        val["installed"],
                        val["enabled"],
                        val["online"],
                        val["relay_mode"].as_str().unwrap_or("default"),
                    );
                    if let Some(p) = val["path"].as_str() {
                        println!("path: {p}");
                    }
                    if let Some(ver) = val["version"].as_str() {
                        println!("version: {ver}");
                    }
                    if let Some(u) = val["iroh_url"].as_str() {
                        println!("iroh_url: {u}");
                    }
                    if let Some(r) = val["home_relay"].as_str() {
                        println!("home_relay: {r}");
                    }
                    if let Some(e) = val["error"].as_str() {
                        println!("error: {e}");
                    }
                    if let Some(e) = val["download_error"].as_str() {
                        println!("download_error: {e}");
                    }
                    if let Some(latest) = val["latest_version"].as_str() {
                        println!("latest_version: {latest}");
                    }
                    let update_available = val["update_available"].as_bool().unwrap_or(false);
                    println!("update_available: {update_available}");
                    if update_available {
                        println!("hint: run `flock federation iroh update` to upgrade the module");
                    }
                });
                Ok(())
            }
            FederationIrohAction::Update => {
                let v: Value = post_json(
                    client,
                    &format!("{base_url}/api/v1/federation/iroh/update"),
                    &json!({}),
                )
                .await?;
                if !json_out {
                    println!("Updating flock-iroh-gateway module...");
                }
                // The module is already installed during an upgrade, so completion is
                // signalled by `iroh_module_downloading` turning false, never by `installed`.
                let mut seen_downloading = v["downloading"].as_bool() == Some(true)
                    || v["iroh_module_downloading"].as_bool() == Some(true);
                let mut idle_polls = 0u32;
                let st: Value = loop {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    let st: Value =
                        get_json(client, &format!("{base_url}/api/v1/federation/status")).await?;
                    if st["iroh_module_downloading"].as_bool() == Some(true) {
                        seen_downloading = true;
                        idle_polls = 0;
                        continue;
                    }
                    if seen_downloading || st["iroh_module_download_error"].as_str().is_some() {
                        break st;
                    }
                    // Download may not have started yet; allow a short grace window.
                    idle_polls += 1;
                    if idle_polls >= 5 {
                        break st;
                    }
                };
                if let Some(err) = st["iroh_module_download_error"]
                    .as_str()
                    .filter(|e| !e.is_empty())
                {
                    anyhow::bail!("Iroh module update failed: {err}");
                }
                let summary = json!({
                    "installed": st["iroh_module_installed"],
                    "version": st["iroh_module_version"],
                    "path": st["iroh_module_path"],
                    "update_available": st["iroh_module_update_available"],
                    "latest_version": st["iroh_module_latest_version"],
                });
                print_output(&summary, json_out, |val| {
                    println!(
                        "Updated flock-iroh-gateway to version {}",
                        val["version"].as_str().unwrap_or("unknown")
                    );
                    if let Some(p) = val["path"].as_str() {
                        println!("path: {p}");
                    }
                });
                Ok(())
            }
            FederationIrohAction::Install => {
                let v: Value = post_json(
                    client,
                    &format!("{base_url}/api/v1/federation/iroh/install"),
                    &json!({}),
                )
                .await?;
                if json_out || v["installed"].as_bool() == Some(true) {
                    print_output(&v, json_out, |val| {
                        println!("{}", val["message"].as_str().unwrap_or("OK"));
                        if let Some(p) = val["path"].as_str() {
                            println!("path: {p}");
                        }
                    });
                    return Ok(());
                }
                println!("Downloading optional flock-iroh-gateway module...");
                loop {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    let st: Value =
                        get_json(client, &format!("{base_url}/api/v1/federation/status")).await?;
                    if st["iroh_module_installed"].as_bool() == Some(true) {
                        println!(
                            "Installed flock-iroh-gateway at {}",
                            st["iroh_module_path"].as_str().unwrap_or("")
                        );
                        if let Some(u) = st["iroh_url"].as_str() {
                            println!("iroh_url: {u}");
                        }
                        return Ok(());
                    }
                    if st["iroh_module_downloading"].as_bool() != Some(true) {
                        let err = st["iroh_module_download_error"]
                            .as_str()
                            .unwrap_or("download failed");
                        anyhow::bail!("Iroh module install failed: {err}");
                    }
                }
            }
            FederationIrohAction::Uninstall => {
                let v: Value = delete_json(
                    client,
                    &format!("{base_url}/api/v1/federation/iroh/install"),
                )
                .await?;
                print_output(&v, json_out, |val| {
                    println!("{}", val["message"].as_str().unwrap_or("Uninstalled"));
                });
                Ok(())
            }
        },
    }
}

async fn run_daemon(addr_override: Option<String>) -> Result<()> {
    let home = flock_home();
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(logs_dir())?;

    let token =
        load_or_create_auth_token(&home).context("failed to load or create daemon auth token")?;
    let admin_token = load_or_create_admin_token(&home)
        .context("failed to load or create daemon admin token")?;

    let pid_file = pid_path();
    let lock_file = lock_path();
    if let Ok(mut lf) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&lock_file)
    {
        let _ = writeln!(lf, "{}", std::process::id());
    }
    std::fs::write(&pid_file, format!("{}\n", std::process::id()))?;

    let store = FlockStore::open(&home).context("failed to open flock SQLite store")?;
    let state = flock_hub::HubState::for_daemon(store, Some(token), Some(admin_token));
    state.spawn_background_index();

    let env_set = std::env::var("FLOCK_ADDR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let fixed_bind_addr = addr_override.is_some() || env_set;
    let (addr, initial_bind_error) = match addr_override {
        Some(a) => (a, None),
        None if env_set => (flock_addr(), None),
        None => {
            let fed_cfg = load_federation_config(&federation_config_path());
            if fed_cfg.enabled && fed_cfg.listen_mode == FederationListenMode::LanAllInterfaces {
                let port = DEFAULT_FLOCK_ADDR
                    .rsplit_once(':')
                    .and_then(|(_, p)| p.parse::<u16>().ok())
                    .unwrap_or(47200);
                (format!("0.0.0.0:{port}"), None)
            } else {
                (flock_addr(), None)
            }
        }
    };
    let (listener, bind_err) = match TcpListener::bind(&addr).await {
        Ok(l) => (l, initial_bind_error),
        Err(err) if !fixed_bind_addr && addr.starts_with("0.0.0.0:") => {
            let fallback = flock_addr();
            let fb = TcpListener::bind(&fallback)
                .await
                .with_context(|| format!("failed to bind flockd on {addr} and fallback {fallback}"))?;
            let msg = format!("Failed to bind {addr} ({err}); fell back to {fallback}");
            tracing::warn!("{msg}");
            (fb, Some(msg))
        }
        Err(err) => {
            return Err(err).with_context(|| format!("failed to bind flockd on {addr}"));
        }
    };
    if let Some(msg) = bind_err {
        state.federation.set_bind_error(Some(msg)).await;
    }

    tracing::info!(
        addr = %listener.local_addr()?,
        home = %home.display(),
        "flockd listening"
    );

    let serve_fut = flock_hub::serve_with_rebind(listener, state, fixed_bind_addr);
    tokio::select! {
        res = serve_fut => {
            let _ = std::fs::remove_file(&pid_file);
            let _ = std::fs::remove_file(&lock_file);
            res?;
        }
        sig = daemon_shutdown_signal() => {
            tracing::info!(signal = sig, "shutting down flockd");
            let _ = std::fs::remove_file(&pid_file);
            let _ = std::fs::remove_file(&lock_file);
        }
    }
    Ok(())
}

async fn daemon_shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => "SIGINT",
                    _ = sigterm.recv() => "SIGTERM",
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                "SIGINT"
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

fn urlencode_simple(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
async fn run_service(
    action: ServiceAction,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        run_service_macos(action, client, base_url, as_json).await
    }
    #[cfg(target_os = "linux")]
    {
        run_service_linux(action, client, base_url, as_json).await
    }
    #[cfg(target_os = "windows")]
    {
        run_service_windows(action, client, base_url, as_json).await
    }
}

#[cfg(target_os = "macos")]
async fn run_service_macos(
    action: ServiceAction,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let plist_path = launchd_plist_path();
    match action {
        ServiceAction::Install => {
            let exe = resolve_launchd_executable()?;
            let log_dir = logs_dir();
            std::fs::create_dir_all(&log_dir)?;
            let launchd_log = log_dir.join("launchd.log");
            if let Some(parent) = plist_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let flock_home_override = std::env::var_os("FLOCK_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let plist_xml = build_launchd_plist(&exe, &launchd_log, flock_home_override.as_deref());
            std::fs::write(&plist_path, plist_xml.as_bytes())?;

            let domain = launchd_gui_domain()?;
            // Best-effort bootout if already loaded
            let _ = Command::new("launchctl")
                .args(["bootout", &domain])
                .arg(&plist_path)
                .output();
            let boot_out = Command::new("launchctl")
                .args(["bootstrap", &domain])
                .arg(&plist_path)
                .output()
                .context("failed to execute launchctl bootstrap")?;
            if !boot_out.status.success() {
                let stderr = String::from_utf8_lossy(&boot_out.stderr);
                anyhow::bail!("launchctl bootstrap failed: {}", stderr.trim());
            }

            let val = json!({
                "installed": true,
                "label": LAUNCHD_LABEL,
                "plist": plist_path,
                "log": launchd_log,
            });
            print_output(&val, as_json, |_| {
                println!("Installed and started LaunchAgent {LAUNCHD_LABEL}");
                println!("plist: {}", plist_path.display());
                println!("log:   {}", launchd_log.display());
            });
            Ok(())
        }
        ServiceAction::Uninstall => {
            let domain = launchd_gui_domain()?;
            let _ = Command::new("launchctl")
                .args(["bootout", &domain])
                .arg(&plist_path)
                .output();
            let removed = if plist_path.exists() {
                std::fs::remove_file(&plist_path)?;
                true
            } else {
                false
            };
            let val = json!({
                "uninstalled": true,
                "label": LAUNCHD_LABEL,
                "removed_plist": removed,
                "plist": plist_path,
            });
            print_output(&val, as_json, |_| {
                println!("Uninstalled LaunchAgent {LAUNCHD_LABEL} (removed_plist={removed})");
            });
            Ok(())
        }
        ServiceAction::Restart => {
            let domain = launchd_gui_domain()?;
            let target = format!("{domain}/{LAUNCHD_LABEL}");
            let kick = Command::new("launchctl")
                .args(["kickstart", "-k", &target])
                .output()
                .context("failed to execute launchctl kickstart")?;
            if !kick.status.success() {
                if plist_path.exists() {
                    let boot = Command::new("launchctl")
                        .args(["bootstrap", &domain])
                        .arg(&plist_path)
                        .output()
                        .context("failed to execute launchctl bootstrap")?;
                    if !boot.status.success() {
                        let stderr = String::from_utf8_lossy(&boot.stderr);
                        anyhow::bail!("launchctl kickstart/bootstrap failed: {}", stderr.trim());
                    }
                } else {
                    // LaunchAgent not installed (e.g. daemon started by Flock.app directly).
                    // Gracefully SIGTERM the running daemon and spawn a fresh one.
                    let health_url = format!("{base_url}/healthz");
                    let running_pid = match client
                        .get(&health_url)
                        .timeout(Duration::from_millis(900))
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => resp
                            .json::<Value>()
                            .await
                            .ok()
                            .and_then(|v| v["pid"].as_u64())
                            .map(|p| p as u32),
                        _ => std::fs::read_to_string(flock_home().join("flockd.pid"))
                            .ok()
                            .and_then(|s| s.trim().parse::<u32>().ok()),
                    };
                    if let Some(pid) = running_pid.filter(|&p| p > 0) {
                        let _ = Command::new("kill")
                            .args(["-TERM", &pid.to_string()])
                            .status();
                        let stop_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                        while tokio::time::Instant::now() < stop_deadline {
                            let still_up = client
                                .get(&health_url)
                                .timeout(Duration::from_millis(250))
                                .send()
                                .await
                                .is_ok_and(|r| r.status().is_success());
                            if !still_up {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(120)).await;
                        }
                    }
                    let exe = std::env::current_exe().context("failed to locate flock executable")?;
                    let log_dir = logs_dir();
                    std::fs::create_dir_all(&log_dir)?;
                    let log_path = log_dir.join("flockd.log");
                    let (stdout_cfg, stderr_cfg) = match std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_path)
                    {
                        Ok(file) => match file.try_clone() {
                            Ok(err_f) => (
                                std::process::Stdio::from(file),
                                std::process::Stdio::from(err_f),
                            ),
                            Err(_) => (
                                std::process::Stdio::from(file),
                                std::process::Stdio::null(),
                            ),
                        },
                        Err(_) => (std::process::Stdio::null(), std::process::Stdio::null()),
                    };
                    Command::new(&exe)
                        .arg("daemon")
                        .stdin(std::process::Stdio::null())
                        .stdout(stdout_cfg)
                        .stderr(stderr_cfg)
                        .spawn()
                        .context("failed to spawn flockd directly")?;
                    let up_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                    while tokio::time::Instant::now() < up_deadline {
                        if client
                            .get(&health_url)
                            .timeout(Duration::from_millis(300))
                            .send()
                            .await
                            .is_ok_and(|r| r.status().is_success())
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                    let val = json!({
                        "restarted": true,
                        "mode": "direct_process",
                        "label": LAUNCHD_LABEL,
                    });
                    print_output(&val, as_json, |_| {
                        println!("Restarted flockd directly (LaunchAgent {LAUNCHD_LABEL} not installed)");
                    });
                    return Ok(());
                }
            }
            let val = json!({
                "restarted": true,
                "mode": "launchd",
                "label": LAUNCHD_LABEL,
            });
            print_output(&val, as_json, |_| {
                println!("Restarted LaunchAgent {LAUNCHD_LABEL}");
            });
            Ok(())
        }
        ServiceAction::Status => {
            let plist_exists = plist_path.is_file();
            let domain = launchd_gui_domain()?;
            let target = format!("{domain}/{LAUNCHD_LABEL}");
            let print_res = Command::new("launchctl").args(["print", &target]).output();
            let launchd_loaded = print_res.as_ref().is_ok_and(|o| o.status.success());
            let daemon_reachable = client
                .get(format!("{base_url}/healthz"))
                .timeout(Duration::from_secs(2))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());

            let val = json!({
                "label": LAUNCHD_LABEL,
                "plist": plist_path,
                "plist_exists": plist_exists,
                "launchd_loaded": launchd_loaded,
                "daemon_reachable": daemon_reachable,
            });
            print_output(&val, as_json, |_| {
                println!("label:            {LAUNCHD_LABEL}");
                println!("plist:            {} (exists={plist_exists})", plist_path.display());
                println!("launchd_loaded:   {launchd_loaded}");
                println!("daemon_reachable: {daemon_reachable}");
            });
            Ok(())
        }
        ServiceAction::Logs { lines, launchd } => {
            let flockd_log = logs_dir().join("flockd.log");
            let launchd_log = logs_dir().join("launchd.log");
            let chosen = if launchd || !flockd_log.exists() {
                launchd_log
            } else {
                flockd_log
            };
            let tail_lines = if chosen.exists() {
                let raw = std::fs::read_to_string(&chosen)?;
                let all: Vec<&str> = raw.lines().collect();
                let start = all.len().saturating_sub(lines);
                all[start..].iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let val = json!({
                "path": chosen,
                "lines": tail_lines,
            });
            print_output(&val, as_json, |_| {
                println!("=== {} ===", chosen.display());
                for line in &tail_lines {
                    println!("{line}");
                }
            });
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
fn launchd_gui_domain() -> Result<String> {
    let out = Command::new("id")
        .arg("-u")
        .output()
        .context("failed to determine current UID")?;
    if !out.status.success() {
        anyhow::bail!("id -u failed");
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(format!("gui/{uid}"))
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "macos", test))]
const LAUNCHD_ASSOC_BUNDLE_ID: &str = "ai.flock.desktop";

#[cfg(any(target_os = "macos", test))]
fn resolve_launchd_executable_for(
    current: &Path,
    app_bundled: &Path,
    prefer_app_bundle: bool,
) -> PathBuf {
    let in_app_bundle = current
        .ancestors()
        .any(|dir| dir.ends_with("Flock.app/Contents/MacOS"));
    if (in_app_bundle || prefer_app_bundle) && app_bundled.is_file() {
        if let Ok(canon) = app_bundled.canonicalize() {
            return canon;
        }
        return app_bundled.to_path_buf();
    }
    current.to_path_buf()
}

#[cfg(target_os = "macos")]
fn resolve_launchd_executable() -> Result<PathBuf> {
    let current = std::env::current_exe()?.canonicalize()?;
    let app_bundled = Path::new("/Applications/Flock.app/Contents/MacOS/flock");
    let prefer_app = std::env::var("FLOCK_USE_APP_BUNDLE")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    Ok(resolve_launchd_executable_for(&current, app_bundled, prefer_app))
}

#[cfg(any(target_os = "linux", test))]
fn systemd_escape_arg(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(any(target_os = "linux", test))]
fn build_systemd_unit(exe_path: &Path, flock_home_override: Option<&Path>) -> String {
    let exe = systemd_escape_arg(&exe_path.display().to_string());
    let mut env_lines = String::new();
    if let Some(fh) = flock_home_override {
        env_lines.push_str(&format!(
            "Environment=\"FLOCK_HOME={}\"\n",
            fh.display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
        ));
    }
    format!(
        "[Unit]\n\
Description=Flock Multi-Harness Communication Hub Daemon\n\
After=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={exe} daemon\n\
Restart=on-failure\n\
RestartSec=2\n\
{env_lines}\n\
[Install]\n\
WantedBy=default.target\n"
    )
}

#[cfg(target_os = "linux")]
fn systemd_unit_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or_else(|| anyhow::anyhow!("cannot determine HOME or XDG_CONFIG_HOME"))?;
    Ok(base.join("systemd/user/flock.service"))
}

#[cfg(target_os = "linux")]
async fn run_service_linux(
    action: ServiceAction,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let unit_path = systemd_unit_path()?;
    match action {
        ServiceAction::Install => {
            let exe = std::env::current_exe()?.canonicalize()?;
            if let Some(parent) = unit_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let flock_home_override = std::env::var_os("FLOCK_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let unit = build_systemd_unit(&exe, flock_home_override.as_deref());
            std::fs::write(&unit_path, unit.as_bytes())?;

            let reload = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output()
                .context("failed to execute systemctl --user daemon-reload")?;
            if !reload.status.success() {
                anyhow::bail!(
                    "systemctl --user daemon-reload failed: {}",
                    String::from_utf8_lossy(&reload.stderr).trim()
                );
            }
            let enable = Command::new("systemctl")
                .args(["--user", "enable", "--now", "flock.service"])
                .output()
                .context("failed to execute systemctl --user enable --now flock.service")?;
            if !enable.status.success() {
                anyhow::bail!(
                    "systemctl --user enable --now failed: {}",
                    String::from_utf8_lossy(&enable.stderr).trim()
                );
            }
            let val = json!({
                "installed": true,
                "manager": "systemd-user",
                "unit": unit_path,
                "executable": exe,
            });
            print_output(&val, as_json, |_| {
                println!("Installed and started systemd user unit flock.service");
                println!("unit: {}", unit_path.display());
            });
            Ok(())
        }
        ServiceAction::Uninstall => {
            let _ = Command::new("systemctl")
                .args(["--user", "disable", "--now", "flock.service"])
                .output();
            let removed = if unit_path.exists() {
                std::fs::remove_file(&unit_path)?;
                true
            } else {
                false
            };
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
            let val = json!({
                "uninstalled": true,
                "manager": "systemd-user",
                "removed_unit": removed,
                "unit": unit_path,
            });
            print_output(&val, as_json, |_| {
                println!("Uninstalled flock.service (removed_unit={removed})");
            });
            Ok(())
        }
        ServiceAction::Restart => {
            let out = Command::new("systemctl")
                .args(["--user", "restart", "flock.service"])
                .output()
                .context("failed to execute systemctl --user restart flock.service")?;
            if !out.status.success() {
                anyhow::bail!(
                    "systemctl --user restart failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            let val = json!({ "restarted": true, "manager": "systemd-user" });
            print_output(&val, as_json, |_| {
                println!("Restarted systemd user unit flock.service");
            });
            Ok(())
        }
        ServiceAction::Status => {
            let unit_exists = unit_path.is_file();
            let active = Command::new("systemctl")
                .args(["--user", "is-active", "flock.service"])
                .output()
                .is_ok_and(|o| o.status.success());
            let daemon_reachable = check_healthz(client, base_url).await;
            let val = json!({
                "manager": "systemd-user",
                "unit": unit_path,
                "unit_exists": unit_exists,
                "service_active": active,
                "daemon_reachable": daemon_reachable,
            });
            print_output(&val, as_json, |_| {
                println!("manager:          systemd-user");
                println!("unit:             {} (exists={unit_exists})", unit_path.display());
                println!("service_active:   {active}");
                println!("daemon_reachable: {daemon_reachable}");
            });
            Ok(())
        }
        ServiceAction::Logs { lines, launchd: _ } => {
            let flockd_log = logs_dir().join("flockd.log");
            let tail_lines = if flockd_log.exists() {
                let raw = std::fs::read_to_string(&flockd_log)?;
                let all: Vec<&str> = raw.lines().collect();
                let start = all.len().saturating_sub(lines);
                all[start..].iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
            } else {
                let out = Command::new("journalctl")
                    .args(["--user", "-u", "flock.service", "-n", &lines.to_string(), "--no-pager"])
                    .output();
                out.map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
            };
            let val = json!({ "path": flockd_log, "lines": tail_lines });
            print_output(&val, as_json, |_| {
                for line in &tail_lines {
                    println!("{line}");
                }
            });
            Ok(())
        }
    }
}

#[cfg(any(windows, test))]
fn windows_task_command(exe: &Path) -> String {
    // Task Scheduler expects Win32 drive or UNC paths, unlike canonicalize().
    let path = flock_core::strip_windows_verbatim_prefix(&exe.to_string_lossy());
    format!("\"{path}\" daemon")
}

#[test]
fn windows_task_uses_ordinary_drive_and_unc_paths() {
    for (path, expected) in [
        (r"\\?\C:\Program Files\flock.exe", r"C:\Program Files\flock.exe"),
        (r"\\?\UNC\server\share\flock.exe", r"\\server\share\flock.exe"),
        (r"C:\bin\flock.exe", r"C:\bin\flock.exe"),
    ] {
        assert_eq!(windows_task_command(Path::new(path)), format!("\"{expected}\" daemon"));
    }
}

#[cfg(target_os = "windows")]
async fn run_service_windows(
    action: ServiceAction,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    const TASK_NAME: &str = "FlockDaemon";
    match action {
        ServiceAction::Install => {
            let exe = std::env::current_exe()?.canonicalize()?;
            let task_cmd = windows_task_command(&exe);
            let create = flock_core::subprocess::background_command("schtasks")
                .args([
                    "/Create", "/F", "/SC", "ONLOGON", "/TN", TASK_NAME, "/TR", &task_cmd,
                ])
                .output()
                .context("failed to execute schtasks /Create")?;
            if !create.status.success() {
                anyhow::bail!(
                    "schtasks /Create failed: {}",
                    String::from_utf8_lossy(&create.stderr).trim()
                );
            }
            spawn_detached_daemon(&exe)?;
            let val = json!({
                "installed": true,
                "manager": "schtasks",
                "task_name": TASK_NAME,
                "executable": exe,
            });
            print_output(&val, as_json, |_| {
                println!("Installed scheduled task {TASK_NAME} and started flockd");
            });
            Ok(())
        }
        ServiceAction::Uninstall => {
            let out = flock_core::subprocess::background_command("schtasks")
                .args(["/Delete", "/F", "/TN", TASK_NAME])
                .output();
            let removed = out.as_ref().is_ok_and(|o| o.status.success());
            let val = json!({
                "uninstalled": true,
                "manager": "schtasks",
                "task_name": TASK_NAME,
                "removed_task": removed,
            });
            print_output(&val, as_json, |_| {
                println!("Uninstalled scheduled task {TASK_NAME} (removed={removed})");
            });
            Ok(())
        }
        ServiceAction::Restart => {
            let exe = std::env::current_exe()?.canonicalize()?;
            let _ = flock_core::subprocess::background_command("schtasks")
                .args(["/End", "/TN", TASK_NAME])
                .output();
            spawn_detached_daemon(&exe)?;
            let val = json!({ "restarted": true, "manager": "schtasks", "task_name": TASK_NAME });
            print_output(&val, as_json, |_| {
                println!("Restarted flockd via {TASK_NAME}");
            });
            Ok(())
        }
        ServiceAction::Status => {
            let registered = flock_core::subprocess::background_command("schtasks")
                .args(["/Query", "/TN", TASK_NAME])
                .output()
                .is_ok_and(|o| o.status.success());
            let daemon_reachable = check_healthz(client, base_url).await;
            let val = json!({
                "manager": "schtasks",
                "task_name": TASK_NAME,
                "task_registered": registered,
                "daemon_reachable": daemon_reachable,
            });
            print_output(&val, as_json, |_| {
                println!("manager:          schtasks");
                println!("task_name:        {TASK_NAME} (registered={registered})");
                println!("daemon_reachable: {daemon_reachable}");
            });
            Ok(())
        }
        ServiceAction::Logs { lines, launchd: _ } => {
            let flockd_log = logs_dir().join("flockd.log");
            let tail_lines = if flockd_log.exists() {
                let raw = std::fs::read_to_string(&flockd_log)?;
                let all: Vec<&str> = raw.lines().collect();
                let start = all.len().saturating_sub(lines);
                all[start..].iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let val = json!({ "path": flockd_log, "lines": tail_lines });
            print_output(&val, as_json, |_| {
                println!("=== {} ===", flockd_log.display());
                for line in &tail_lines {
                    println!("{line}");
                }
            });
            Ok(())
        }
    }
}

async fn check_healthz(client: &reqwest::Client, base_url: &str) -> bool {
    client
        .get(format!("{base_url}/healthz"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

fn spawn_detached_daemon(exe: &Path) -> Result<()> {
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc_setsid();
                Ok(())
            });
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    cmd.spawn()
        .with_context(|| format!("failed to spawn detached daemon {}", exe.display()))?;
    Ok(())
}

#[cfg(unix)]
fn libc_setsid() -> i32 {
    unsafe extern "C" {
        fn setsid() -> i32;
    }
    unsafe { setsid() }
}

async fn run_init(
    _yes: bool,
    dry_run: bool,
    no_service: bool,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let paths = InstallerPaths::from_env();
    let registry = build_installer_registry();
    let detections = registry.detect_all(&paths)?;

    let mut applied_targets: Vec<Value> = Vec::new();
    let mut skipped_targets: Vec<Value> = Vec::new();
    let mut seen_targets = std::collections::BTreeSet::new();

    for d in &detections {
        if !d.installed || d.applied {
            continue;
        }
        let target: Option<HarnessTarget> =
            serde_json::from_value(Value::String(d.id.clone())).ok();
        let Some(target) = target else {
            skipped_targets.push(json!({
                "id": d.id,
                "reason": "unsupported target mapping",
            }));
            continue;
        };
        if !seen_targets.insert(format!("{target:?}")) {
            continue;
        }
        if dry_run {
            applied_targets.push(json!({
                "id": d.id,
                "dry_run": true,
                "changed": false,
                "message": "would apply Flock integration",
            }));
            continue;
        }
        match registry.apply_target(&paths, target, false) {
            Ok(res) => {
                applied_targets.push(json!({
                    "id": d.id,
                    "dry_run": false,
                    "changed": res.changed,
                    "needs_restart": res.needs_restart,
                    "message": res.message,
                }));
            }
            Err(err) => {
                skipped_targets.push(json!({
                    "id": d.id,
                    "reason": err.to_string(),
                }));
            }
        }
    }

    let mut service_status = "skipped".to_string();
    let mut daemon_reachable = check_healthz(client, base_url).await;
    if !dry_run && !no_service && !daemon_reachable {
        match run_service(ServiceAction::Install, client, base_url, true).await {
            Ok(()) => {
                service_status = "installed".to_string();
                for _ in 0..25 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    if check_healthz(client, base_url).await {
                        daemon_reachable = true;
                        break;
                    }
                }
            }
            Err(err) => {
                service_status = format!("unavailable: {err}");
            }
        }
    } else if daemon_reachable {
        service_status = "already_running".to_string();
    }

    let report = registry.doctor(&paths)?;
    let failed_checks = report.checks.iter().filter(|c| !c.ok).count();
    let val = json!({
        "dry_run": dry_run,
        "detected": detections,
        "applied": applied_targets,
        "skipped": skipped_targets,
        "service_status": service_status,
        "daemon_reachable": daemon_reachable,
        "doctor_checks": report.checks,
        "doctor_failed": failed_checks,
        "next_steps": [
            "flock web",
            "flock federation invite create --label \"My Other PC\"",
            "flock federation connect <flock-invite://v1/...>",
        ],
    });
    print_output(&val, as_json, |_| {
        println!(
            "Flock init complete (dry_run={dry_run}, applied={}, skipped={}, daemon_reachable={daemon_reachable})",
            applied_targets.len(),
            skipped_targets.len(),
        );
        for item in &applied_targets {
            println!(
                "  [+] {}: {}",
                item["id"].as_str().unwrap_or(""),
                item["message"].as_str().unwrap_or(""),
            );
        }
        for item in &skipped_targets {
            println!(
                "  [!] {} skipped: {}",
                item["id"].as_str().unwrap_or(""),
                item["reason"].as_str().unwrap_or(""),
            );
        }
        println!("service: {service_status}");
        if service_status.starts_with("unavailable:") {
            println!("hint: start daemon in foreground with `flock daemon`");
        }
        println!(
            "doctor: {} ok / {} failed",
            report.checks.len().saturating_sub(failed_checks),
            failed_checks
        );
        for c in report.checks.iter().filter(|c| !c.ok) {
            println!("  [FAIL] {}: {}", c.name, c.message);
        }
        println!("\nNext steps:");
        println!("  flock web                                         # open local Web Console");
        println!("  flock federation invite create --label \"Office\"   # generate one-time invite code");
        println!("  flock federation connect <invite-code>            # connect to another computer");
    });
    Ok(())
}

async fn run_web(
    no_open: bool,
    no_start: bool,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let mut reachable = check_healthz(client, base_url).await;
    if !reachable {
        if no_start {
            anyhow::bail!(
                "flockd is not reachable at {base_url}; start it with `flock daemon` or `flock service install`"
            );
        }
        let exe = std::env::current_exe()?.canonicalize()?;
        spawn_detached_daemon(&exe)?;
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if check_healthz(client, base_url).await {
                reachable = true;
                break;
            }
        }
        if !reachable {
            anyhow::bail!(
                "started flockd ({}) but {base_url}/healthz did not become ready within 5s",
                exe.display()
            );
        }
    }

    // Re-read token AFTER daemon boot so a fresh FLOCK_HOME picks up the newly generated admin.token.
    let admin_token = resolve_cli_auth_token().ok_or_else(|| {
        anyhow::anyhow!(
            "admin token not found in {}; start flockd first or set FLOCK_ADMIN_TOKEN",
            flock_home().display()
        )
    })?;
    let resp = client
        .post(format!("{base_url}/api/v1/ui/session"))
        .bearer_auth(&admin_token)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .context("failed to request one-time Web Console session code")?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body["error"].as_str().unwrap_or("request failed");
        anyhow::bail!("HTTP {status} creating Web Console session: {msg}");
    }

    let code = body["code"].as_str().unwrap_or("");
    let expires_at = body["expires_at"].as_i64().unwrap_or(0);
    let url = body["url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}/?code={code}", base_url.trim_end_matches('/')));

    let mut opened = false;
    if !no_open {
        opened = open_url_in_browser(&url);
    }

    let val = json!({
        "url": url,
        "code": code,
        "expires_at": expires_at,
        "expires_in_secs": 30,
        "opened": opened,
        "loopback_only": true,
    });
    print_output(&val, as_json, |_| {
        println!("Local Web Console (loopback-only, one-time URL valid 30s):");
        println!("{url}");
        if no_open {
            let port = base_url
                .rsplit_once(':')
                .and_then(|(_, p)| p.split('/').next())
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(47200);
            println!("Remote SSH hint: ssh -L {port}:127.0.0.1:{port} <user>@<host>");
        } else if !opened {
            println!("(could not launch browser automatically; open the URL above manually)");
        }
    });
    Ok(())
}

fn open_url_in_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).status().is_ok_and(|s| s.success())
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open").arg(url).status().is_ok_and(|s| s.success())
    }
    #[cfg(target_os = "windows")]
    {
        flock_core::subprocess::background_command("powershell")
            .env("FLOCK_OPEN_URL", url)
            .args([
                "-NoProfile", "-NonInteractive", "-Command",
                "Start-Process -FilePath $env:FLOCK_OPEN_URL",
            ])
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        false
    }
}

const CLI_RELEASES_LATEST_URL: &str = "https://github.com/CC19990113/flock/releases/latest";
const CLI_RELEASE_DOWNLOAD_BASE: &str = "https://github.com/CC19990113/flock/releases/download";

fn extract_tag_from_redirect(location: &str) -> Option<String> {
    let idx = location.find("/releases/tag/")?;
    let rest = &location[idx + "/releases/tag/".len()..];
    let tag = rest
        .split(['?', '#', '/'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(tag.to_string())
}

fn cli_release_archive_name(version: &str, os: &str, arch: &str) -> Result<String> {
    let ver = version.trim().trim_start_matches(['v', 'V']);
    let (target, ext) = match (os, arch) {
        ("macos", "aarch64") => ("aarch64-apple-darwin", "tar.gz"),
        ("macos", "x86_64") => ("x86_64-apple-darwin", "tar.gz"),
        ("linux", "x86_64") => ("x86_64-unknown-linux-gnu", "tar.gz"),
        ("linux", "aarch64") => ("aarch64-unknown-linux-gnu", "tar.gz"),
        ("windows", "x86_64") => ("x86_64-pc-windows-msvc", "zip"),
        _ => anyhow::bail!("unsupported platform for self-update: {os}/{arch}"),
    };
    Ok(format!("flock-v{ver}-{target}.{ext}"))
}

fn parse_sha256_manifest(manifest: &str, asset_name: &str) -> Option<String> {
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        let normalized_name = name.trim_start_matches('*');
        if normalized_name == asset_name
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn bytes_to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

async fn run_self_update(check: bool, as_json: bool) -> Result<()> {
    let current_ver = env!("CARGO_PKG_VERSION");
    let ua = format!("flock-cli/{current_ver}");
    let probe_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(&ua)
        .timeout(Duration::from_secs(20))
        .build()?;
    let dl_client = reqwest::Client::builder()
        .user_agent(&ua)
        .timeout(Duration::from_secs(120))
        .build()?;

    let resp = probe_client
        .get(CLI_RELEASES_LATEST_URL)
        .send()
        .await
        .context("failed to probe GitHub Releases latest tag")?;
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| anyhow::anyhow!("missing Location header from releases/latest (HTTP {})", resp.status()))?;
    let tag = extract_tag_from_redirect(location)
        .ok_or_else(|| anyhow::anyhow!("unexpected releases/latest redirect location: {location}"))?;
    let latest_ver = tag.trim_start_matches(['v', 'V']);
    let update_available = is_semver_newer(latest_ver, current_ver);

    if check || !update_available {
        let val = json!({
            "current_version": current_ver,
            "latest_version": latest_ver,
            "tag": tag,
            "update_available": update_available,
            "updated": false,
        });
        print_output(&val, as_json, |_| {
            if update_available {
                println!("Update available: v{current_ver} -> v{latest_ver} (run `flock self-update`)");
            } else {
                println!("flock v{current_ver} is up to date (latest: v{latest_ver}).");
            }
        });
        return Ok(());
    }

    let archive = cli_release_archive_name(latest_ver, std::env::consts::OS, std::env::consts::ARCH)?;
    let base = format!("{CLI_RELEASE_DOWNLOAD_BASE}/{tag}");
    let mut sums_text = None;
    for name in ["SHA256SUMS-cli.txt", "SHA256SUMS.txt"] {
        let r = dl_client.get(format!("{base}/{name}")).send().await;
        if let Ok(resp) = r
            && resp.status().is_success()
            && let Ok(txt) = resp.text().await
        {
            sums_text = Some(txt);
            break;
        }
    }
    let sums_text = sums_text.ok_or_else(|| {
        anyhow::anyhow!("failed to download SHA256SUMS-cli.txt or SHA256SUMS.txt for {tag}")
    })?;
    let expected_sha = parse_sha256_manifest(&sums_text, &archive).ok_or_else(|| {
        anyhow::anyhow!("checksum entry for {archive} not found in release {tag}")
    })?;

    let archive_resp = dl_client
        .get(format!("{base}/{archive}"))
        .send()
        .await
        .with_context(|| format!("failed to download {archive}"))?;
    if !archive_resp.status().is_success() {
        anyhow::bail!("HTTP {} downloading {archive}", archive_resp.status());
    }
    let bytes = archive_resp.bytes().await?;
    let actual_sha = bytes_to_hex_lower(&Sha256::digest(&bytes));
    if actual_sha != expected_sha {
        anyhow::bail!(
            "SHA-256 mismatch for {archive}: expected {expected_sha}, got {actual_sha}"
        );
    }

    let tmp_dir = std::env::temp_dir().join(format!("flock-self-update-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir)?;
    let archive_path = tmp_dir.join(&archive);
    std::fs::write(&archive_path, &bytes)?;

    let extracted_bin = if archive.ends_with(".zip") {
        let file = File::open(&archive_path)?;
        let mut zip = zip::ZipArchive::new(file)?;
        let mut found = None;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name().to_string();
            if name == "flock.exe" || name.ends_with("/flock.exe") {
                let out_path = tmp_dir.join("flock.exe");
                let mut out_file = File::create(&out_path)?;
                std::io::copy(&mut entry, &mut out_file)?;
                found = Some(out_path);
                break;
            }
        }
        found.ok_or_else(|| anyhow::anyhow!("flock.exe not found inside {archive}"))?
    } else {
        let status = flock_core::subprocess::background_command("tar")
            .args(["-xzf"])
            .arg(&archive_path)
            .args(["-C"])
            .arg(&tmp_dir)
            .status()
            .context("failed to execute tar")?;
        if !status.success() {
            anyhow::bail!("tar extraction failed for {archive}");
        }
        let bin = tmp_dir.join("flock");
        if !bin.is_file() {
            anyhow::bail!("extracted flock binary not found in {}", tmp_dir.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&bin)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bin, perms)?;
        }
        bin
    };

    let current_exe = std::env::current_exe()?.canonicalize()?;
    let backup_exe = current_exe.with_extension("bak");
    let staged_exe = current_exe.with_extension("new");
    let _ = std::fs::remove_file(&backup_exe);
    let _ = std::fs::remove_file(&staged_exe);
    std::fs::copy(&extracted_bin, &staged_exe)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&staged_exe)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&staged_exe, perms)?;
    }

    if let Err(err) = std::fs::rename(&current_exe, &backup_exe) {
        let _ = std::fs::remove_file(&staged_exe);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err).context("failed to back up current flock executable");
    }
    if let Err(err) = std::fs::rename(&staged_exe, &current_exe) {
        let _ = std::fs::rename(&backup_exe, &current_exe);
        let _ = std::fs::remove_file(&staged_exe);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(err).context("failed to replace flock executable; rolled back");
    }
    let _ = std::fs::remove_file(&backup_exe);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let val = json!({
        "current_version": current_ver,
        "latest_version": latest_ver,
        "tag": tag,
        "update_available": true,
        "updated": true,
        "path": current_exe,
    });
    print_output(&val, as_json, |_| {
        println!(
            "Updated flock v{current_ver} -> v{latest_ver} at {}",
            current_exe.display()
        );
    });
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn build_launchd_plist(
    exe_path: &Path,
    launchd_log_path: &Path,
    flock_home_override: Option<&Path>,
) -> String {
    let exe_str = xml_escape(&exe_path.display().to_string());
    let log_str = xml_escape(&launchd_log_path.display().to_string());
    let path_env = std::env::var("PATH").unwrap_or_else(|_| {
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string()
    });
    let mut env_entries = format!(
        "        <key>PATH</key>\n        <string>{}</string>\n",
        xml_escape(&path_env)
    );
    if let Some(fh) = flock_home_override {
        env_entries.push_str(&format!(
            "        <key>FLOCK_HOME</key>\n        <string>{}</string>\n",
            xml_escape(&fh.display().to_string())
        ));
    }

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCHD_LABEL}</string>
    <key>AssociatedBundleIdentifiers</key>
    <array>
        <string>{LAUNCHD_ASSOC_BUNDLE_ID}</string>
    </array>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_str}</string>
        <string>daemon</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{log_str}</string>
    <key>StandardErrorPath</key>
    <string>{log_str}</string>
    <key>EnvironmentVariables</key>
    <dict>
{env_entries}    </dict>
</dict>
</plist>
"#
    )
}

fn parse_peers_csv(peers: Option<&str>) -> Vec<String> {
    let mut set = std::collections::BTreeSet::new();
    if let Some(raw) = peers {
        for part in raw.split(',') {
            let trimmed = part.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                set.insert(trimmed);
            }
        }
    }
    set.into_iter().collect()
}

fn compute_toggled_peers(
    current: &[String],
    peer: &str,
    enable: bool,
    disable: bool,
) -> Result<Vec<String>> {
    anyhow::ensure!(
        enable ^ disable,
        "specify exactly one of --enable or --disable"
    );
    let normalized = peer.trim().to_ascii_lowercase();
    anyhow::ensure!(!normalized.is_empty(), "--peer cannot be empty");
    let mut set: std::collections::BTreeSet<String> = current
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if enable {
        set.insert(normalized);
    } else {
        set.remove(&normalized);
    }
    Ok(set.into_iter().collect())
}

fn format_peers_list(val: &Value) -> String {
    let peers: Vec<&str> = val
        .as_array()
        .map(|arr| arr.iter().filter_map(|p| p.as_str()).collect())
        .unwrap_or_default();
    if peers.is_empty() {
        "none".to_string()
    } else {
        peers.join(",")
    }
}

fn print_asset_mutation_result(val: &Value, as_json: bool) {
    print_output(val, as_json, |v| {
        let dry_run = v["dry_run"].as_bool().unwrap_or(false);
        let msg = v["message"].as_str().unwrap_or("");
        println!("{msg} (dry_run={dry_run})");
        if let Some(actions) = v["actions"].as_array() {
            for a in actions {
                println!(
                    "  [{}] ({}) {}: {}",
                    a["action"].as_str().unwrap_or(""),
                    a["harness"].as_str().unwrap_or(""),
                    a["path"].as_str().unwrap_or(""),
                    a["summary"].as_str().unwrap_or("")
                );
                if let Some(diff) = a["diff_preview"].as_str().filter(|s| !s.is_empty()) {
                    println!("{diff}");
                }
            }
        }
    });
}

async fn run_mcp(
    action: McpAction,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    match action {
        McpAction::List => {
            let v = get_json(client, &format!("{base_url}/api/v1/mcp/overview")).await?;
            print_output(&v["managed"], as_json, |managed| {
                let Some(arr) = managed.as_array().filter(|a| !a.is_empty()) else {
                    println!("No managed MCP servers.");
                    return;
                };
                for view in arr {
                    let srv = &view["server"];
                    let kind = srv["transport"]["type"].as_str().unwrap_or("");
                    let target = srv["transport"]["command"]
                        .as_str()
                        .or_else(|| srv["transport"]["url"].as_str())
                        .unwrap_or("");
                    println!(
                        "{:<20} [{:<5}] status={:<9} tools={:<3} peers={} | {}",
                        srv["id"].as_str().unwrap_or(""),
                        kind,
                        view["runtime_status"].as_str().unwrap_or(""),
                        view["tool_count"].as_u64().unwrap_or(0),
                        format_peers_list(&srv["enabled_peers"]),
                        target
                    );
                }
            });
            Ok(())
        }
        McpAction::Scan => {
            let v = get_json(client, &format!("{base_url}/api/v1/mcp/overview")).await?;
            print_output(&v["discovered"], as_json, |discovered| {
                let Some(arr) = discovered.as_array().filter(|a| !a.is_empty()) else {
                    println!("No unmanaged MCP servers discovered.");
                    return;
                };
                for grp in arr {
                    let locked = if grp["locked"].as_bool().unwrap_or(false) {
                        " [locked]"
                    } else {
                        ""
                    };
                    let conflict = if grp["has_conflict"].as_bool().unwrap_or(false) {
                        " [conflict]"
                    } else {
                        ""
                    };
                    let harnesses: Vec<&str> = grp["instances"]
                        .as_array()
                        .map(|insts| {
                            insts
                                .iter()
                                .filter_map(|i| i["harness"].as_str())
                                .collect()
                        })
                        .unwrap_or_default();
                    println!(
                        "{:<20} harnesses=[{}]{}{}",
                        grp["id"].as_str().unwrap_or(""),
                        harnesses.join(", "),
                        conflict,
                        locked
                    );
                }
            });
            Ok(())
        }
        McpAction::Adopt {
            id,
            from,
            peers,
            dry_run,
        } => {
            let payload = json!({
                "server_id": id,
                "source_harness": from,
                "enabled_peers": parse_peers_csv(peers.as_deref()),
                "dry_run": dry_run,
            });
            let v = post_json(client, &format!("{base_url}/api/v1/mcp/adopt"), &payload).await?;
            print_asset_mutation_result(&v, as_json);
            Ok(())
        }
        McpAction::Rollback {
            id,
            harness,
            dry_run,
        } => {
            let payload = json!({
                "server_id": id,
                "harness": harness,
                "dry_run": dry_run,
            });
            let v = post_json(client, &format!("{base_url}/api/v1/mcp/rollback"), &payload).await?;
            print_asset_mutation_result(&v, as_json);
            Ok(())
        }
        McpAction::Toggle {
            id,
            peer,
            enable,
            disable,
        } => {
            let overview = get_json(client, &format!("{base_url}/api/v1/mcp/overview")).await?;
            let current: Vec<String> = overview["managed"]
                .as_array()
                .and_then(|arr| {
                    arr.iter()
                        .find(|view| view["server"]["id"].as_str() == Some(id.as_str()))
                })
                .ok_or_else(|| anyhow::anyhow!("managed MCP server `{id}` not found"))?
                ["server"]["enabled_peers"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| p.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let updated = compute_toggled_peers(&current, &peer, enable, disable)?;
            let url = format!(
                "{base_url}/api/v1/mcp/servers/{}/peers",
                urlencoding_simple(&id)
            );
            let v = put_json(client, &url, &json!({ "enabled_peers": updated })).await?;
            print_output(&v, as_json, |srv| {
                println!(
                    "MCP `{}` enabled_peers: {}",
                    srv["id"].as_str().unwrap_or(&id),
                    format_peers_list(&srv["enabled_peers"])
                );
            });
            Ok(())
        }
        McpAction::Refresh { id } => {
            let url = format!(
                "{base_url}/api/v1/mcp/servers/{}/refresh",
                urlencoding_simple(&id)
            );
            let v = post_json(client, &url, &json!({})).await?;
            print_output(&v, as_json, |res| {
                let tools = res["tools"].as_array().map_or(0, |a| a.len());
                println!(
                    "Refreshed MCP `{}` ({tools} tools):",
                    res["server"].as_str().unwrap_or(&id)
                );
                if let Some(arr) = res["tools"].as_array() {
                    for t in arr {
                        let desc = t["description"].as_str().unwrap_or("");
                        println!("  - {}: {desc}", t["name"].as_str().unwrap_or(""));
                    }
                }
            });
            Ok(())
        }
        McpAction::Call { server, tool, args } => {
            let arguments: Value = match args {
                Some(raw) => serde_json::from_str(&raw).context("invalid JSON for --args")?,
                None => json!({}),
            };
            let payload = json!({
                "server": server,
                "tool": tool,
                "arguments": arguments,
            });
            let v = post_json(client, &format!("{base_url}/api/v1/mcp/tools/call"), &payload).await?;
            print_output(&v, as_json, |res| {
                if let Some(content) = res["content"].as_array() {
                    for item in content {
                        if let Some(text) = item["text"].as_str() {
                            println!("{text}");
                        } else {
                            println!("{}", serde_json::to_string_pretty(item).unwrap_or_default());
                        }
                    }
                } else {
                    println!("{}", serde_json::to_string_pretty(res).unwrap_or_default());
                }
            });
            Ok(())
        }
        McpAction::Sources => run_list_sources("mcp", client, base_url, as_json).await,
        McpAction::AddSource { path, label } => {
            run_add_source("mcp", &label, &path, client, base_url, as_json).await
        }
        McpAction::RemoveSource { id } => {
            run_remove_source("mcp", &id, client, base_url, as_json).await
        }
    }
}

async fn run_list_sources(
    kind: &str,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let v = get_json(client, &format!("{base_url}/api/v1/assets/sources")).await?;
    let filtered: Vec<Value> = v["sources"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|s| s["kind"].as_str() == Some(kind))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let out = json!({ "sources": filtered });
    print_output(&out, as_json, |res| {
        let items = res["sources"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        if items.is_empty() {
            println!("No external {kind} sources configured or detected.");
            return;
        }
        for s in items {
            let custom = if s["custom"].as_bool().unwrap_or(false) {
                " [custom]"
            } else {
                " [auto]"
            };
            println!(
                "{:<22} {:<20}{} {}",
                s["id"].as_str().unwrap_or(""),
                s["label"].as_str().unwrap_or(""),
                custom,
                s["path"].as_str().unwrap_or("")
            );
        }
    });
    Ok(())
}

async fn run_add_source(
    kind: &str,
    label: &str,
    path: &str,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let payload = json!({ "kind": kind, "label": label, "path": path });
    let v = post_json(client, &format!("{base_url}/api/v1/assets/sources"), &payload).await?;
    print_output(&v, as_json, |s| {
        println!(
            "Added custom {kind} source `{}` ({}) -> {}",
            s["id"].as_str().unwrap_or(""),
            s["label"].as_str().unwrap_or(""),
            s["path"].as_str().unwrap_or("")
        );
    });
    Ok(())
}

async fn run_remove_source(
    kind: &str,
    id: &str,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    let url = format!(
        "{base_url}/api/v1/assets/sources/{}/{}",
        urlencoding_simple(kind),
        urlencoding_simple(id)
    );
    let v = send_json::<Value>(client, reqwest::Method::DELETE, &url, None).await?;
    print_output(&v, as_json, |_| {
        println!("Removed custom {kind} source `{id}`.");
    });
    Ok(())
}

async fn run_skill(
    action: SkillAction,
    client: &reqwest::Client,
    base_url: &str,
    as_json: bool,
) -> Result<()> {
    match action {
        SkillAction::List => {
            let v = get_json(client, &format!("{base_url}/api/v1/skills/overview")).await?;
            print_output(&v["managed"], as_json, |managed| {
                let Some(arr) = managed.as_array().filter(|a| !a.is_empty()) else {
                    println!("No managed skills.");
                    return;
                };
                for sk in arr {
                    println!(
                        "{:<24} files={:<3} peers={} | {}",
                        sk["id"].as_str().unwrap_or(""),
                        sk["file_count"].as_u64().unwrap_or(0),
                        format_peers_list(&sk["enabled_peers"]),
                        sk["description"].as_str().unwrap_or("")
                    );
                }
            });
            Ok(())
        }
        SkillAction::Scan => {
            let v = get_json(client, &format!("{base_url}/api/v1/skills/overview")).await?;
            print_output(&v["discovered"], as_json, |discovered| {
                let Some(arr) = discovered.as_array().filter(|a| !a.is_empty()) else {
                    println!("No unmanaged skills discovered.");
                    return;
                };
                for grp in arr {
                    let locked = if grp["locked"].as_bool().unwrap_or(false) {
                        " [locked]"
                    } else {
                        ""
                    };
                    let conflict = if grp["has_conflict"].as_bool().unwrap_or(false) {
                        " [conflict]"
                    } else {
                        ""
                    };
                    let harnesses: Vec<&str> = grp["instances"]
                        .as_array()
                        .map(|insts| {
                            insts
                                .iter()
                                .filter_map(|i| i["harness"].as_str())
                                .collect()
                        })
                        .unwrap_or_default();
                    println!(
                        "{:<24} harnesses=[{}]{}{}",
                        grp["id"].as_str().unwrap_or(""),
                        harnesses.join(", "),
                        conflict,
                        locked
                    );
                }
            });
            Ok(())
        }
        SkillAction::Adopt {
            id,
            from,
            peers,
            dry_run,
        } => {
            let payload = json!({
                "skill_id": id,
                "source_harness": from,
                "enabled_peers": parse_peers_csv(peers.as_deref()),
                "dry_run": dry_run,
            });
            let v = post_json(client, &format!("{base_url}/api/v1/skills/adopt"), &payload).await?;
            print_asset_mutation_result(&v, as_json);
            Ok(())
        }
        SkillAction::Rollback {
            id,
            harness,
            dry_run,
        } => {
            let payload = json!({
                "skill_id": id,
                "harness": harness,
                "dry_run": dry_run,
            });
            let v =
                post_json(client, &format!("{base_url}/api/v1/skills/rollback"), &payload).await?;
            print_asset_mutation_result(&v, as_json);
            Ok(())
        }
        SkillAction::Toggle {
            id,
            peer,
            enable,
            disable,
        } => {
            let overview = get_json(client, &format!("{base_url}/api/v1/skills/overview")).await?;
            let current: Vec<String> = overview["managed"]
                .as_array()
                .and_then(|arr| {
                    arr.iter()
                        .find(|sk| sk["id"].as_str() == Some(id.as_str()))
                })
                .ok_or_else(|| anyhow::anyhow!("managed skill `{id}` not found"))?
                ["enabled_peers"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| p.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let updated = compute_toggled_peers(&current, &peer, enable, disable)?;
            let url = format!(
                "{base_url}/api/v1/skills/{}/peers",
                urlencoding_simple(&id)
            );
            let v = put_json(client, &url, &json!({ "enabled_peers": updated })).await?;
            print_output(&v, as_json, |sk| {
                println!(
                    "Skill `{}` enabled_peers: {}",
                    sk["id"].as_str().unwrap_or(&id),
                    format_peers_list(&sk["enabled_peers"])
                );
            });
            Ok(())
        }
        SkillAction::Import { path, id, peers } => {
            let payload = json!({
                "source_path": path,
                "id": id,
                "enabled_peers": parse_peers_csv(peers.as_deref()),
            });
            let v = post_json(client, &format!("{base_url}/api/v1/skills/import"), &payload).await?;
            print_output(&v, as_json, |sk| {
                println!(
                    "Imported skill `{}` (files={}, peers={})",
                    sk["id"].as_str().unwrap_or(""),
                    sk["file_count"].as_u64().unwrap_or(0),
                    format_peers_list(&sk["enabled_peers"])
                );
            });
            Ok(())
        }
        SkillAction::Sources => run_list_sources("skill", client, base_url, as_json).await,
        SkillAction::AddSource { path, label } => {
            run_add_source("skill", &label, &path, client, base_url, as_json).await
        }
        SkillAction::RemoveSource { id } => {
            run_remove_source("skill", &id, client, base_url, as_json).await
        }
    }
}

async fn send_json<T: serde::Serialize + ?Sized>(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    payload: Option<&T>,
) -> Result<Value> {
    let label = format!("{method} {url}");
    let mut req = client.request(method, url);
    if let Some(body) = payload {
        req = req.json(body);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("request failed: {label}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let err_msg = body["error"].as_str().unwrap_or("request failed");
        anyhow::bail!("HTTP {status}: {err_msg}");
    }
    Ok(body)
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value> {
    send_json::<Value>(client, reqwest::Method::GET, url, None).await
}

async fn get_json_with_timeout(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
) -> Result<Value> {
    let label = format!("GET {url}");
    let resp = client
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .with_context(|| format!("request failed: {label}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let err_msg = body["error"].as_str().unwrap_or("request failed");
        anyhow::bail!("HTTP {status}: {err_msg}");
    }
    Ok(body)
}

async fn post_json<T: serde::Serialize>(
    client: &reqwest::Client,
    url: &str,
    payload: &T,
) -> Result<Value> {
    send_json(client, reqwest::Method::POST, url, Some(payload)).await
}

async fn put_json<T: serde::Serialize>(
    client: &reqwest::Client,
    url: &str,
    payload: &T,
) -> Result<Value> {
    send_json(client, reqwest::Method::PUT, url, Some(payload)).await
}

async fn delete_json(client: &reqwest::Client, url: &str) -> Result<Value> {
    send_json::<Value>(client, reqwest::Method::DELETE, url, None).await
}

/// Print the latest Iroh module version and an upgrade hint from a federation status payload.
fn print_iroh_update_hint(status: &Value) {
    let update_available = status["iroh_module_update_available"]
        .as_bool()
        .unwrap_or(false);
    if let Some(latest) = status["iroh_module_latest_version"].as_str() {
        println!("iroh_module_latest_version: {latest}");
    }
    if update_available {
        println!(
            "iroh_module_update_available: true (run `flock federation iroh update` to upgrade)"
        );
    }
}

async fn run_sessiongraph(
    client: &reqwest::Client,
    base_url: &str,
    args: &SessiongraphArgs,
    mut send: impl AsyncFnMut(reqwest::Request) -> Result<Value>,
) -> Result<Value> {
    let root = format!("{base_url}/api/v1/sessiongraph");
    let setup = if args.operation().1.save_setup {
        // Validate before contacting the daemon, even for the setup read.
        args.uses_sync()?;
        let get = client.get(format!("{root}/setup")).build()?;
        Some(send(get).await?)
    } else {
        None
    };
    let request = sessiongraph_request(client, &root, args, setup.as_ref(), std::io::stdin())?;
    send(request).await
}

async fn send_sessiongraph(
    client: &reqwest::Client,
    request: reqwest::Request,
) -> Result<Value> {
    let path = request.url().path().to_owned();
    let response = client.execute(request).await.map_err(|err| {
        if err.is_connect() || err.is_timeout() {
            anyhow::anyhow!("Flock daemon offline or unreachable for {path}; start 'flock daemon' or check --url")
        } else {
            anyhow::anyhow!("SessionGraph request failed for {path}: {}", err.without_url())
        }
    })?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(reqwest::Error::without_url)?;
    sessiongraph_response(&path, status, &bytes)
}

#[derive(Debug)]
struct SessiongraphHttpError {
    message: String,
    document: Value,
}

impl std::fmt::Display for SessiongraphHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessiongraphHttpError {}

fn sessiongraph_response(
    path: &str,
    status: reqwest::StatusCode,
    bytes: &[u8],
) -> Result<Value> {
    let parsed = serde_json::from_slice::<Value>(bytes);
    if status.is_success() {
        return parsed.with_context(|| format!("Invalid JSON from {path}"));
    }
    let detail = parsed
        .as_ref()
        .ok()
        .and_then(|v| v["error"].as_str())
        .unwrap_or("request failed");
    let message = if status == reqwest::StatusCode::NOT_FOUND
        && !(path.contains("/vault/") && detail.contains("vault note"))
        && !path.ends_with("/query")
    {
        format!("HTTP 404: SessionGraph endpoint {path} unavailable; check the daemon version and --url ({detail})")
    } else if status == reqwest::StatusCode::BAD_REQUEST && detail.contains("workspace path component") {
        format!("HTTP {status} at {path}: {detail}. This hub requires a single workspace name for --workspace")
    } else {
        format!("HTTP {status} at {path}: {detail}")
    };
    let document = match parsed {
        Ok(value) if value.is_object() => value,
        Ok(value) => json!({
            "status": status.as_u16(),
            "error": message,
            "body": value,
        }),
        Err(_) => json!({"status": status.as_u16(), "error": message}),
    };
    Err(SessiongraphHttpError {
        document,
        message,
    }
    .into())
}

fn sessiongraph_request(
    client: &reqwest::Client,
    root: &str,
    args: &SessiongraphArgs,
    setup: Option<&Value>,
    stdin: impl Read,
) -> Result<reqwest::Request> {
    use SessiongraphAction::*;
    let request = match &args.action {
        Some(Maintenance { action }) => {
            use SessiongraphMaintenanceAction::*;
            let (name, opts) = match action {
                QuickCheck(opts) => ("quick_check", opts),
                Vacuum(opts) => ("vacuum", opts),
                Prune(opts) => ("prune", opts),
            };
            client.post(format!("{root}/maintenance")).json(&json!({
                "action": name, "days": opts.days, "max_mb": opts.max_mb, "dry_run": opts.dry_run
            }))
        }
        Some(Vault { action }) => vault_request(client, &format!("{root}/vault"), action, stdin)?,
        Some(Context {
            workspace,
            budget_tokens,
            adaptive,
            query,
        }) => {
            let mut req = client
                .get(format!("{root}/context"))
                .query(&[("workspace", workspace)]);
            if let Some(tokens) = budget_tokens {
                req = req.query(&[("max_tokens", tokens)]);
            }
            if *adaptive {
                req = req.query(&[("adaptive", true)]);
            }
            if let Some(q) = query {
                req = req.query(&[("query", q)]);
            }
            req
        }
        _ => {
            if args.uses_sync()? {
                let body = sessiongraph_sync_payload(args.operation().1, setup)?;
                client.post(format!("{root}/sync")).json(&body)
            } else {
                client
                    .post(format!("{root}/query"))
                    .json(&build_sessiongraph_payload(args))
            }
        }
    };
    Ok(request.build()?)
}

fn sessiongraph_sync_payload(
    filters: &SessiongraphFilters,
    setup: Option<&Value>,
) -> Result<Value> {
    let mut sources = Vec::new();
    let mut add = |s: &str| {
        let s = s.trim();
        if !s.is_empty() && !sources.iter().any(|v| v == s) {
            sources.push(s.to_owned());
        }
    };
    if filters.sources.is_empty() {
        if let Some(enabled) = setup.and_then(|v| v["enabled_sources"].as_array()) {
            for source in enabled.iter().filter_map(Value::as_str) {
                add(source);
            }
        }
    } else {
        for source in filters.source_names() {
            add(source);
        }
    }
    anyhow::ensure!(
        !sources.is_empty(),
        "No enabled sources; specify --source for index"
    );
    Ok(json!({"sources": sources, "save_setup": filters.save_setup, "force": filters.force}))
}

fn vault_request(
    client: &reqwest::Client,
    url: &str,
    action: &SessiongraphVaultAction,
    mut stdin: impl Read,
) -> Result<reqwest::RequestBuilder> {
    use SessiongraphVaultAction::*;
    let (mut request, if_match) = match action {
        List(filters) => return Ok(client.get(url).query(filters)),
        Save {
            id,
            scope,
            note_type,
            title,
            workspace,
            content,
            file,
            if_match,
        } => {
            let text = if let Some(text) = content {
                text.clone()
            } else if let Some(path) = file {
                std::fs::read_to_string(path)
                    .with_context(|| format!("Cannot read {}", path.display()))?
            } else {
                let mut text = String::new();
                stdin
                    .read_to_string(&mut text)
                    .context("Cannot read vault note from stdin")?;
                text
            };
            anyhow::ensure!(
                !text.trim().is_empty(),
                "Provide note text via --content, --file or stdin"
            );
            let mut body =
                json!({"scope": scope, "type": note_type, "title": title, "content": text});
            if let Some(id) = id {
                body["id"] = json!(id);
            }
            if let Some(workspace) = workspace {
                body["workspace"] = json!(workspace);
            }
            (client.post(url).json(&body), if_match)
        }
        Delete {
            id,
            scope,
            if_match,
        } => {
            anyhow::ensure!(
                !matches!(id.trim(), "" | "." | ".."),
                "Invalid vault note id"
            );
            let mut req = client.delete(format!("{url}/{}", urlencoding_simple(id)));
            if let Some(scope) = scope {
                req = req.query(&[("scope", scope)]);
            }
            (req, if_match)
        }
        Consolidate {
            dry_run,
            scope,
            workspace,
            if_match,
        } => {
            let mut body = json!({"dry_run": dry_run});
            if let Some(scope) = scope {
                body["scope"] = json!(scope);
            }
            if let Some(workspace) = workspace {
                body["workspace"] = json!(workspace);
            }
            (
                client.post(format!("{url}/consolidate")).json(&body),
                if_match,
            )
        }
    };
    if let Some(etag) = if_match {
        request = request.header(reqwest::header::IF_MATCH, etag);
    }
    Ok(request)
}

fn build_sessiongraph_payload(args: &SessiongraphArgs) -> Value {
    let (op, args) = args.operation();
    let fold_tools = if args.no_fold_tools {
        Some(false)
    } else if args.fold_tools {
        Some(true)
    } else {
        None
    };
    json!({
        "operation": op,
        "mode": args.mode,
        "query": args.query,
        "session_id": args.session,
        "workspace": args.workspace,
        "source": args.source_names().next(),
        "since": args.after,
        "until": args.before,
        "kinds": (!args.kinds.is_empty()).then_some(&args.kinds),
        "dedupe_by_session": args.dedupe_by_session,
        "window_before": args.window_before,
        "window_after": args.window_after,
        "depth": args.depth,
        "max_snippet_chars": args.max_snippet_chars,
        "limit": args.limit,
        "offset": args.offset,
        "seq": args.seq,
        "around_seq": args.around_seq,
        "start_seq": args.start_seq,
        "end_seq": args.end_seq,
        "window_turns": args.window_turns,
        "fold_tools": fold_tools,
        "max_chars": args.max_chars,
        "force": args.force,
        "has_errors": args.has_errors,
        "file": args.file,
        "before_seq": args.before_seq,
        "node": args.node,
    })
}

fn format_folded_tool_summary(entry: &Value, text: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(summary) = entry.get("toolSummary").and_then(Value::as_object) {
        if let Some(name) = summary.get("toolName").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            parts.push(name.to_string());
        }
        if let Some(path) = summary.get("path").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            parts.push(format!("path={path}"));
        }
        match (
            summary.get("status").and_then(Value::as_str).filter(|s| !s.is_empty()),
            summary.get("exitCode").and_then(Value::as_i64),
        ) {
            (Some(s), Some(c)) => parts.push(format!("status={s} (exit={c})")),
            (Some(s), None) => parts.push(format!("status={s}")),
            (None, Some(c)) => parts.push(format!("exit={c}")),
            (None, None) => {}
        }
        if let Some(err) = summary.get("errorHint").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            parts.push(format!("err={err}"));
        }
    }
    if let Some(orig) = entry.get("originalChars").and_then(Value::as_u64) {
        parts.push(format!("{orig} chars"));
    }

    if text.is_empty() {
        parts.join(" | ")
    } else if text.starts_with("[folded") || parts.is_empty() {
        text.to_string()
    } else {
        format!("{} ({})", text, parts.join(" | "))
    }
}

fn sessiongraph_fields(value: &Value, fields: &[&str]) -> String {
    fields
        .iter()
        .filter_map(|&field| {
            let v = value.get(field).filter(|v| !v.is_null())?;
            Some(match v.as_str() {
                Some(s) => format!("{field}={s}"),
                None => format!("{field}={v}"),
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_sessiongraph_context(val: &Value, text: &str, budget: Option<usize>) -> String {
    // Match the v2 hub's conservative UTF-8 byte budget even if an older
    // daemon ignores max_tokens. JSON always retains the complete response.
    let end = text.floor_char_boundary(budget.unwrap_or(text.len()).min(text.len()));
    let clipped = end < text.len();
    let truncated = clipped || val["truncated"] == true;
    let tokens = if clipped {
        format!("tokens={end}")
    } else {
        sessiongraph_fields(val, &["tokens"])
    };
    format!(
        "context {tokens} truncated={truncated}\n{}",
        text[..end].trim_end()
    )
}

fn format_memory_output(val: &Value) -> String {
    let note_fields = [
        "id",
        "scope",
        "type",
        "title",
        "workspace",
        "updated_at",
        "stale",
        "etag",
    ];
    let mut lines = Vec::new();
    if val.get("scanned").is_some() {
        lines.push(sessiongraph_fields(
            val,
            &[
                "dry_run",
                "scanned",
                "duplicates",
                "merged",
                "removed",
                "stale_removed",
                "index_lines",
                "index_bytes",
            ],
        ));
    } else if let Some(notes) = val["notes"].as_array() {
        let fields = sessiongraph_fields(
            val,
            &[
                "total",
                "etag",
                "indexLines",
                "indexBytes",
                "staleness_days",
                "stale",
            ],
        );
        lines.push(format!("notes: {} {fields}", notes.len()));
        for note in notes {
            lines.push(format!("  {}", sessiongraph_fields(note, &note_fields)));
        }
        if let Some(md) = val["memory_md"].as_str() {
            lines.push(format!("memory_md:\n{}", md.trim_end()));
        }
    } else if val.get("deleted").is_some() {
        lines.push(sessiongraph_fields(val, &["deleted", "id", "etag"]));
    } else if let Some(note) = val.get("note") {
        lines.push(sessiongraph_fields(note, &note_fields));
        lines.push(sessiongraph_fields(val, &["etag", "indexLines", "indexBytes"]));
    } else if val.get("id").is_some() {
        lines.push(sessiongraph_fields(val, &note_fields));
    } else {
        lines.push(sessiongraph_fields(
            val,
            &[
                "action", "ok", "status", "dry_run", "days", "max_mb", "details",
            ],
        ));
    }
    if let Some(warnings) = val["warnings"].as_array() {
        for warning in warnings.iter().filter_map(Value::as_str) {
            lines.push(format!("warning: {warning}"));
        }
    }
    lines.join("\n")
}

fn render_sessiongraph(args: &SessiongraphArgs, val: &Value, json_out: bool) -> String {
    if json_out {
        return serde_json::to_string_pretty(val).unwrap_or_default();
    }
    if let Some(SessiongraphAction::Context { budget_tokens, .. }) = &args.action
        && let Some(text) = val["context"].as_str()
    {
        return format_sessiongraph_context(val, text, *budget_tokens);
    }
    format_sessiongraph_output(val)
}

fn format_sessiongraph_output(val: &Value) -> String {
    if val["notes"].is_array()
        || (val.get("scanned").is_some() && val.get("merged").is_some())
        || val.get("deleted").is_some()
        || (val.get("id").is_some() && val.get("etag").is_some())
        || (val.get("action").is_some() && val.get("status").is_some())
    {
        return format_memory_output(val);
    }
    let mut lines = vec![format_sessiongraph_results(val)];
    let flags = sessiongraph_fields(
        val,
        &[
            "truncated",
            "degraded",
            "degradedReason",
            "vectorStatus",
            "queryTruncated",
            "candidateCapped",
            "hasMore",
        ],
    );
    if !flags.is_empty() {
        lines.push(flags);
    }
    if !val["entries"].is_array()
        && let Some(n) = val["nextSeq"].as_i64()
    {
        lines.push(format!("nextSeq: {n} (--start-seq {n})"));
    }
    if let Some(n) = val["nextOffset"].as_u64() {
        lines.push(format!("nextOffset: {n} (--offset {n})"));
    } else if val["hasMore"] == true && val["nextSeq"].is_null() {
        lines.push("More results available; continue with --offset".to_owned());
    }
    if let Some(errors) = val["remoteErrors"].as_array()
        && !errors.is_empty()
    {
        lines.push(format!("remoteErrors: {}", errors.len()));
        for error in errors {
            lines.push(format!("  {error}"));
        }
    }
    lines.join("\n")
}

fn format_sessiongraph_results(val: &Value) -> String {
    if let Some(cards) = val.get("cards").and_then(Value::as_array) {
        let total = val
            .get("total")
            .and_then(Value::as_u64)
            .unwrap_or(cards.len() as u64);
        let total_chars = val.get("totalChars").and_then(Value::as_u64).unwrap_or(0);
        let est_tokens = val
            .get("estimatedTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let header = format!(
            "cards: {} (total: {total}, totalChars: {total_chars}, estimatedTokens: {est_tokens})",
            cards.len()
        );
        let mut lines = vec![header];
        for c in cards {
            let source = c.get("source").and_then(Value::as_str).unwrap_or("");
            let session_id = c.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let chunk_idx = c.get("chunkIdx").and_then(Value::as_i64).unwrap_or(0);
            let start_seq = c.get("startSeq").and_then(Value::as_i64).unwrap_or(0);
            let end_seq = c.get("endSeq").and_then(Value::as_i64).unwrap_or(0);
            let score_str = c
                .get("score")
                .and_then(Value::as_f64)
                .map(|s| format!("{s:.4}"))
                .unwrap_or_else(|| "?".to_string());
            let digest = c.get("digest").and_then(Value::as_str).unwrap_or("");
            let node_suffix = c
                .get("peerPrefix")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|p| format!(" @{p}"))
                .unwrap_or_default();
            lines.push(format!(
                "[{source}]{node_suffix} {session_id} chunk#{chunk_idx} seq[{start_seq}..{end_seq}] score={score_str} {digest}"
            ));
            let details =
                sessiongraph_fields(c, &["seq", "kind", "workspace", "time", "matchSignals"]);
            if !details.is_empty() {
                lines.push(format!("  {details}"));
            }
            if let Some(files) = c.get("files").and_then(Value::as_array) {
                let file_list: Vec<&str> = files.iter().filter_map(Value::as_str).collect();
                if !file_list.is_empty() {
                    lines.push(format!("  files: {}", file_list.join(", ")));
                }
            }
        }
        lines.join("\n")
    } else if let Some(entries) = val.get("entries").and_then(Value::as_array) {
        let mut lines = Vec::new();
        let session_id_for_hint = val
            .get("session")
            .and_then(|s| s.get("sessionId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(sess) = val.get("session").and_then(Value::as_object) {
            let source = sess.get("source").and_then(Value::as_str).unwrap_or("");
            let title = sess.get("title").and_then(Value::as_str).unwrap_or("");
            if title.is_empty() {
                lines.push(format!("session: [{source}] {session_id_for_hint}"));
            } else {
                lines.push(format!(
                    "session: [{source}] {session_id_for_hint} ({title})"
                ));
            }
        }

        let session_fields = sessiongraph_fields(&val["session"], &["workspace", "time"]);
        if !session_fields.is_empty() {
            lines.push(session_fields);
        }
        let used_chars = val.get("usedChars").and_then(Value::as_u64).unwrap_or(0);
        let budget_chars = val.get("budgetChars").and_then(Value::as_u64).unwrap_or(0);
        let next_seq_str = match val.get("nextSeq").and_then(Value::as_i64) {
            Some(n) => format!("{n} (--start-seq {n})"),
            None => "none".to_string(),
        };
        let mut meta_line = format!(
            "entries: {} | usedChars/budgetChars: {used_chars}/{budget_chars} | nextSeq: {next_seq_str}",
            entries.len()
        );
        if let Some(prev_seq) = val.get("prevSeq").and_then(Value::as_i64) {
            meta_line.push_str(&format!(" | prevSeq: {prev_seq} (--before-seq {prev_seq})"));
        }
        if let Some(win) = val.get("window").and_then(Value::as_object)
            && let (Some(s), Some(e)) = (
                win.get("startSeq").and_then(Value::as_i64),
                win.get("endSeq").and_then(Value::as_i64),
            )
        {
            let fold = win
                .get("foldTools")
                .and_then(Value::as_bool)
                .map(|b| format!(" foldTools={b}"))
                .unwrap_or_default();
            meta_line.push_str(&format!(" | window: seq[{s}..{e}]{fold}"));
        }
        lines.push(meta_line);

        for e in entries {
            let seq = e.get("seq").and_then(Value::as_i64).unwrap_or(0);
            let kind = e.get("kind").and_then(Value::as_str).unwrap_or("");
            let mut turn_part = e
                .get("turn")
                .and_then(Value::as_i64)
                .map(|t| format!(" turn={t}"))
                .unwrap_or_default();
            let metadata = sessiongraph_fields(e, &["time", "workspace", "matchSignals"]);
            if !metadata.is_empty() {
                turn_part.push_str(&format!(" {metadata}"));
            }
            let text = e.get("text").and_then(Value::as_str).unwrap_or("");
            let folded = e.get("folded").and_then(Value::as_bool) == Some(true);
            if folded {
                let event_seq = e.get("eventSeq").and_then(Value::as_i64).unwrap_or(seq);
                let summary_display = format_folded_tool_summary(e, text);
                lines.push(format!(
                    "#{seq} [{kind}]{turn_part} [folded | eventSeq={event_seq}] {summary_display}"
                ));
                if session_id_for_hint.is_empty() {
                    lines.push(format!(
                        "  expand: flock sessiongraph --op event --seq {event_seq}"
                    ));
                } else {
                    lines.push(format!(
                        "  expand: flock sessiongraph --op event --session {session_id_for_hint} --seq {event_seq}"
                    ));
                }
            } else {
                let clipped_tag = if e.get("clipped").and_then(Value::as_bool) == Some(true) {
                    " [clipped]"
                } else {
                    ""
                };
                lines.push(format!("#{seq} [{kind}]{turn_part}{clipped_tag}: {text}"));
            }
        }
        lines.join("\n")
    } else if let Some(hits) = val.get("hits").and_then(Value::as_array) {
        let mut lines = vec![format!("hits: {} (total: {})", hits.len(), val["total"])];
        for h in hits {
            lines.push(format!(
                "[{}] {} ({}) {} - {}",
                h["source"].as_str().unwrap_or(""),
                h["sessionId"].as_str().unwrap_or(""),
                h["title"].as_str().unwrap_or(""),
                sessiongraph_fields(h, &["seq", "kind", "workspace", "time", "matchSignals"]),
                h["snippet"].as_str().unwrap_or("")
            ));
        }
        lines.join("\n")
    } else {
        serde_json::to_string_pretty(val).unwrap_or_default()
    }
}

fn print_output<F: FnOnce(&Value)>(val: &Value, as_json: bool, text_printer: F) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
    } else {
        text_printer(val);
    }
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_requires_tls_and_separate_access_token_and_defaults_to_443() {
        let args = ["flock", "relay", "--cert", "chain.pem", "--key", "key.pem"];
        assert!(Cli::try_parse_from(args).is_err());
        let cli = Cli::try_parse_from(args.into_iter().chain(["--token-file", "relay.token"])).unwrap();
        let Commands::Relay { bind, .. } = cli.command else { panic!() };
        assert_eq!(bind.port(), 443);
        let config = ["flock", "federation", "config", "--relay-url", "wss://relay.example"];
        assert!(Cli::try_parse_from(config).is_ok());
        assert!(Cli::try_parse_from(config.into_iter().chain(["--clear-relay-url"])).is_err());
    }

    #[test]
    fn launchd_plist_contains_required_keys() {
        let plist = build_launchd_plist(
            Path::new("/Applications/Flock.app/Contents/MacOS/flock"),
            Path::new("/Users/dev/.config/flock/logs/launchd.log"),
            Some(Path::new("/Users/dev/.config/flock")),
        );
        assert!(plist.contains("<string>ai.flock.daemon</string>"));
        assert!(plist.contains("<key>AssociatedBundleIdentifiers</key>"));
        assert!(plist.contains("<string>ai.flock.desktop</string>"));
        assert!(plist.contains("<key>KeepAlive</key>\n    <true/>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(plist.contains("/Applications/Flock.app/Contents/MacOS/flock"));
        assert!(plist.contains("/Users/dev/.config/flock/logs/launchd.log"));
        assert!(plist.contains("<key>FLOCK_HOME</key>"));
    }

    #[test]
    fn rotating_file_writer_rotates_and_caps_backups() {
        let tmp = std::env::temp_dir().join(format!(
            "flock-cli-rot-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let log_path = tmp.join("flockd.log");
        let writer = RotatingFileWriter::new(log_path.clone(), 1024, 3).unwrap();

        let chunk = vec![b'A'; 600];
        for _ in 0..8 {
            writer.write_bytes(&chunk).unwrap();
        }
        writer.flush_inner().unwrap();

        assert!(log_path.exists());
        assert!(backup_log_path(&log_path, 1).exists());
        assert!(backup_log_path(&log_path, 2).exists());
        assert!(backup_log_path(&log_path, 3).exists());
        assert!(!backup_log_path(&log_path, 4).exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_apply_and_rollback_accept_supported_harness_targets_and_aliases() {
        let cases = [
            ("all", HarnessTarget::All),
            ("antigravity", HarnessTarget::Antigravity),
            ("dsh", HarnessTarget::DshDesktop),
            ("dsh-desktop", HarnessTarget::DshDesktop),
            ("dsh_desktop", HarnessTarget::DshDesktop),
            ("chatgpt", HarnessTarget::ChatGpt),
            ("codex", HarnessTarget::ChatGpt),
            ("claude", HarnessTarget::Claude),
            ("claude-code", HarnessTarget::Claude),
            ("claude_code", HarnessTarget::Claude),
            ("claude-desktop", HarnessTarget::Claude),
            ("claude_desktop", HarnessTarget::Claude),
            ("grok", HarnessTarget::Grok),
            ("grok_build", HarnessTarget::Grok),
            ("grok-build", HarnessTarget::Grok),
            ("cursor", HarnessTarget::Grok),
            ("cursor-agent", HarnessTarget::Grok),
            ("cursor_agent", HarnessTarget::Grok),
            ("agent", HarnessTarget::Grok),
            ("codebuddy-cn", HarnessTarget::CodeBuddyCn),
            ("codebuddy_cn", HarnessTarget::CodeBuddyCn),
            ("code_buddy_cn", HarnessTarget::CodeBuddyCn),
            ("code-buddy-cn", HarnessTarget::CodeBuddyCn),
            ("codebuddycn", HarnessTarget::CodeBuddyCn),
            ("codebuddy_cn_app", HarnessTarget::CodeBuddyCn),
            ("codebuddy-cn-app", HarnessTarget::CodeBuddyCn),
            ("codebuddy-cn-cli", HarnessTarget::CodeBuddyCn),
            ("codebuddy_cn_cli", HarnessTarget::CodeBuddyCn),
            ("code_buddy_cn_cli", HarnessTarget::CodeBuddyCn),
            ("code-buddy-cn-cli", HarnessTarget::CodeBuddyCn),
            ("codebuddycn_cli", HarnessTarget::CodeBuddyCn),
            ("codebuddycn-cli", HarnessTarget::CodeBuddyCn),
            ("buddycn", HarnessTarget::CodeBuddyCn),
            ("buddy-cn", HarnessTarget::CodeBuddyCn),
            ("buddy_cn", HarnessTarget::CodeBuddyCn),
            ("zcode", HarnessTarget::ZCode),
            ("zc", HarnessTarget::ZCode),
            ("z-code", HarnessTarget::ZCode),
            ("z_code", HarnessTarget::ZCode),
            ("zcode-cli", HarnessTarget::ZCode),
            ("zcode_cli", HarnessTarget::ZCode),
            ("qoder", HarnessTarget::Qoder),
            ("qodercli", HarnessTarget::Qoder),
            ("qoder-cli", HarnessTarget::Qoder),
            ("qoder_cli", HarnessTarget::Qoder),
            ("qoderclicn", HarnessTarget::Qoder),
            ("qoder-cn", HarnessTarget::Qoder),
            ("qoder_cn", HarnessTarget::Qoder),
            ("kimi", HarnessTarget::Kimi),
            ("kimi-code", HarnessTarget::Kimi),
            ("kimi_code", HarnessTarget::Kimi),
            ("kimi-cli", HarnessTarget::Kimi),
            ("kimi_cli", HarnessTarget::Kimi),
            ("moonshot", HarnessTarget::Kimi),
            ("pi", HarnessTarget::Pi),
            ("pi-code", HarnessTarget::Pi),
            ("pi_code", HarnessTarget::Pi),
            ("pi-agent", HarnessTarget::Pi),
            ("pi_agent", HarnessTarget::Pi),
            ("pi-coding-agent", HarnessTarget::Pi),
            ("pi_coding_agent", HarnessTarget::Pi),
        ];

        for (arg, expected) in cases {
            let parsed_apply =
                Cli::try_parse_from(["flock", "apply", arg, "--dry-run"]).unwrap_or_else(|e| {
                    panic!("expected `flock apply {arg} --dry-run` to parse: {e}")
                });
            match parsed_apply.command {
                Commands::Apply { target, dry_run } => {
                    assert_eq!(HarnessTarget::from(target), expected, "apply arg={arg}");
                    assert!(dry_run);
                }
                _ => panic!("expected Commands::Apply"),
            }

            let parsed_rollback =
                Cli::try_parse_from(["flock", "rollback", arg]).unwrap_or_else(|e| {
                    panic!("expected `flock rollback {arg}` to parse: {e}")
                });
            match parsed_rollback.command {
                Commands::Rollback { target, dry_run } => {
                    assert_eq!(HarnessTarget::from(target), expected, "rollback arg={arg}");
                    assert!(!dry_run);
                }
                _ => panic!("expected Commands::Rollback"),
            }
        }
    }

    #[test]
    fn cli_send_parses_peers_with_new_session_cwd_and_existing_session() {
        let parsed_new = Cli::try_parse_from([
            "flock",
            "send",
            "--to",
            "antigravity",
            "--to",
            "dsh",
            "--new-session",
            "--cwd",
            "/tmp/repo",
            "--title",
            "Review",
            "Check",
            "diff",
        ])
        .unwrap();
        match parsed_new.command {
            Commands::Send(args) => {
                assert_eq!(args.targets, vec!["antigravity", "dsh"]);
                assert!(args.new_session);
                assert_eq!(args.cwd.as_deref(), Some("/tmp/repo"));
                assert_eq!(args.title.as_deref(), Some("Review"));
                assert_eq!(args.message, vec!["Check", "diff"]);
            }
            _ => panic!("expected Commands::Send"),
        }

        let parsed_existing = Cli::try_parse_from([
            "flock",
            "send",
            "--to",
            "antigravity",
            "--session",
            "agy-sess-1",
            "--content",
            "Resume task",
        ])
        .unwrap();
        match parsed_existing.command {
            Commands::Send(args) => {
                assert_eq!(args.targets, vec!["antigravity"]);
                assert_eq!(args.session.as_deref(), Some("agy-sess-1"));
                assert_eq!(args.content.as_deref(), Some("Resume task"));
            }
            _ => panic!("expected Commands::Send"),
        }
    }

    #[test]
    fn cli_mcp_subcommands_parse_all_variants() {
        let list = Cli::try_parse_from(["flock", "--json", "mcp", "list"]).unwrap();
        assert!(list.json);
        assert!(matches!(
            list.command,
            Commands::Mcp {
                action: McpAction::List
            }
        ));

        let scan = Cli::try_parse_from(["flock", "mcp", "scan"]).unwrap();
        assert!(matches!(
            scan.command,
            Commands::Mcp {
                action: McpAction::Scan
            }
        ));

        let adopt = Cli::try_parse_from([
            "flock",
            "mcp",
            "adopt",
            "github",
            "--from",
            "antigravity",
            "--peers",
            "antigravity,dsh",
            "--dry-run",
        ])
        .unwrap();
        match adopt.command {
            Commands::Mcp {
                action:
                    McpAction::Adopt {
                        id,
                        from,
                        peers,
                        dry_run,
                    },
            } => {
                assert_eq!(id, "github");
                assert_eq!(from, "antigravity");
                assert_eq!(peers.as_deref(), Some("antigravity,dsh"));
                assert!(dry_run);
            }
            _ => panic!("expected Commands::Mcp Adopt"),
        }

        let rollback = Cli::try_parse_from([
            "flock",
            "mcp",
            "rollback",
            "--id",
            "github",
            "--harness",
            "antigravity",
            "--dry-run",
        ])
        .unwrap();
        match rollback.command {
            Commands::Mcp {
                action:
                    McpAction::Rollback {
                        id,
                        harness,
                        dry_run,
                    },
            } => {
                assert_eq!(id.as_deref(), Some("github"));
                assert_eq!(harness.as_deref(), Some("antigravity"));
                assert!(dry_run);
            }
            _ => panic!("expected Commands::Mcp Rollback"),
        }

        let toggle = Cli::try_parse_from([
            "flock", "mcp", "toggle", "github", "--peer", "dsh", "--enable",
        ])
        .unwrap();
        match toggle.command {
            Commands::Mcp {
                action:
                    McpAction::Toggle {
                        id,
                        peer,
                        enable,
                        disable,
                    },
            } => {
                assert_eq!(id, "github");
                assert_eq!(peer, "dsh");
                assert!(enable);
                assert!(!disable);
            }
            _ => panic!("expected Commands::Mcp Toggle"),
        }

        assert!(Cli::try_parse_from([
            "flock",
            "mcp",
            "toggle",
            "github",
            "--peer",
            "dsh",
            "--enable",
            "--disable",
        ])
        .is_err());

        assert!(matches!(
            Cli::try_parse_from(["flock", "mcp", "sources"]).unwrap().command,
            Commands::Mcp {
                action: McpAction::Sources
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "flock",
                "mcp",
                "add-source",
                "/tmp/mcp.json",
                "--label",
                "MyTool"
            ])
            .unwrap()
            .command,
            Commands::Mcp {
                action: McpAction::AddSource { .. }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["flock", "skill", "remove-source", "mytool"])
                .unwrap()
                .command,
            Commands::Skill {
                action: SkillAction::RemoveSource { .. }
            }
        ));

        let refresh = Cli::try_parse_from(["flock", "mcp", "refresh", "github"]).unwrap();
        match refresh.command {
            Commands::Mcp {
                action: McpAction::Refresh { id },
            } => assert_eq!(id, "github"),
            _ => panic!("expected Commands::Mcp Refresh"),
        }

        let call = Cli::try_parse_from([
            "flock",
            "mcp",
            "call",
            "github",
            "search_issues",
            "--args",
            r#"{"q":"bug"}"#,
        ])
        .unwrap();
        match call.command {
            Commands::Mcp {
                action: McpAction::Call { server, tool, args },
            } => {
                assert_eq!(server, "github");
                assert_eq!(tool, "search_issues");
                assert_eq!(args.as_deref(), Some(r#"{"q":"bug"}"#));
            }
            _ => panic!("expected Commands::Mcp Call"),
        }
    }

    #[test]
    fn cli_skill_subcommands_parse_all_variants() {
        let list = Cli::try_parse_from(["flock", "skill", "list"]).unwrap();
        assert!(matches!(
            list.command,
            Commands::Skill {
                action: SkillAction::List
            }
        ));

        let scan = Cli::try_parse_from(["flock", "--json", "skill", "scan"]).unwrap();
        assert!(scan.json);
        assert!(matches!(
            scan.command,
            Commands::Skill {
                action: SkillAction::Scan
            }
        ));

        let adopt = Cli::try_parse_from([
            "flock",
            "skill",
            "adopt",
            "my-skill",
            "--from",
            "dsh",
            "--peers",
            "dsh,antigravity",
            "--dry-run",
        ])
        .unwrap();
        match adopt.command {
            Commands::Skill {
                action:
                    SkillAction::Adopt {
                        id,
                        from,
                        peers,
                        dry_run,
                    },
            } => {
                assert_eq!(id, "my-skill");
                assert_eq!(from, "dsh");
                assert_eq!(peers.as_deref(), Some("dsh,antigravity"));
                assert!(dry_run);
            }
            _ => panic!("expected Commands::Skill Adopt"),
        }

        let rollback = Cli::try_parse_from([
            "flock",
            "skill",
            "rollback",
            "--id",
            "my-skill",
            "--harness",
            "dsh",
        ])
        .unwrap();
        match rollback.command {
            Commands::Skill {
                action:
                    SkillAction::Rollback {
                        id,
                        harness,
                        dry_run,
                    },
            } => {
                assert_eq!(id.as_deref(), Some("my-skill"));
                assert_eq!(harness.as_deref(), Some("dsh"));
                assert!(!dry_run);
            }
            _ => panic!("expected Commands::Skill Rollback"),
        }

        let toggle = Cli::try_parse_from([
            "flock",
            "skill",
            "toggle",
            "my-skill",
            "--peer",
            "antigravity",
            "--disable",
        ])
        .unwrap();
        match toggle.command {
            Commands::Skill {
                action:
                    SkillAction::Toggle {
                        id,
                        peer,
                        enable,
                        disable,
                    },
            } => {
                assert_eq!(id, "my-skill");
                assert_eq!(peer, "antigravity");
                assert!(!enable);
                assert!(disable);
            }
            _ => panic!("expected Commands::Skill Toggle"),
        }

        let import = Cli::try_parse_from([
            "flock",
            "skill",
            "import",
            "/tmp/my-skill",
            "--id",
            "custom-skill",
            "--peers",
            "dsh,antigravity",
        ])
        .unwrap();
        match import.command {
            Commands::Skill {
                action: SkillAction::Import { path, id, peers },
            } => {
                assert_eq!(path, "/tmp/my-skill");
                assert_eq!(id.as_deref(), Some("custom-skill"));
                assert_eq!(peers.as_deref(), Some("dsh,antigravity"));
            }
            _ => panic!("expected Commands::Skill Import"),
        }
    }

    #[test]
    fn cli_peer_csv_and_toggle_helpers_work() {
        assert_eq!(
            parse_peers_csv(Some(" Antigravity , dsh, , antigravity ")),
            vec!["antigravity".to_string(), "dsh".to_string()]
        );
        assert!(parse_peers_csv(None).is_empty());

        let current = vec!["antigravity".to_string()];
        assert_eq!(
            compute_toggled_peers(&current, "DSH", true, false).unwrap(),
            vec!["antigravity".to_string(), "dsh".to_string()]
        );
        assert_eq!(
            compute_toggled_peers(&["antigravity".to_string(), "dsh".to_string()], "dsh", false, true).unwrap(),
            vec!["antigravity".to_string()]
        );
        assert!(compute_toggled_peers(&current, "dsh", false, false).is_err());
        assert!(compute_toggled_peers(&current, "dsh", true, true).is_err());
    }

    #[test]
    fn cli_agy_hook_parses_event_and_builds_request_leniently() {
        let parsed = Cli::try_parse_from(["flock", "agy", "hook", "--event", "Stop"]).unwrap();
        match parsed.command {
            Commands::Agy {
                action: AgyAction::Hook { event },
            } => assert_eq!(event.as_deref(), Some("Stop")),
            _ => panic!("expected Commands::Agy Hook"),
        }

        // Invalid stdin JSON must not panic or error
        let req = build_hook_request(Some("Stop"), "{not valid json", None, None, None, None);
        assert_eq!(req.event, "Stop");
        assert_eq!(req.payload.conversation_id, None);
        assert!(req.ls_env.is_none());

        // Inferred event from camelCase stdin JSON when --event omitted, plus LS env capture
        let req2 = build_hook_request(
            None,
            r#"{"hookEventName":"SessionStart","conversationId":"conv-1","cwd":"/tmp/ws"}"#,
            None,
            Some("127.0.0.1:49999".to_string()),
            Some("secret-csrf".to_string()),
            Some("proj-1".to_string()),
        );
        assert_eq!(req2.event, "SessionStart");
        assert_eq!(req2.payload.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(req2.payload.cwd.as_deref(), Some("/tmp/ws"));
        let ls = req2.ls_env.expect("ls_env should be captured");
        assert_eq!(ls.ls_address, "127.0.0.1:49999");
        assert_eq!(ls.project_id.as_deref(), Some("proj-1"));
    }

    #[tokio::test]
    async fn agy_hook_fail_open_returns_empty_json_when_daemon_unreachable() {
        // Bind and immediately drop a TCP listener to obtain a guaranteed closed localhost port
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let out = run_agy_hook_fail_open(
            &format!("http://127.0.0.1:{port}"),
            Some("Stop"),
            r#"{"conversationId":"conv-offline","fullyIdle":true}"#,
        )
        .await;
        assert_eq!(out, "{}");
    }
    #[cfg(feature = "bundled-adapters")]

    #[test]
    fn installer_registry_uses_all_10_first_class_adapters() {
        let reg = build_installer_registry();
        let expected = [
            ("antigravity", HarnessTarget::Antigravity),
            ("dsh_desktop", HarnessTarget::DshDesktop),
            ("chatgpt", HarnessTarget::ChatGpt),
            ("claude", HarnessTarget::Claude),
            ("grok", HarnessTarget::Grok),
            ("codebuddy_cn", HarnessTarget::CodeBuddyCn),
            ("zcode", HarnessTarget::ZCode),
            ("qoder", HarnessTarget::Qoder),
            ("kimi", HarnessTarget::Kimi),
            ("pi", HarnessTarget::Pi),
        ];
        for (id, target) in expected {
            let adapter = reg
                .get_by_id(id)
                .unwrap_or_else(|| panic!("{id} adapter registered"));
            assert!(
                !adapter.is_external_placeholder(),
                "{id} must not be an external placeholder"
            );
            assert_eq!(adapter.descriptor().target, target, "target mismatch for {id}");
        }
        assert_eq!(flock_installer::HARNESS_REGISTRY.len(), 9);
        assert_eq!(reg.all().len(), 10);
        assert_eq!(reg.all().len(), flock_installer::HARNESS_REGISTRY.len() + 1);
    }

    #[test]
    fn goal_cli_supports_retry_renew_report_and_file_text_input() {
        let answer_path = std::env::temp_dir().join(format!(
            "flock-cli-answer-test-{}.txt",
            std::process::id()
        ));
        std::fs::write(&answer_path, "写中文：\"你好\" & $Flock\n第二行").unwrap();

        let loaded = resolve_cli_text_input(None, false, Some(answer_path.clone()), "answer").unwrap();
        assert_eq!(loaded, "写中文：\"你好\" & $Flock\n第二行");
        assert!(resolve_cli_text_input(None, false, None, "answer").is_err());
        assert!(resolve_cli_text_input(Some("a".into()), true, None, "answer").is_err());

        let parsed_retry = Cli::try_parse_from(["flock", "goal", "retry", "goal-1", "gtask-1"]).unwrap();
        assert!(matches!(
            parsed_retry.command,
            Commands::Goal {
                action: GoalAction::Retry { .. }
            }
        ));

        let parsed_renew =
            Cli::try_parse_from(["flock", "goal", "renew", "goal-1", "gtask-1", "--secs", "600"])
                .unwrap();
        assert!(matches!(
            parsed_renew.command,
            Commands::Goal {
                action: GoalAction::Renew { secs: Some(600), .. }
            }
        ));

        let parsed_report = Cli::try_parse_from([
            "flock",
            "goal",
            "report",
            "gtask-1",
            "--status",
            "done",
            "--summary",
            "ok",
        ])
        .unwrap();
        assert!(matches!(
            parsed_report.command,
            Commands::Goal {
                action: GoalAction::Report { .. }
            }
        ));

        let parsed_answer = Cli::try_parse_from([
            "flock",
            "goal",
            "answer",
            "goal-1",
            "gtask-1",
            "--text-file",
            answer_path.to_str().unwrap(),
        ])
        .unwrap();
        assert!(matches!(
            parsed_answer.command,
            Commands::Goal {
                action: GoalAction::Answer {
                    text: None,
                    text_file: Some(_),
                    ..
                }
            }
        ));
        let _ = std::fs::remove_file(&answer_path);
    }

    #[test]
    fn cli_command_log_records_output_and_redacts_secrets() {
        let _ = take_cli_stdout();
        println!("detected status: Bearer super_secret_tok_999");
        let captured = take_cli_stdout();
        assert!(captured.contains("Bearer ***REDACTED***"));
        assert!(!captured.contains("super_secret_tok_999"));

        let db_path = std::env::temp_dir().join(format!(
            "flock-cli-cmdlog-test-{}.db",
            Uuid::new_v4()
        ));
        let entry = CommandLogEntry {
            seq: 0,
            id: format!("cmd-{}", Uuid::new_v4()),
            timestamp_ms: now_unix_ms(),
            command: command_label(&Commands::Detect),
            argv: vec!["detect".to_string(), "--json".to_string()],
            command_line: format_command_line(&["detect".to_string(), "--json".to_string()]),
            cwd: Some("/tmp/ws".to_string()),
            source: "cli".to_string(),
            pid: std::process::id(),
            exit_code: 0,
            ok: true,
            duration_ms: 5,
            output: captured,
            error: None,
        };
        record_command_log_best_effort(Some(&db_path), entry, 500, true);

        let store = CommandLogStore::open_at(db_path.clone()).unwrap();
        let res = store
            .list(&flock_store::CommandLogFilter {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(res.total_count, 1);
        assert_eq!(res.entries[0].command, "detect");
        assert_eq!(res.entries[0].command_line, "flock detect --json");
        assert!(res.entries[0].ok);

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
    }

    #[test]
    fn cli_command_line_redacts_csrf_token_and_prefixes_caller_source() {
        let cmd_line = format_command_line(&[
            "agy".to_string(),
            "register-env".to_string(),
            "--csrf-token".to_string(),
            "csrf-secret-xyz".to_string(),
        ]);
        assert!(!cmd_line.contains("csrf-secret-xyz"));
        assert!(cmd_line.contains("--csrf-token ***REDACTED***"));

        // External FLOCK_CALLER must never spoof `hook` or `mcp` retention buckets.
        assert_eq!(
            detect_cli_source_from(false, false, None, Some("hook".to_string())),
            "caller:hook"
        );
        assert_eq!(
            detect_cli_source_from(true, false, None, Some("ignored".to_string())),
            "hook"
        );
        assert_eq!(
            infer_hook_event_label(None, r#"{"hookEventName":"PreInvocation"}"#),
            "agy hook PreInvocation"
        );
        assert_eq!(
            infer_hook_event_label(None, r#"{"hook_event_name":"Stop"}"#),
            "agy hook Stop"
        );
    }

    #[test]
    fn cli_federation_and_sessiongraph_node_parse_all_variants() {
        let cfg = Cli::try_parse_from([
            "flock",
            "federation",
            "config",
            "--listen",
            "lan",
            "--external-url",
            "https://mac.trycloudflare.com",
            "--allowed-hosts",
            "*.trycloudflare.com,100.64.0.2:47200",
            "--allow-any-tunnel-host",
            "false",
            "--iroh",
            "true",
            "--iroh-relay-mode",
            "custom",
            "--iroh-relay-url",
            "https://relay.example.com",
        ])
        .unwrap();
        match cfg.command {
            Commands::Federation {
                action:
                    FederationAction::Config {
                        listen,
                        external_url,
                        allowed_hosts,
                        allow_any_tunnel_host,
                        iroh,
                        iroh_relay_mode,
                        iroh_relay_url,
                        ..
                    },
            } => {
                assert_eq!(listen.as_deref(), Some("lan"));
                assert_eq!(external_url.as_deref(), Some("https://mac.trycloudflare.com"));
                assert_eq!(
                    allowed_hosts.as_deref(),
                    Some("*.trycloudflare.com,100.64.0.2:47200")
                );
                assert_eq!(allow_any_tunnel_host, Some(false));
                assert_eq!(iroh, Some(true));
                assert_eq!(iroh_relay_mode.as_deref(), Some("custom"));
                assert_eq!(iroh_relay_url.as_deref(), Some("https://relay.example.com"));
            }
            _ => panic!("expected Federation Config"),
        }

        let add = Cli::try_parse_from([
            "flock",
            "federation",
            "add",
            "--name",
            "Windows Box",
            "--hub-url",
            "https://win.example.com",
            "--token",
            "flk_fed_abc",
            "--prefix",
            "win",
            "--fallback-url",
            "http://192.168.1.99:47200",
        ])
        .unwrap();
        assert!(
            add.url.is_none(),
            "--hub-url must not collide with global --url"
        );
        match add.command {
            Commands::Federation {
                action:
                    FederationAction::Add {
                        name,
                        hub_url,
                        token,
                        prefix,
                        fallback_urls,
                        no_auto_sync,
                    },
            } => {
                assert_eq!(name, "Windows Box");
                assert_eq!(hub_url, "https://win.example.com");
                assert_eq!(token, "flk_fed_abc");
                assert_eq!(prefix.as_deref(), Some("win"));
                assert_eq!(fallback_urls, vec!["http://192.168.1.99:47200"]);
                assert!(!no_auto_sync);
            }
            _ => panic!("expected Federation Add"),
        }

        let pair = Cli::try_parse_from(["flock", "federation", "pair", "http://192.168.1.50:47200", "--prefix", "win"]).unwrap();
        assert!(matches!(
            pair.command,
            Commands::Federation {
                action: FederationAction::Pair { .. }
            }
        ));

        let sg = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--node",
            "all",
            "--source",
            "claude",
            "Vulkan",
        ])
        .unwrap();
        match sg.command {
            Commands::Sessiongraph(args) => {
                assert_eq!(args.filters.node.as_deref(), Some("all"));
                assert_eq!(args.filters.sources, ["claude"]);
                assert_eq!(args.filters.query.as_deref(), Some("Vulkan"));
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }
    }

    fn sg_args(args: &[&str]) -> SessiongraphArgs {
        let cli = Cli::try_parse_from(
            ["flock", "sessiongraph"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .unwrap();
        if args.contains(&"--json") {
            assert!(cli.json);
        }
        let Commands::Sessiongraph(args) = cli.command else {
            panic!("expected sessiongraph")
        };
        *args
    }

    fn sg_request(args: &[&str], stdin: &str) -> Result<reqwest::Request> {
        sessiongraph_request(
            &reqwest::Client::new(),
            "http://localhost/api/v1/sessiongraph",
            &sg_args(args),
            None,
            stdin.as_bytes(),
        )
    }

    fn sg_body(req: &reqwest::Request) -> Value {
        serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap()
    }

    #[test]
    fn sessiongraph_query_filters_and_operation_forms_match() {
        let filters = [
            "needle",
            "--after",
            "100",
            "--before",
            "200",
            "--kinds",
            "user, session_link",
            "--kinds",
            "tool_result",
            "--dedupe-by-session=false",
            "--window-before",
            "0",
            "--window-after",
            "4",
            "--depth",
            "3",
            "--max-snippet-chars",
            "85",
            "--node",
            "all",
            "--source",
            "claude",
            "--has-errors=false",
        ];
        let sub = sg_args(&[&["recall"][..], &filters].concat());
        let legacy = sg_args(&[&["--op", "recall"][..], &filters].concat());
        let body = build_sessiongraph_payload(&sub);
        assert_eq!(body, build_sessiongraph_payload(&legacy));
        assert_eq!(body["since"], 100);
        assert_eq!(body["until"], 200);
        assert_eq!(
            body["kinds"],
            json!(["user", "session_link", "tool_result"])
        );
        assert_eq!(body["dedupe_by_session"], false);
        assert_eq!(body["has_errors"], false);
        assert_eq!(body["window_before"], 0);
        assert_eq!(body["window_after"], 4);
        assert_eq!(body["depth"], 3);
        assert_eq!(body["max_snippet_chars"], 85);
        assert_eq!(body["node"], "all");
        assert_eq!(body["source"], "claude");
        for op in [
            "search",
            "recall",
            "session",
            "event",
            "trace",
            "timeline",
            "workspaces",
            "status",
            "touched",
            "index",
        ] {
            let req = sg_request(&[op, "--json"], "").unwrap();
            assert_eq!(req.method(), reqwest::Method::POST);
            assert_eq!(req.url().path(), "/api/v1/sessiongraph/query");
            assert_eq!(sg_body(&req)["operation"], op);
        }
        let reserved = sg_args(&["--op", "search", "index"]);
        assert_eq!(build_sessiongraph_payload(&reserved)["query"], "index");
        assert!(sg_request(&["search", "--source", "claude,dsh"], "").is_err());
    }

    #[test]
    fn sessiongraph_boolean_filters_keep_null_false_and_bare_true_distinct() {
        for (input, expected) in [
            (vec!["needle"], Value::Null),
            (vec!["--has-errors", "needle"], json!(true)),
            (vec!["--has-errors=true", "needle"], json!(true)),
            (vec!["--has-errors=false", "needle"], json!(false)),
        ] {
            let body = build_sessiongraph_payload(&sg_args(&input));
            assert_eq!(body["query"], "needle");
            assert_eq!(body.get("has_errors"), Some(&expected));
            assert!(body["kinds"].is_null());
            assert!(body["dedupe_by_session"].is_null());
        }
        for boolean in ["true", "false"] {
            let args = sg_args(&["recall", "--dedupe-by-session", boolean, "needle"]);
            assert_eq!(
                build_sessiongraph_payload(&args)["dedupe_by_session"],
                boolean == "true"
            );
        }
        assert!(Cli::try_parse_from(["flock", "sessiongraph", "--has-errors=maybe"]).is_err());
    }

    #[test]
    fn sessiongraph_normalizes_sources_and_rejects_ignored_sync_filters() {
        for raw in ["  dsh ", " ,dsh,, "] {
            let req = sg_request(&["search", "--source", raw, "needle"], "").unwrap();
            assert_eq!(sg_body(&req)["source"], "dsh");
        }
        for raw in [" ", " , , "] {
            assert!(sg_request(&["index", "--source", raw], "").is_err());
        }
        let req = sg_request(&["index", "--source", " dsh, ,grok,dsh "], "").unwrap();
        assert_eq!(sg_body(&req)["sources"], json!(["dsh", "grok"]));
        for flag in ["--has-errors=false", "--offset=0", "--node=all", "--no-fold-tools"] {
            assert!(sg_request(&["index", "--source", "dsh,grok", flag], "").is_err());
        }
    }

    #[tokio::test]
    async fn sessiongraph_index_save_setup_get_then_sync_for_both_forms() {
        let client = reqwest::Client::new();
        for opts in [
            vec![
                "--op",
                "index",
                "--source",
                "dsh,claude",
                "--sources",
                "dsh",
                "--source",
                " claude ",
            ],
            vec!["index"],
        ] {
            let args = sg_args(&[opts, vec!["--save-setup", "--force", "--json"]].concat());
            let mut requests = Vec::new();
            let result = run_sessiongraph(&client, "http://localhost", &args, async |req| {
                requests.push(req);
                Ok(if requests.len() == 1 {
                    json!({"initialized": true, "enabled_sources": ["dsh", "claude", "dsh"]})
                } else {
                    json!({"started": true})
                })
            })
            .await
            .unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0].method(), reqwest::Method::GET);
            assert_eq!(requests[0].url().path(), "/api/v1/sessiongraph/setup");
            assert_eq!(requests[1].method(), reqwest::Method::POST);
            assert_eq!(requests[1].url().path(), "/api/v1/sessiongraph/sync");
            assert_eq!(
                sg_body(&requests[1]),
                json!({"force": true, "sources": ["dsh", "claude"], "save_setup": true})
            );
            assert_eq!(result, json!({"started": true}));
        }
        let filters = sg_args(&["index", "--save-setup", "--source", "grok,grok"]);
        let setup = json!({"enabled_sources":["dsh"]});
        let body = sessiongraph_sync_payload(filters.operation().1, Some(&setup)).unwrap();
        assert_eq!(body["sources"], json!(["grok"]));
        let args = sg_args(&["index", "--save-setup"]);
        assert!(sessiongraph_sync_payload(args.operation().1, Some(&json!({}))).is_err());
        let req = sg_request(&["index", "--source", "dsh,dsh,claude"], "").unwrap();
        assert_eq!(sg_body(&req)["save_setup"], false);
    }

    #[tokio::test]
    async fn sessiongraph_setup_failure_does_not_start_sync() {
        let client = reqwest::Client::new();
        let mut calls = 0;
        let args = sg_args(&["index", "--save-setup", "--source", "claude"]);
        let result = run_sessiongraph(&client, "http://localhost", &args, async |req| {
            calls += 1;
            assert_eq!(req.method(), reqwest::Method::GET);
            anyhow::bail!("setup unavailable")
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, 1);
        let args = sg_args(&["search", "--save-setup", "needle"]);
        let result = run_sessiongraph(&client, "http://localhost", &args, async |_| {
            panic!("invalid setup must not send requests")
        })
        .await;
        assert!(result.is_err());
    }

    #[test]
    fn sessiongraph_maintenance_contract() {
        for (cmd, action) in [
            ("quick-check", "quick_check"),
            ("vacuum", "vacuum"),
            ("prune", "prune"),
        ] {
            let req = sg_request(
                &[
                    "maintenance",
                    cmd,
                    "--days",
                    "32",
                    "--max-mb",
                    "80",
                    "--dry-run",
                    "--json",
                ],
                "",
            )
            .unwrap();
            assert_eq!(req.method(), reqwest::Method::POST);
            assert_eq!(req.url().path(), "/api/v1/sessiongraph/maintenance");
            assert_eq!(
                sg_body(&req),
                json!({"action":action, "days":32, "max_mb":80, "dry_run":true})
            );
        }
        let req = sg_request(&["maintenance", "quick-check"], "").unwrap();
        assert_eq!(
            sg_body(&req),
            json!({"action":"quick_check", "days":null, "max_mb":null, "dry_run":false})
        );
        assert!(Cli::try_parse_from(["flock", "sessiongraph", "maintenance", "other"]).is_err());
    }

    #[test]
    fn sessiongraph_vault_list_delete_consolidate_and_if_match() {
        let req = sg_request(
            &[
                "vault",
                "list",
                "--scope",
                "workspace",
                "--type",
                "project",
                "--workspace",
                "A B",
                "--query",
                "a&b",
                "--limit",
                "9",
                "--json",
            ],
            "",
        )
        .unwrap();
        assert_eq!(req.method(), reqwest::Method::GET);
        assert_eq!(req.url().path(), "/api/v1/sessiongraph/vault");
        let query = req
            .url()
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query.len(), 5);
        for (key, expected) in [
            ("scope", "workspace"),
            ("type", "project"),
            ("workspace", "A B"),
            ("query", "a&b"),
            ("limit", "9"),
        ] {
            assert_eq!(query[key], expected);
        }
        let req = sg_request(
            &[
                "vault",
                "delete",
                "a/b ?#%",
                "--scope",
                "shared",
                "--if-match",
                "\"4\"",
                "--json",
            ],
            "",
        )
        .unwrap();
        assert_eq!(req.method(), reqwest::Method::DELETE);
        assert_eq!(
            req.url().path(),
            "/api/v1/sessiongraph/vault/a%2Fb%20%3F%23%25"
        );
        assert_eq!(req.url().query(), Some("scope=shared"));
        assert_eq!(req.headers()[reqwest::header::IF_MATCH], "\"4\"");
        assert!(req.body().is_none());
        assert!(sg_request(&["vault", "delete", ".."], "").is_err());
        let req = sg_request(
            &[
                "vault",
                "consolidate",
                "--dry-run",
                "--scope",
                "workspace",
                "--workspace",
                "demo",
                "--if-match",
                "\"5\"",
                "--json",
            ],
            "",
        )
        .unwrap();
        assert_eq!(req.method(), reqwest::Method::POST);
        assert_eq!(req.url().path(), "/api/v1/sessiongraph/vault/consolidate");
        assert_eq!(req.headers()[reqwest::header::IF_MATCH], "\"5\"");
        assert_eq!(
            sg_body(&req),
            json!({"dry_run":true, "scope":"workspace", "workspace":"demo"})
        );
    }

    #[test]
    fn sessiongraph_vault_save_content_file_stdin_and_defaults() {
        let req = sg_request(
            &[
                "vault",
                "save",
                "--scope",
                "workspace",
                "--type",
                "project",
                "--workspace",
                "demo",
                "--name",
                "Notes",
                "--content",
                "line\n",
                "--id",
                "n1",
                "--if-match",
                "\"6\"",
                "--json",
            ],
            "unused",
        )
        .unwrap();
        assert_eq!(req.method(), reqwest::Method::POST);
        assert_eq!(req.url().path(), "/api/v1/sessiongraph/vault");
        assert_eq!(req.headers()[reqwest::header::IF_MATCH], "\"6\"");
        assert_eq!(
            sg_body(&req),
            json!({"scope":"workspace", "type":"project", "title":"Notes",
            "workspace":"demo", "content":"line\n", "id":"n1"})
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        std::fs::write(&path, "一行\n").unwrap();
        let req = sg_request(
            &[
                "vault",
                "save",
                "--file",
                path.to_str().unwrap(),
                "--title",
                "Notes",
            ],
            "",
        )
        .unwrap();
        assert_eq!(
            sg_body(&req),
            json!({"scope":"global", "type":"reference", "title":"Notes", "content":"一行\n"})
        );
        assert!(!req.headers().contains_key(reqwest::header::IF_MATCH));
        let req = sg_request(&["vault", "save"], "from stdin\n").unwrap();
        assert_eq!(sg_body(&req)["content"], "from stdin\n");
        assert!(sg_request(&["vault", "save"], "").is_err());
        assert!(
            Cli::try_parse_from([
                "flock",
                "sessiongraph",
                "vault",
                "save",
                "--content",
                "a",
                "--file",
                "b"
            ])
            .is_err()
        );
    }

    #[test]
    fn sessiongraph_context_budget_aliases_and_unmodified_json() {
        let adaptive = sg_request(&["context", "--workspace", "repo", "--adaptive"], "").unwrap();
        assert_eq!(adaptive.url().query(), Some("workspace=repo&adaptive=true"));
        let queried = sg_request(
            &[
                "context",
                "--workspace",
                "repo",
                "--adaptive",
                "--query",
                "安装依赖",
            ],
            "",
        )
        .unwrap();
        assert_eq!(
            queried.url().query(),
            Some("workspace=repo&adaptive=true&query=%E5%AE%89%E8%A3%85%E4%BE%9D%E8%B5%96")
        );
        let value =
            json!({"context":"一二三四五六", "tokens":18, "note_ids":["n1"], "truncated":false});
        for flag in ["--max-tokens", "--budget-tokens"] {
            let args = [
                "context",
                "--workspace",
                "C:/demo space",
                flag,
                "13",
                "--json",
            ];
            let req = sg_request(&args, "").unwrap();
            assert_eq!(req.method(), reqwest::Method::GET);
            assert_eq!(req.url().path(), "/api/v1/sessiongraph/context");
            assert_eq!(
                req.url().query(),
                Some("workspace=C%3A%2Fdemo+space&max_tokens=13")
            );
            let args = sg_args(&args);
            let text = render_sessiongraph(&args, &value, false);
            assert!(text.contains("truncated=true") && text.ends_with("一二三四"));
            assert_eq!(
                serde_json::from_str::<Value>(&render_sessiongraph(&args, &value, true)).unwrap(),
                value
            );
        }
        assert!(Cli::try_parse_from(["flock", "sessiongraph", "context"]).is_err());
        let args = sg_args(&["context", "--workspace", "demo"]);
        assert!(render_sessiongraph(&args, &value, false).contains("tokens=18 truncated=false"));
    }

    #[test]
    fn sessiongraph_result_details_and_continuation_hints() {
        for key in ["hits", "cards", "entries"] {
            let value = json!({
                (key): [{"seq":9, "kind":"session_link", "workspace":"demo", "time":42, "matchSignals":{"exactAnd":true}}],
                "total":5, "truncated":true, "degraded":true, "vectorStatus":{"state":"offline"},
                "degradedReason":"model mismatch", "queryTruncated":false, "candidateCapped":true,
                "remoteErrors":[{"hubId":"north","error":"timeout"}], "nextSeq":10, "nextOffset":4, "hasMore":true
            });
            let text = format_sessiongraph_output(&value);
            for part in [
                "session_link",
                "workspace=demo",
                "time=42",
                "matchSignals",
                "exactAnd",
                "truncated=true",
                "degraded=true",
                "degradedReason=model mismatch",
                "queryTruncated=false",
                "candidateCapped=true",
                "vectorStatus",
                "offline",
                "remoteErrors: 1",
                "north",
                "timeout",
                "--start-seq 10",
                "--offset 4",
                "hasMore=true",
            ] {
                assert!(text.contains(part), "missing {part} in {text}");
            }
            assert!(text.contains("seq=9") || text.contains("#9"));
        }
    }

    #[test]
    fn sessiongraph_memory_reports_and_error_messages() {
        let snapshot = json!({
            "notes":[{"id":"n1", "scope":"global", "type":"reference", "title":"Guide", "etag":"2"}],
            "total":8, "etag":"3", "indexLines":3, "indexBytes":30, "staleness_days":30, "stale":true,
            "memory_md":"# Guide", "warnings":["review notes"]
        });
        let text = format_sessiongraph_output(&snapshot);
        let args = sg_args(&["vault", "list", "--json"]);
        assert_eq!(
            serde_json::from_str::<Value>(&render_sessiongraph(&args, &snapshot, true)).unwrap(),
            snapshot
        );
        for part in [
            "notes: 1",
            "total=8",
            "etag=3",
            "indexLines=3",
            "indexBytes=30",
            "staleness_days=30",
            "stale=true",
            "memory_md:",
            "# Guide",
            "warning: review notes",
            "id=n1",
            "title=Guide",
            "etag=2",
        ] {
            assert!(text.contains(part), "missing {part} in {text}");
        }
        let report = json!({"action":"prune","status":"ok","details":"done","warnings":["dry run"]});
        assert!(format_sessiongraph_output(&report).contains("details=done"));
        assert!(
            format_sessiongraph_output(&json!({"scanned":5,"merged":3,"index_lines":2}))
                .contains("merged=3")
        );
        assert!(
            format_sessiongraph_output(&json!({"id":"n1","deleted":true})).contains("deleted=true")
        );
        assert!(format_sessiongraph_output(&snapshot["notes"][0]).contains("title=Guide"));

        let path = "/api/v1/sessiongraph/vault";
        let err = sessiongraph_response(path, reqwest::StatusCode::NOT_FOUND, b"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("404") && err.contains(path) && err.contains("daemon version"));
        let err = sessiongraph_response(
            "/api/v1/sessiongraph/vault/n1",
            reqwest::StatusCode::NOT_FOUND,
            br#"{"error":"vault note was not found"}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("vault note") && !err.contains("daemon version"));
        let err = sessiongraph_response(
            path,
            reqwest::StatusCode::PRECONDITION_FAILED,
            br#"{"error":"ETag mismatch"}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("412") && err.contains("ETag mismatch"));
        let err = sessiongraph_response(
            path,
            reqwest::StatusCode::BAD_REQUEST,
            br#"{"error":"invalid workspace path component"}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("single workspace name"));
        assert!(sessiongraph_response(path, reqwest::StatusCode::OK, b"").is_err());
    }

    #[test]
    fn cli_sessiongraph_recall_and_session_flags_payload_and_rendering() {
        let recall_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "recall",
            "--mode",
            "cards",
            "--limit",
            "5",
            "--offset",
            "10",
            "--source",
            "antigravity",
            "--workspace",
            "/tmp/ws",
            "--node",
            "local",
            "hybrid search",
        ])
        .unwrap();
        match recall_cli.command {
            Commands::Sessiongraph(args) => {
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "recall");
                assert_eq!(payload["mode"], "cards");
                assert_eq!(payload["query"], "hybrid search");
                assert_eq!(payload["limit"], 5);
                assert_eq!(payload["offset"], 10);
                assert_eq!(payload["source"], "antigravity");
                assert_eq!(payload["workspace"], "/tmp/ws");
                assert_eq!(payload["node"], "local");
                assert!(payload["fold_tools"].is_null());
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        let session_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "session",
            "--session",
            "sess-abc",
            "--around-seq",
            "42",
            "--start-seq",
            "30",
            "--end-seq",
            "60",
            "--window-turns",
            "4",
            "--no-fold-tools",
            "--max-chars",
            "8000",
        ])
        .unwrap();
        match session_cli.command {
            Commands::Sessiongraph(args) => {
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "session");
                assert_eq!(payload["session_id"], "sess-abc");
                assert_eq!(payload["around_seq"], 42);
                assert_eq!(payload["start_seq"], 30);
                assert_eq!(payload["end_seq"], 60);
                assert_eq!(payload["window_turns"], 4);
                assert_eq!(payload["fold_tools"], false);
                assert_eq!(payload["max_chars"], 8000);
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        let fold_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "session",
            "--session",
            "sess-abc",
            "--fold-tools",
        ])
        .unwrap();
        match fold_cli.command {
            Commands::Sessiongraph(args) => {
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["fold_tools"], true);
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        assert!(
            Cli::try_parse_from([
                "flock",
                "sessiongraph",
                "--op",
                "session",
                "--session",
                "sess-abc",
                "--fold-tools",
                "--no-fold-tools",
            ])
            .is_err()
        );

        let cards_val = json!({
            "operation": "recall",
            "cards": [
                {
                    "source": "claude",
                    "sessionId": "sess-123",
                    "chunkIdx": 2,
                    "startSeq": 10,
                    "endSeq": 18,
                    "score": 0.9125,
                    "digest": "Fixed RRF ranking and vector hydration.",
                    "files": ["crates/flock-sessiongraph/src/query.rs", "src/main.rs"]
                }
            ],
            "total": 4,
            "truncated": true,
            "totalChars": 380,
            "estimatedTokens": 110
        });
        let cards_text = format_sessiongraph_output(&cards_val);
        assert!(cards_text.contains("cards: 1"));
        assert!(cards_text.contains("total: 4"));
        assert!(cards_text.contains("totalChars: 380"));
        assert!(cards_text.contains("estimatedTokens: 110"));
        assert!(cards_text.contains("[claude] sess-123 chunk#2 seq[10..18] score=0.9125"));
        assert!(cards_text.contains("Fixed RRF ranking and vector hydration."));
        assert!(cards_text.contains("files: crates/flock-sessiongraph/src/query.rs, src/main.rs"));

        let session_val = json!({
            "operation": "session",
            "session": {
                "sessionId": "sess-xyz",
                "source": "antigravity",
                "title": "Test session"
            },
            "entries": [
                {
                    "seq": 1,
                    "kind": "user",
                    "turn": 1,
                    "text": "Run tests",
                    "clipped": false
                },
                {
                    "seq": 2,
                    "kind": "tool_result",
                    "turn": 1,
                    "text": "[folded tool_result: bash | path=Cargo.toml | status=error (exit=1) | 900 chars (20 lines) | use operation=\"event\", seq=2 to expand]",
                    "clipped": false,
                    "folded": true,
                    "eventSeq": 2,
                    "originalChars": 900,
                    "toolSummary": {
                        "toolName": "bash",
                        "path": "Cargo.toml",
                        "status": "error",
                        "exitCode": 1,
                        "errorHint": "compile failed"
                    }
                }
            ],
            "budgetChars": 10000,
            "usedChars": 180,
            "truncated": true,
            "nextSeq": 3,
            "window": {
                "startSeq": 1,
                "endSeq": 2,
                "foldTools": true
            }
        });
        let session_text = format_sessiongraph_output(&session_val);
        assert!(session_text.contains("usedChars/budgetChars: 180/10000"));
        assert!(session_text.contains("nextSeq: 3"));
        assert!(session_text.contains("[folded | eventSeq=2]"));
        assert!(session_text.contains("folded tool_result: bash"));
        assert!(session_text.contains("flock sessiongraph --op event --session sess-xyz --seq 2"));
    }

    #[test]
    fn cli_sessiongraph_args_defaults_conflicts_and_event_flags() {
        // Default values when only positional query is supplied
        let default_cli = Cli::try_parse_from(["flock", "sessiongraph", "needle"]).unwrap();
        match default_cli.command {
            Commands::Sessiongraph(args) => {
                assert_eq!(args.op, "search");
                assert_eq!(args.filters.query.as_deref(), Some("needle"));
                assert!(args.filters.mode.is_none());
                assert!(args.filters.around_seq.is_none());
                assert!(args.filters.start_seq.is_none());
                assert!(args.filters.end_seq.is_none());
                assert!(args.filters.window_turns.is_none());
                assert!(!args.filters.fold_tools);
                assert!(!args.filters.no_fold_tools);
                assert!(args.filters.max_chars.is_none());
                assert!(args.filters.offset.is_none());

                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "search");
                assert_eq!(payload["query"], "needle");
                assert!(payload["fold_tools"].is_null());
                assert!(payload["around_seq"].is_null());
                assert!(payload["max_chars"].is_null());
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        // Recall shorthand without --mode
        let recall_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "recall",
            "--limit",
            "3",
            "--offset",
            "6",
            "rrf query",
        ])
        .unwrap();
        match recall_cli.command {
            Commands::Sessiongraph(args) => {
                assert_eq!(args.op, "recall");
                assert_eq!(args.filters.limit, Some(3));
                assert_eq!(args.filters.offset, Some(6));
                assert_eq!(args.filters.query.as_deref(), Some("rrf query"));
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "recall");
                assert_eq!(payload["limit"], 3);
                assert_eq!(payload["offset"], 6);
                assert!(payload["mode"].is_null());
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        // Session with around-seq, window-turns, max-chars=0 (uncapped), no-fold-tools
        let uncapped_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "session",
            "--session",
            "sess-1",
            "--around-seq",
            "15",
            "--window-turns",
            "2",
            "--max-chars",
            "0",
            "--no-fold-tools",
        ])
        .unwrap();
        match uncapped_cli.command {
            Commands::Sessiongraph(args) => {
                assert_eq!(args.filters.around_seq, Some(15));
                assert_eq!(args.filters.window_turns, Some(2));
                assert_eq!(args.filters.max_chars, Some(0));
                assert!(args.filters.no_fold_tools);
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["around_seq"], 15);
                assert_eq!(payload["window_turns"], 2);
                assert_eq!(payload["max_chars"], 0);
                assert_eq!(payload["fold_tools"], false);
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        // Event expansion flags
        let event_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "event",
            "--session",
            "sess-1",
            "--seq",
            "7",
        ])
        .unwrap();
        match event_cli.command {
            Commands::Sessiongraph(args) => {
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "event");
                assert_eq!(payload["session_id"], "sess-1");
                assert_eq!(payload["seq"], 7);
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        // v6 recall/session flags: --has-errors, --file, --before-seq
        let v6_recall_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "recall",
            "--has-errors",
            "--file",
            "crates/flock-hub/src/routes.rs",
            "panic",
        ])
        .unwrap();
        match v6_recall_cli.command {
            Commands::Sessiongraph(args) => {
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "recall");
                assert_eq!(payload["has_errors"], true);
                assert_eq!(payload["file"], "crates/flock-hub/src/routes.rs");
                assert!(payload["before_seq"].is_null());
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        let v6_session_cli = Cli::try_parse_from([
            "flock",
            "sessiongraph",
            "--op",
            "session",
            "--session",
            "sess-1",
            "--before-seq",
            "42",
        ])
        .unwrap();
        match v6_session_cli.command {
            Commands::Sessiongraph(args) => {
                let payload = build_sessiongraph_payload(&args);
                assert_eq!(payload["operation"], "session");
                assert!(payload["has_errors"].is_null());
                assert_eq!(payload["before_seq"], 42);
            }
            _ => panic!("expected Commands::Sessiongraph"),
        }

        // prevSeq display in session output
        let prev_seq_val = json!({
            "operation": "session",
            "session": { "sessionId": "sess-prev", "source": "claude" },
            "entries": [{ "seq": 50, "kind": "user", "text": "hello" }],
            "budgetChars": 10000,
            "usedChars": 5,
            "prevSeq": 49,
            "nextSeq": 51
        });
        let prev_seq_text = format_sessiongraph_output(&prev_seq_val);
        assert!(prev_seq_text.contains("nextSeq: 51 (--start-seq 51)"));
        assert!(prev_seq_text.contains("prevSeq: 49 (--before-seq 49)"));

        // Invalid numeric values rejected
        assert!(
            Cli::try_parse_from([
                "flock",
                "sessiongraph",
                "--op",
                "session",
                "--around-seq",
                "not-a-number",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "flock",
                "sessiongraph",
                "--op",
                "session",
                "--max-chars",
                "-10",
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_new_standalone_cli_commands() {
        let init = Cli::try_parse_from(["flock", "init", "--yes", "--dry-run", "--no-service"]).unwrap();
        assert!(matches!(
            init.command,
            Commands::Init {
                yes: true,
                dry_run: true,
                no_service: true
            }
        ));

        let web = Cli::try_parse_from(["flock", "web", "--no-open"]).unwrap();
        assert!(matches!(
            web.command,
            Commands::Web {
                no_open: true,
                no_start: false
            }
        ));

        let ui = Cli::try_parse_from(["flock", "ui", "--no-start"]).unwrap();
        assert!(matches!(
            ui.command,
            Commands::Web {
                no_open: false,
                no_start: true
            }
        ));

        let su = Cli::try_parse_from(["flock", "self-update", "--check"]).unwrap();
        assert!(matches!(su.command, Commands::SelfUpdate { check: true }));

        let inv_create = Cli::try_parse_from([
            "flock",
            "federation",
            "invite",
            "create",
            "--label",
            "test",
            "--ttl",
            "300",
        ])
        .unwrap();
        match inv_create.command {
            Commands::Federation {
                action:
                    FederationAction::Invite {
                        action: FederationInviteAction::Create { label, ttl },
                    },
            } => {
                assert_eq!(label.as_deref(), Some("test"));
                assert_eq!(ttl, 300);
            }
            _ => panic!("expected invite create"),
        }

        assert!(Cli::try_parse_from(["flock", "federation", "invite", "list"]).is_ok());
        assert!(Cli::try_parse_from(["flock", "federation", "invite", "revoke", "inv-1"]).is_ok());

        let conn = Cli::try_parse_from([
            "flock",
            "federation",
            "connect",
            "flock-invite://v1/abc",
            "--prefix",
            "win",
        ])
        .unwrap();
        match conn.command {
            Commands::Federation {
                action:
                    FederationAction::Connect {
                        invite_code,
                        prefix,
                    },
            } => {
                assert_eq!(invite_code, "flock-invite://v1/abc");
                assert_eq!(prefix.as_deref(), Some("win"));
            }
            _ => panic!("expected federation connect"),
        }
    }

    #[test]
    fn resolve_launchd_executable_keeps_standalone_binary_separate() {
        let tmp = std::env::temp_dir().join(format!("flock-launchd-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app_bin = tmp.join("Flock.app/Contents/MacOS/flock");
        let standalone = tmp.join("bin/flock");
        std::fs::create_dir_all(app_bin.parent().unwrap()).unwrap();
        std::fs::create_dir_all(standalone.parent().unwrap()).unwrap();
        std::fs::write(&app_bin, b"app").unwrap();
        std::fs::write(&standalone, b"cli").unwrap();

        let chosen_standalone = resolve_launchd_executable_for(&standalone, &app_bin, false);
        assert_eq!(chosen_standalone, standalone);

        let chosen_pref = resolve_launchd_executable_for(&standalone, &app_bin, true);
        assert_eq!(chosen_pref, app_bin.canonicalize().unwrap());

        for dir in ["MyFlock.app/Contents/MacOS", "Flock.app/Contents/MacOS-old"] {
            let other = tmp.join("应用 空间").join(dir).join("flock");
            assert_eq!(resolve_launchd_executable_for(&other, &app_bin, false), other);
        }
        let bundled = tmp.join("应用 空间/Flock.app/Contents/MacOS/flock");
        assert_eq!(
            resolve_launchd_executable_for(&bundled, &app_bin, false),
            app_bin.canonicalize().unwrap()
        );

        let chosen_in_app = resolve_launchd_executable_for(&app_bin, &app_bin, false);
        assert_eq!(chosen_in_app, app_bin.canonicalize().unwrap());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn systemd_unit_and_self_update_helpers() {
        let unit = build_systemd_unit(
            Path::new("/usr/local/bin/flock"),
            Some(Path::new("/home/dev/.config/flock")),
        );
        assert!(unit.contains("ExecStart=\"/usr/local/bin/flock\" daemon"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("Environment=\"FLOCK_HOME=/home/dev/.config/flock\""));

        assert_eq!(
            extract_tag_from_redirect("https://github.com/CC19990113/flock/releases/tag/v0.4.0"),
            Some("v0.4.0".to_string())
        );
        assert_eq!(extract_tag_from_redirect("https://github.com/CC19990113/flock/releases"), None);

        assert_eq!(
            cli_release_archive_name("v0.4.0", "macos", "aarch64").unwrap(),
            "flock-v0.4.0-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            cli_release_archive_name("0.4.0", "macos", "x86_64").unwrap(),
            "flock-v0.4.0-x86_64-apple-darwin.tar.gz"
        );
        assert_eq!(
            cli_release_archive_name("0.4.0", "linux", "x86_64").unwrap(),
            "flock-v0.4.0-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            cli_release_archive_name("0.4.0", "linux", "aarch64").unwrap(),
            "flock-v0.4.0-aarch64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            cli_release_archive_name("0.4.0", "windows", "x86_64").unwrap(),
            "flock-v0.4.0-x86_64-pc-windows-msvc.zip"
        );
        assert!(cli_release_archive_name("0.4.0", "freebsd", "x86_64").is_err());

        let hash = "a".repeat(64);
        let other = "b".repeat(64);
        let manifest = format!("{other}  other.tar.gz\n{hash} *flock-v0.4.0-aarch64-apple-darwin.tar.gz\n");
        assert_eq!(
            parse_sha256_manifest(&manifest, "flock-v0.4.0-aarch64-apple-darwin.tar.gz").as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(parse_sha256_manifest(&manifest, "missing.tar.gz"), None);
    }

    #[test]
    fn parses_deliveries_subcommand_flags() {
        let cli = Cli::try_parse_from([
            "flock",
            "deliveries",
            "--pending",
            "--peer",
            "antigravity",
            "--status",
            "waiting_idle",
            "--room",
            "room-123",
            "--limit",
            "20",
        ])
        .expect("deliveries args should parse");
        match cli.command {
            Commands::Deliveries(args) => {
                assert!(args.pending);
                assert_eq!(args.peer.as_deref(), Some("antigravity"));
                assert_eq!(args.status.as_deref(), Some("waiting_idle"));
                assert_eq!(args.room.as_deref(), Some("room-123"));
                assert_eq!(args.limit, 20);
            }
            _ => panic!("expected Deliveries command"),
        }
    }

    #[test]
    fn parses_workspace_and_projection_config_flags() {
        let cfg_cli = Cli::try_parse_from([
            "flock",
            "federation",
            "config",
            "--workspace-projection",
            "true",
            "--projection-max-mb",
            "300",
            "--projection-ttl-hours",
            "48",
            "--projection-auto-apply",
            "false",
        ])
        .expect("federation projection config should parse");
        match cfg_cli.command {
            Commands::Federation {
                action:
                    FederationAction::Config {
                        workspace_projection,
                        projection_max_mb,
                        projection_ttl_hours,
                        projection_auto_apply,
                        ..
                    },
            } => {
                assert_eq!(workspace_projection, Some(true));
                assert_eq!(projection_max_mb, Some(300));
                assert_eq!(projection_ttl_hours, Some(48));
                assert_eq!(projection_auto_apply, Some(false));
            }
            _ => panic!("expected Federation Config"),
        }

        let storage_cli = Cli::try_parse_from(["flock", "workspace", "storage"]).unwrap();
        assert!(matches!(
            storage_cli.command,
            Commands::Workspace {
                action: WorkspaceAction::Storage
            }
        ));

        let seed_cli = Cli::try_parse_from([
            "flock",
            "workspace",
            "seed",
            "--workspace",
            "/tmp/p",
            "--hub",
            "win",
            "--confirm",
        ])
        .unwrap();
        match seed_cli.command {
            Commands::Workspace {
                action:
                    WorkspaceAction::Seed {
                        workspace,
                        hub,
                        confirm,
                        ..
                    },
            } => {
                assert_eq!(workspace, "/tmp/p");
                assert_eq!(hub, "win");
                assert!(confirm);
            }
            _ => panic!("expected Workspace Seed"),
        }

        let del_cli = Cli::try_parse_from(["flock", "workspace", "delete", "proj-1"]).unwrap();
        match del_cli.command {
            Commands::Workspace {
                action: WorkspaceAction::Delete { id },
            } => assert_eq!(id, "proj-1"),
            _ => panic!("expected Workspace Delete"),
        }
    }
}
