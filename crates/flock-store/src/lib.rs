pub mod command_log;
pub mod database;
mod diagnostics;
mod diagnostic_sink;
mod federation;
pub mod github;
mod goals;
mod projection;
mod room_approvals;
mod room_channels;
mod room_handoffs;
pub mod room_context;
pub mod room_requests;
pub mod room_outcomes;
mod room_delivery;
mod room_returns;
mod room_outbox;
mod room_summary;
mod room_rounds;
mod schedules;
mod webhooks;
mod worktrees;

pub use command_log::*;
pub use diagnostics::*;
pub use diagnostic_sink::*;
pub use flock_core::RoomSummary;
pub use room_summary::{RoomSummaryDraft, SummaryGuards};
pub use federation::{FederatedRoomUpdate, StagedHistory};
pub use projection::ProjectionLockLease;
pub use room_channels::RoomChannelRole;
pub use room_rounds::{ClaimRoundResult, RoomRoundWriteError};
pub use webhooks::WEBHOOKS_SCHEMA_VERSION;

use flock_core::{
    default_peers, normalize_peer_alias, now_unix_ms, now_unix_secs, validate_peer_aliases,
    Attachment, ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, HarnessKind,
    MessageSearchHit, PeerEndpoint, PeerPermissions, PeerProfile, PeersConfig, Result, Room,
    RoomTokenUsageSummary, RunState, SessionFilter, SessionRef, SessionStrategy, TokenUsage,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const ROOM_COLUMNS: &str = "id, title, archived, created_at, updated_at, goal_id, cloud_opt_in_peers_json, members_json, default_cwd, worktree_id, peer_models_json, summary_json, authority_hub_id, authority_epoch, summary_rev";
const MESSAGE_COLUMNS: &str = "id, room_id, from_peer, from_session, content, reply_to, hop_count, attachments_json, created_at, token_usage_json";
const SESSION_COLUMNS: &str = "peer_id, session_id, title, workspace_path, run_state, updated_at, summary, stalled, busy_since";
const DELIVERY_COLUMNS: &str = "id, message_id, room_id, from_peer, target_peer, target_session, session_strategy_json, status, attempts, last_error, debounce_until, created_at, updated_at, delivered_at, next_retry_at, lease_until, wait_reason, remote_delivery_id, remote_status, remote_wait_reason, model";
// Local delivery phases. Keep the wire status and existing databases compatible.
/// Local-only child deliveries remain distinguishable after a restart or peer edit.
pub const LOCAL_HANDOFF_PREFIX: &str = "del-handoff-";
pub const LOCAL_PULL_PENDING: &str = "local_pull_pending";
pub const LOCAL_PULL_TAKEN: &str = "local_pull_taken";
pub const DISPATCH_RESULT_UNKNOWN: &str = "dispatch_result_unknown";
pub const AWAITING_DISPATCH_START: &str = "awaiting_dispatch_start";
pub const ROOM_PAUSED_REASON: &str = "room_paused: room dispatch is paused";
pub const GLOBAL_PAUSED_REASON: &str = "global_paused: Flock global kill switch is active";

fn message_op_key(sender: &str, op_id: &str) -> String {
    format!("message_op:{sender}:{op_id}")
}

fn stop_request_key(message_id: &str) -> String {
    format!("stop_request:{message_id}")
}

fn room_ai_handoff_key(room_id: &str) -> String {
    format!("room_ai_handoff:{room_id}")
}

fn room_pause_key(room_id: &str) -> String {
    format!("room_pause:{room_id}")
}

/// Data read under the same transaction as a final assistant reply.
pub struct HandoffSnapshot<'a> {
    pub previous: &'a [String],
    pub depth: u32,
    pub root_at: Option<i64>,
    pub stopped: bool,
    pub paused: bool,
    pub in_flight: std::collections::HashMap<String, u32>,
}

/// A direct answer can have no local delivery when its requester lives on
/// another Hub. An already dispatched mention has no delivery either, but
/// its transcript must never be promoted to a direct answer.
pub enum NativeReplyRoute<'a> {
    Direct(Option<&'a DeliveryRecord>),
    Handoff,
}

const DEPRECATED_PEER_IDS: [&str; 15] = [
    "workbuddy",
    "workbuddy_ai",
    "workbuddy_cli",
    "workbuddy_ai_cli",
    "codebuddy",
    "codebuddy_cn_cli",
    "codebuddy_cli",
    "trae",
    "trae_cn",
    "gemini_cli",
    "gemini-cli",
    "gemini",
    "opencode",
    "open_code",
    "open-code",
];

fn is_deprecated_peer_id(id: &str) -> bool {
    let norm = id.trim().to_ascii_lowercase();
    DEPRECATED_PEER_IDS.contains(&norm.as_str())
}

fn is_deprecated_harness_kind_raw(kind: &str) -> bool {
    let norm = kind.trim().to_ascii_lowercase().replace('-', "_");
    matches!(
        norm.as_str(),
        "workbuddy"
            | "work_buddy"
            | "workbuddy_app"
            | "workbuddy_cli"
            | "work_buddy_cli"
            | "wb_cli"
            | "workbuddy_ai"
            | "work_buddy_ai"
            | "workbuddy_ai_app"
            | "workbuddy_ai_cli"
            | "work_buddy_ai_cli"
            | "wb_ai_cli"
            | "codebuddy"
            | "code_buddy"
            | "codebuddy_app"
            | "codebuddy_cli"
            | "code_buddy_cli"
            | "buddy"
            | "cbc"
            | "trae"
            | "trae_cn"
            | "traecn"
            | "trae_cn_app"
            | "gemini_cli"
            | "geminicli"
            | "gemini"
            | "open_code"
            | "opencode"
    )
}

fn is_valid_harness_kind_toml(val: &toml::Value) -> bool {
    val.clone().try_into::<HarnessKind>().is_ok()
}

fn normalize_room_members(raw: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for member in raw {
        let Some(member) = normalize_peer_alias(member) else {
            continue;
        };
        if member == "human" || normalized.iter().any(|existing| existing == &member) {
            continue;
        }
        normalized.push(member);
    }
    normalized
}

fn normalize_optional_room_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Clone)]
pub struct FlockStore {
    conn: Arc<Mutex<Connection>>,
    peers_toml_path: Option<PathBuf>,
    // Dropped after the last clone's connection has closed.
    _database_lease: Option<Arc<std::fs::File>>,
}

impl FlockStore {
    /// Opens an in-memory SQLite store (useful for unit tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|e| FlockError::Storage(e.to_string()))?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            peers_toml_path: None,
            _database_lease: None,
        };
        store.init_schema()?;
        store.seed_missing_default_peers()?;
        Ok(store)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| FlockError::Storage("database mutex poisoned".to_string()))
    }

    fn init_schema(&self) -> Result<()> {
        let mut connection = self.lock_conn()?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        // Serialize the schema probes and all dependent DDL across processes.
        let conn = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS peers (
                id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                aliases_json TEXT NOT NULL DEFAULT '[]',
                harness_kind TEXT NOT NULL,
                capabilities_json TEXT NOT NULL,
                description TEXT NOT NULL,
                endpoint_json TEXT NOT NULL,
                permissions_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                peer_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                title TEXT,
                workspace_path TEXT,
                run_state TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                summary TEXT,
                PRIMARY KEY (peer_id, session_id)
            );

            CREATE TABLE IF NOT EXISTS rooms (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                archived INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                cloud_opt_in_peers_json TEXT NOT NULL DEFAULT '[]',
                members_json TEXT NOT NULL DEFAULT '[]',
                default_cwd TEXT,
                worktree_id TEXT,
                peer_models_json TEXT NOT NULL DEFAULT '{}',
                summary_json TEXT,
                summary_rev INTEGER NOT NULL DEFAULT 0,
                summary_clear_idempotency_key TEXT,
                authority_hub_id TEXT,
                authority_epoch INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                room_id TEXT NOT NULL,
                from_peer TEXT NOT NULL,
                from_session TEXT,
                content TEXT NOT NULL,
                reply_to TEXT,
                hop_count INTEGER NOT NULL DEFAULT 0,
                attachments_json TEXT NOT NULL DEFAULT '[]',
                created_at INTEGER NOT NULL,
                token_usage_json TEXT,
                channel_id TEXT NOT NULL DEFAULT 'main',
                FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_messages_room_created
                ON messages (room_id, created_at DESC);

            CREATE INDEX IF NOT EXISTS idx_messages_peer_session
                ON messages (from_peer, trim(from_session));

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                message_id UNINDEXED,
                room_id UNINDEXED,
                from_peer,
                content
            );

            CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts (message_id, room_id, from_peer, content)
                VALUES (new.id, new.room_id, new.from_peer, new.content);
            END;

            CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
                DELETE FROM messages_fts WHERE message_id = old.id;
            END;

            CREATE TABLE IF NOT EXISTS deliveries (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                room_id TEXT NOT NULL,
                from_peer TEXT NOT NULL,
                target_peer TEXT NOT NULL,
                target_session TEXT,
                session_strategy_json TEXT NOT NULL,
                status TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                debounce_until INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                delivered_at INTEGER,
                next_retry_at INTEGER,
                lease_until INTEGER,
                FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_deliveries_status_peer
                ON deliveries (status, target_peer, created_at);
            CREATE INDEX IF NOT EXISTS idx_deliveries_room
                ON deliveries (room_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_deliveries_message
                ON deliveries (message_id, target_peer);

            CREATE INDEX IF NOT EXISTS idx_deliveries_peer_session
                ON deliveries (target_peer, trim(target_session));

            CREATE TABLE IF NOT EXISTS goals (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                description TEXT NOT NULL,
                acceptance TEXT,
                workspace_path TEXT NOT NULL,
                canonical_workspace TEXT NOT NULL,
                origin_peer TEXT NOT NULL,
                origin_session TEXT,
                room_id TEXT NOT NULL,
                status TEXT NOT NULL,
                callback_mode TEXT NOT NULL DEFAULT 'notify',
                lease_timeout_secs INTEGER NOT NULL DEFAULT 900,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_goals_status_updated
                ON goals (status, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_goals_room
                ON goals (room_id);

            CREATE TABLE IF NOT EXISTS goal_tasks (
                id TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL,
                key TEXT NOT NULL,
                title TEXT NOT NULL,
                instruction TEXT NOT NULL,
                assignee_peer TEXT NOT NULL,
                blocked_by_json TEXT NOT NULL DEFAULT '[]',
                lock_key TEXT,
                verify_cmd TEXT,
                status TEXT NOT NULL,
                summary TEXT,
                question TEXT,
                pending_answer TEXT,
                verify_output TEXT,
                worker_session_id TEXT,
                dispatch_message_id TEXT,
                delivery_id TEXT,
                attempt INTEGER NOT NULL DEFAULT 0,
                retry_count INTEGER NOT NULL DEFAULT 0,
                started_at INTEGER,
                lease_expires_at INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE (goal_id, key),
                FOREIGN KEY (goal_id) REFERENCES goals(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_goal_tasks_goal_status
                ON goal_tasks (goal_id, status);
            CREATE INDEX IF NOT EXISTS idx_goal_tasks_worker
                ON goal_tasks (assignee_peer, worker_session_id);
            CREATE INDEX IF NOT EXISTS idx_goal_tasks_lock
                ON goal_tasks (lock_key, status);

            CREATE TABLE IF NOT EXISTS goal_locks (
                lock_key TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                acquired_at INTEGER NOT NULL,
                FOREIGN KEY (goal_id) REFERENCES goals(id) ON DELETE CASCADE,
                FOREIGN KEY (task_id) REFERENCES goal_tasks(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS goal_events (
                id TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL,
                task_id TEXT,
                kind TEXT NOT NULL,
                detail TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                FOREIGN KEY (goal_id) REFERENCES goals(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_goal_events_goal_created
                ON goal_events (goal_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS remote_hubs (
                id TEXT PRIMARY KEY,
                remote_node_id TEXT,
                display_name TEXT NOT NULL,
                os TEXT,
                url TEXT NOT NULL,
                fallback_urls_json TEXT NOT NULL DEFAULT '[]',
                auth_token TEXT NOT NULL,
                peer_prefix TEXT NOT NULL,
                mode TEXT NOT NULL DEFAULT 'manual',
                enabled INTEGER NOT NULL DEFAULT 1,
                auto_sync_peers INTEGER NOT NULL DEFAULT 1,
                exposed_remote_peers_json TEXT,
                last_seen_at INTEGER,
                last_error TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_remote_hubs_node
                ON remote_hubs (remote_node_id);

            CREATE TABLE IF NOT EXISTS federation_pair_requests (
                request_id TEXT PRIMARY KEY,
                from_node_id TEXT NOT NULL,
                from_name TEXT NOT NULL,
                from_os TEXT NOT NULL,
                from_url TEXT NOT NULL,
                from_ip TEXT NOT NULL,
                verification_code TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                callback_token TEXT NOT NULL,
                poll_secret TEXT NOT NULL,
                issued_token TEXT,
                token_consumed INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS federation_room_links (
                local_room_id TEXT NOT NULL,
                remote_hub_id TEXT NOT NULL,
                remote_room_id TEXT NOT NULL,
                remote_peer_id TEXT NOT NULL,
                local_peer_id TEXT NOT NULL,
                origin_token_id TEXT,
                verified_node_id TEXT,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (local_room_id, remote_hub_id, local_peer_id)
            );

            CREATE INDEX IF NOT EXISTS idx_fed_room_links_remote
                ON federation_room_links (remote_hub_id, remote_room_id);

            CREATE TABLE IF NOT EXISTS federation_message_links (
                remote_hub_id TEXT NOT NULL,
                remote_message_id TEXT NOT NULL,
                local_message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                PRIMARY KEY (remote_hub_id, remote_message_id),
                UNIQUE (remote_hub_id, local_message_id)
            );

            CREATE INDEX IF NOT EXISTS idx_fed_message_links_room
                ON federation_message_links (room_id);

            CREATE TABLE IF NOT EXISTS federation_goal_links (
                local_task_id TEXT PRIMARY KEY,
                local_goal_id TEXT NOT NULL,
                remote_hub_id TEXT NOT NULL,
                remote_room_id TEXT NOT NULL,
                remote_peer_id TEXT NOT NULL,
                local_peer_id TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_fed_goal_links_goal
                ON federation_goal_links (local_goal_id);

            CREATE TABLE IF NOT EXISTS federation_inbound_tasks (
                task_id TEXT PRIMARY KEY,
                origin_node_id TEXT NOT NULL,
                origin_goal_id TEXT NOT NULL,
                origin_room_id TEXT NOT NULL,
                origin_callback_url TEXT,
                origin_callback_token TEXT,
                remote_peer_id TEXT NOT NULL,
                local_room_id TEXT NOT NULL,
                worker_session_id TEXT,
                awaiting_input INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_fed_inbound_room
                ON federation_inbound_tasks (local_room_id);

            CREATE TABLE IF NOT EXISTS workspace_projections (
                id TEXT PRIMARY KEY,
                role TEXT NOT NULL,
                peer_hub_id TEXT,
                origin_node_id TEXT NOT NULL,
                origin_workspace TEXT,
                sandbox_path TEXT,
                status TEXT NOT NULL,
                base_revision TEXT,
                head_revision TEXT,
                candidate_revision TEXT,
                base_manifest_json TEXT,
                candidate_manifest_json TEXT,
                file_count INTEGER NOT NULL DEFAULT 0,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                conflict_summary_json TEXT,
                last_backup_dir TEXT,
                last_error TEXT,
                confirmed INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                expires_at INTEGER,
                origin_acked_at INTEGER
            );

            CREATE INDEX IF NOT EXISTS idx_workspace_projections_role_expires
                ON workspace_projections (role, expires_at);

            CREATE TABLE IF NOT EXISTS workspace_projection_locks (
                projection_id TEXT PRIMARY KEY,
                holder_task_id TEXT NOT NULL,
                writer_epoch INTEGER NOT NULL DEFAULT 1,
                locked_at INTEGER NOT NULL,
                lease_until INTEGER NOT NULL
            );
            "#,
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        Self::ensure_column_exists(&conn, "peers", "aliases_json", "TEXT NOT NULL DEFAULT '[]'")?;
        Self::ensure_column_exists(&conn, "rooms", "archived", "INTEGER NOT NULL DEFAULT 0")?;
        Self::ensure_column_exists(&conn, "rooms", "goal_id", "TEXT")?;
        Self::ensure_column_exists(
            &conn,
            "rooms",
            "cloud_opt_in_peers_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        Self::ensure_column_exists(&conn, "rooms", "members_json", "TEXT NOT NULL DEFAULT '[]'")?;
        Self::ensure_column_exists(&conn, "rooms", "default_cwd", "TEXT")?;
        Self::ensure_column_exists(&conn, "rooms", "worktree_id", "TEXT")?;
        Self::ensure_column_exists(
            &conn,
            "rooms",
            "workspace_changed_at",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        Self::ensure_column_exists(
            &conn,
            "rooms",
            "peer_models_json",
            "TEXT NOT NULL DEFAULT '{}'",
        )?;
        Self::ensure_column_exists(&conn, "rooms", "summary_json", "TEXT")?;
        Self::ensure_column_exists(&conn, "rooms", "summary_rev", "INTEGER NOT NULL DEFAULT 0")?;
        Self::ensure_column_exists(&conn, "rooms", "summary_clear_idempotency_key", "TEXT")?;
        Self::ensure_column_exists(&conn, "rooms", "authority_hub_id", "TEXT")?;
        Self::ensure_column_exists(
            &conn,
            "rooms",
            "authority_epoch",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        Self::ensure_column_exists(&conn, "messages", "token_usage_json", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "next_retry_at", "INTEGER")?;
        Self::ensure_column_exists(&conn, "deliveries", "lease_until", "INTEGER")?;
        Self::ensure_column_exists(&conn, "deliveries", "wait_reason", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "remote_delivery_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "remote_status", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "remote_wait_reason", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "model", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "origin_hub_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "origin_delivery_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "deliveries", "origin_room_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "sessions", "stalled", "INTEGER NOT NULL DEFAULT 0")?;
        Self::ensure_column_exists(&conn, "sessions", "busy_since", "INTEGER")?;
        // Existing goals were always created with a dedicated room.
        Self::ensure_column_exists(&conn, "goals", "owns_room", "INTEGER NOT NULL DEFAULT 1")?;
        Self::ensure_column_exists(&conn, "goals", "parent_goal_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "goals", "parent_task_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "goals", "root_goal_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "goals", "depth", "INTEGER NOT NULL DEFAULT 0")?;
        Self::ensure_column_exists(&conn, "goal_tasks", "completion_source", "TEXT")?;
        Self::ensure_column_exists(&conn, "goal_tasks", "approved_by", "TEXT")?;
        Self::ensure_column_exists(&conn, "goal_tasks", "workspace_path", "TEXT")?;
        Self::ensure_column_exists(&conn, "goal_tasks", "projection_json", "TEXT")?;
        Self::ensure_column_exists(&conn, "goal_tasks", "model", "TEXT")?;
        Self::ensure_column_exists(&conn, "goal_tasks", "loop_json", "TEXT")?;
        Self::ensure_column_exists(&conn, "federation_inbound_tasks", "loop_report_json", "TEXT")?;
        Self::ensure_column_exists(&conn, "federation_inbound_tasks", "workspace_path", "TEXT")?;
        Self::ensure_column_exists(&conn, "federation_inbound_tasks", "verify_cmd", "TEXT")?;
        Self::ensure_column_exists(&conn, "federation_room_links", "origin_token_id", "TEXT")?;
        Self::ensure_column_exists(&conn, "federation_room_links", "verified_node_id", "TEXT")?;
        Self::ensure_column_exists(
            &conn,
            "federation_inbound_tasks",
            "awaiting_input",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        schedules::init_schedules_schema(&conn)?;
        worktrees::init_worktrees_schema(&conn)?;
        github::init(&conn)?;
        webhooks::init_webhooks_schema(&conn)?;
        room_approvals::init_room_approvals_schema(&conn)?;
        room_channels::init_room_channels_schema(&conn)?;
        room_context::init_room_context_schema(&conn)?;
        room_requests::init_room_requests_schema(&conn)?;
        room_handoffs::init_schema(&conn)?;
        room_delivery::init_room_delivery_schema(&conn)?;
        room_outcomes::init_schema(&conn)?;
        room_outbox::init_schema(&conn)?;
        room_rounds::init_room_rounds_schema(&conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_goals_parent ON goals (parent_goal_id);
             CREATE INDEX IF NOT EXISTS idx_goals_root ON goals (root_goal_id);",
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Self::migrate_legacy_windows_verbatim_goal_paths(&conn)?;
        conn.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Migrates pre-0.2.7 Windows `\\?\` verbatim prefixes in `goals.canonical_workspace`,
    /// `goal_tasks.lock_key`, and `goal_locks.lock_key` so legacy and new tasks share identical
    /// canonical workspace and lock identities.
    fn migrate_legacy_windows_verbatim_goal_paths(conn: &Connection) -> Result<()> {
        let normalize_lock = |raw: &str| -> String {
            if let Some(rest) = raw.strip_prefix("workspace:") {
                if let Some((ws_part, suffix)) = rest.split_once("::") {
                    let clean_ws = flock_core::strip_windows_verbatim_prefix(ws_part);
                    return format!("workspace:{clean_ws}::{suffix}");
                }
                let clean_ws = flock_core::strip_windows_verbatim_prefix(rest);
                return format!("workspace:{clean_ws}");
            }
            flock_core::strip_windows_verbatim_prefix(raw)
        };

        let legacy_goals: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare("SELECT id, canonical_workspace FROM goals WHERE canonical_workspace LIKE '\\\\?\\%'")
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            out
        };
        for (goal_id, old_ws) in legacy_goals {
            let clean = flock_core::strip_windows_verbatim_prefix(&old_ws);
            if clean != old_ws {
                conn.execute(
                    "UPDATE goals SET canonical_workspace = ?2 WHERE id = ?1",
                    params![goal_id, clean],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            }
        }

        let legacy_task_locks: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare("SELECT id, lock_key FROM goal_tasks WHERE lock_key LIKE 'workspace:\\\\?\\%'")
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            out
        };
        for (task_id, old_lock) in legacy_task_locks {
            let clean = normalize_lock(&old_lock);
            if clean != old_lock {
                conn.execute(
                    "UPDATE goal_tasks SET lock_key = ?2 WHERE id = ?1",
                    params![task_id, clean],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            }
        }

        let legacy_active_locks: Vec<(String, String, String, i64)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT lock_key, goal_id, task_id, acquired_at FROM goal_locks WHERE lock_key LIKE 'workspace:\\\\?\\%'",
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            out
        };
        for (old_lock, goal_id, task_id, acquired_at) in legacy_active_locks {
            let clean = normalize_lock(&old_lock);
            if clean != old_lock {
                let owner: Option<(String, String)> = conn
                    .query_row(
                        "SELECT goal_id, task_id FROM goal_locks WHERE lock_key = ?1",
                        params![clean],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
                if let Some((gid, tid)) = owner {
                    if gid != goal_id || tid != task_id {
                        return Err(FlockError::Storage(format!(
                            "workspace lock migration conflict between tasks {tid} and {task_id}"
                        )));
                    }
                } else {
                    conn.execute(
                        "INSERT INTO goal_locks (lock_key, goal_id, task_id, acquired_at) VALUES (?1, ?2, ?3, ?4)",
                        params![clean, goal_id, task_id, acquired_at],
                    ).map_err(|e| FlockError::Storage(e.to_string()))?;
                }
                conn.execute(
                    "DELETE FROM goal_locks WHERE lock_key = ?1",
                    params![old_lock],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            }
        }

        Ok(())
    }

    fn ensure_column_exists(
        conn: &Connection,
        table: &str,
        column: &str,
        column_def: &str,
    ) -> Result<()> {
        let pragma = format!("PRAGMA table_info({table})");
        let mut stmt = conn
            .prepare(&pragma)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut found = false;
        for col in cols {
            if col.map_err(|e| FlockError::Storage(e.to_string()))? == column {
                found = true;
                break;
            }
        }
        if !found {
            let alter = format!("ALTER TABLE {table} ADD COLUMN {column} {column_def}");
            conn.execute(&alter, [])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(())
    }

    fn sync_peers_on_boot(&self) -> Result<()> {
        let mut toml_existed = false;
        let mut pruned = false;
        if let Some(ref toml_path) = self.peers_toml_path
            && toml_path.exists()
        {
            toml_existed = true;
            let raw = std::fs::read_to_string(toml_path)?;
            let mut root: toml::Value = toml::from_str(&raw)
                .map_err(|e| FlockError::Storage(format!("invalid peers.toml: {e}")))?;
            if let Some(peers_val) = root.get_mut("peers").and_then(toml::Value::as_array_mut) {
                let before_len = peers_val.len();
                peers_val.retain(|entry| {
                    let id_deprecated = entry
                        .get("id")
                        .and_then(toml::Value::as_str)
                        .is_some_and(is_deprecated_peer_id);
                    let kind_deprecated_or_unknown = entry.get("harness_kind").is_some_and(|val| {
                        val.as_str().is_some_and(is_deprecated_harness_kind_raw)
                            || !is_valid_harness_kind_toml(val)
                    });
                    !id_deprecated && !kind_deprecated_or_unknown
                });
                if peers_val.len() != before_len {
                    pruned = true;
                }
            }
            let cfg: PeersConfig = root
                .try_into()
                .map_err(|e| FlockError::Storage(format!("invalid peers.toml: {e}")))?;
            for peer in cfg.peers {
                if is_deprecated_peer_id(&peer.id) {
                    pruned = true;
                    continue;
                }
                self.upsert_peer_db_only(&peer)?;
            }
        }
        if self.prune_deprecated_peers_db_only()? > 0 {
            pruned = true;
        }
        let inserted = self.seed_missing_default_peers()?;
        let alias_backfilled = self.backfill_chatgpt_codex_alias()?;
        if !toml_existed || inserted > 0 || pruned || alias_backfilled {
            self.write_peers_toml()?;
        }
        Ok(())
    }

    fn backfill_chatgpt_codex_alias(&self) -> Result<bool> {
        const META_KEY: &str = "migrated_chatgpt_codex_alias";
        let already_migrated = {
            let conn = self.lock_conn()?;
            conn.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![META_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
            .as_deref()
                == Some("1")
        };
        if already_migrated {
            return Ok(false);
        }

        let mut updated = false;
        let peers = self.list_peers()?;
        let codex_taken = peers.iter().any(|p| {
            p.id.eq_ignore_ascii_case("codex")
                || p.aliases
                    .iter()
                    .any(|a| normalize_peer_alias(a).as_deref() == Some("codex"))
        });
        if !codex_taken
            && let Some(mut chatgpt) = peers.into_iter().find(|p| p.id == "chatgpt")
        {
            chatgpt.aliases.push("codex".to_string());
            self.upsert_peer_db_only(&chatgpt)?;
            updated = true;
        }

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![META_KEY],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(updated)
    }

    fn prune_deprecated_peers_db_only(&self) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let ids_to_delete: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT id, harness_kind FROM peers")
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                let (id, kind_raw) = r.map_err(|e| FlockError::Storage(e.to_string()))?;
                let kind_deprecated = serde_json::from_str::<String>(&kind_raw)
                    .ok()
                    .is_some_and(|s| is_deprecated_harness_kind_raw(&s));
                let kind_unknown = serde_json::from_str::<HarnessKind>(&kind_raw).is_err();
                if is_deprecated_peer_id(&id) || kind_deprecated || kind_unknown {
                    out.push(id);
                }
            }
            out
        };
        if ids_to_delete.is_empty() {
            return Ok(0);
        }
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut deleted = 0usize;
        for id in &ids_to_delete {
            deleted += tx
                .execute("DELETE FROM peers WHERE id = ?1", params![id])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(deleted)
    }

    fn seed_missing_default_peers(&self) -> Result<usize> {
        let mut inserted = 0;
        for peer in default_peers() {
            if self.insert_peer_if_missing_db_only(&peer)? {
                inserted += 1;
            }
        }
        Ok(inserted)
    }

    fn insert_peer_if_missing_db_only(&self, peer: &PeerProfile) -> Result<bool> {
        let conn = self.lock_conn()?;
        let aliases_json = serde_json::to_string(&peer.aliases)?;
        let kind_json = serde_json::to_string(&peer.harness_kind)?;
        let caps_json = serde_json::to_string(&peer.capabilities)?;
        let endpoint_json = serde_json::to_string(&peer.endpoint)?;
        let perms_json = serde_json::to_string(&peer.permissions)?;
        let now = now_unix_ms();
        let rows = conn
            .execute(
                "INSERT OR IGNORE INTO peers (id, display_name, aliases_json, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    peer.id,
                    peer.display_name,
                    aliases_json,
                    kind_json,
                    caps_json,
                    peer.description,
                    endpoint_json,
                    perms_json,
                    now
                ],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(rows > 0)
    }

    fn write_peers_toml(&self) -> Result<()> {
        let Some(ref toml_path) = self.peers_toml_path else {
            return Ok(());
        };
        let peers = self.list_peers()?;
        let cfg = PeersConfig { peers };
        let serialized = toml::to_string_pretty(&cfg)
            .map_err(|e| FlockError::Storage(format!("toml serialize failed: {e}")))?;
        if let Some(parent) = toml_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(toml_path, serialized)?;
        Ok(())
    }

    // --- Kill Switch / Meta ---

    pub fn is_paused(&self) -> Result<bool> {
        let conn = self.lock_conn()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'global_paused'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(matches!(val.as_deref(), Some("1") | Some("true")))
    }

    pub fn is_room_ai_handoff_enabled(&self, room_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        Self::room_ai_handoff_enabled_on(&conn, room_id)
    }

    fn room_ai_handoff_enabled_on(conn: &Connection, room_id: &str) -> Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key = ?1 AND value = '1')",
            params![room_ai_handoff_key(room_id)],
            |row| row.get(0),
        )
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn set_room_ai_handoff_enabled(&self, room_id: &str, enabled: bool) -> Result<()> {
        let conn = self.lock_conn()?;
        let key = room_ai_handoff_key(room_id);
        if enabled {
            let changed = conn.execute(
                "INSERT INTO meta (key, value) SELECT ?1, '1' FROM rooms WHERE id = ?2
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, room_id],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
            if changed == 0 {
                return Err(FlockError::NotFound(format!("unknown room '{room_id}'")));
            }
        } else {
            conn.execute("DELETE FROM meta WHERE key = ?1", params![key])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(())
    }

    pub fn is_room_paused(&self, room_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let key = room_pause_key(room_id);
        Ok(conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
            .is_some())
    }

    pub fn request_is_stopped(&self, message_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let key = stop_request_key(message_id);
        Ok(conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
            .is_some())
    }

    /// Compatibility entry point for old clients addressing an exact message.
    pub fn stop_request(&self, message_id: &str) -> Result<Option<Vec<DeliveryRecord>>> {
        Ok(self.stop_request_on_lineage(message_id, true)?.map(|(_, changed)| changed))
    }

    pub fn get_idle_sleep_minutes(&self) -> Result<u32> {
        let conn = self.lock_conn()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'idle_sleep_minutes'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        match val {
            Some(s) => Ok(s.trim().parse::<u32>().unwrap_or(flock_core::DEFAULT_IDLE_SLEEP_MINUTES)),
            None => Ok(flock_core::DEFAULT_IDLE_SLEEP_MINUTES),
        }
    }

    pub fn set_idle_sleep_minutes(&self, minutes: u32) -> Result<()> {
        let conn = self.lock_conn()?;
        let v = minutes.to_string();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('idle_sleep_minutes', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![v],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn checkpoint_wal_truncate(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        let busy: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if busy != 0 {
            return Err(FlockError::Storage("WAL checkpoint busy".into()));
        }
        Ok(())
    }

    /// Fast read-only check returning `true` if any goal is active or any task is unfinished/awaiting review.
    pub fn has_active_goals_or_tasks(&self) -> Result<bool> {
        let conn = self.lock_conn()?;
        use flock_core::{GoalStatus, GoalTaskStatus};
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM goals WHERE status IN (?1, ?2, ?3))
                 OR EXISTS(SELECT 1 FROM goal_tasks WHERE status IN (?4, ?5, ?6, ?7))",
            params![
                GoalStatus::Active.as_str(),
                GoalStatus::PendingApproval.as_str(),
                GoalStatus::NeedsAttention.as_str(),
                GoalTaskStatus::Pending.as_str(),
                GoalTaskStatus::Running.as_str(),
                GoalTaskStatus::NeedsInput.as_str(),
                GoalTaskStatus::NeedsReview.as_str(),
            ],
            |row| row.get(0),
        )
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    // --- Peers ---

    fn upsert_peer_db_only(&self, peer: &PeerProfile) -> Result<()> {
        let conn = self.lock_conn()?;
        let aliases_json = serde_json::to_string(&peer.aliases)?;
        let kind_json = serde_json::to_string(&peer.harness_kind)?;
        let caps_json = serde_json::to_string(&peer.capabilities)?;
        let endpoint_json = serde_json::to_string(&peer.endpoint)?;
        let perms_json = serde_json::to_string(&peer.permissions)?;
        let now = now_unix_ms();
        conn.execute(
            "INSERT INTO peers (id, display_name, aliases_json, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                display_name = excluded.display_name,
                aliases_json = excluded.aliases_json,
                harness_kind = excluded.harness_kind,
                capabilities_json = excluded.capabilities_json,
                description = excluded.description,
                endpoint_json = excluded.endpoint_json,
                permissions_json = excluded.permissions_json,
                updated_at = excluded.updated_at",
            params![
                peer.id,
                peer.display_name,
                aliases_json,
                kind_json,
                caps_json,
                peer.description,
                endpoint_json,
                perms_json,
                now
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn upsert_peer(&self, peer: &PeerProfile) -> Result<()> {
        let existing = self.list_peers()?;
        let mut normalized = peer.clone();
        normalized.id = normalized.id.trim().to_string();
        normalized.aliases = validate_peer_aliases(&normalized.id, &peer.aliases, &existing)?;
        self.upsert_peer_db_only(&normalized)?;
        self.write_peers_toml()?;
        Ok(())
    }

    pub fn delete_peer(&self, peer_id: &str) -> Result<bool> {
        let deleted = {
            let conn = self.lock_conn()?;
            conn.execute("DELETE FROM peers WHERE id = ?1", params![peer_id])
                .map_err(|e| FlockError::Storage(e.to_string()))?
        };
        if deleted > 0 {
            self.write_peers_toml()?;
        }
        Ok(deleted > 0)
    }

    pub fn get_peer(&self, peer_id: &str) -> Result<Option<PeerProfile>> {
        let conn = self.lock_conn()?;
        Self::get_peer_on(&conn, peer_id)
    }

    fn get_peer_on(conn: &Connection, peer_id: &str) -> Result<Option<PeerProfile>> {
        conn.query_row(
            "SELECT id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, aliases_json
             FROM peers WHERE id = ?1",
            params![peer_id],
            row_to_peer,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Resolves a peer by exact canonical ID, case-insensitive ID, or configured alias (with optional leading `@`).
    pub fn resolve_peer(&self, id_or_alias: &str) -> Result<Option<PeerProfile>> {
        let trimmed = id_or_alias.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if let Some(exact) = self.get_peer(trimmed)? {
            return Ok(Some(exact));
        }
        let Some(norm) = normalize_peer_alias(trimmed) else {
            return Ok(None);
        };
        let peers = self.list_peers()?;
        if let Some(by_id) = peers.iter().find(|p| p.id.eq_ignore_ascii_case(&norm)) {
            return Ok(Some(by_id.clone()));
        }
        Ok(peers.into_iter().find(|p| {
            p.aliases
                .iter()
                .any(|a| normalize_peer_alias(a).as_deref() == Some(norm.as_str()))
        }))
    }

    pub fn list_peers(&self) -> Result<Vec<PeerProfile>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, aliases_json
                 FROM peers ORDER BY id ASC",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], row_to_peer)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    // --- Sessions ---

    pub fn upsert_session(&self, session: &SessionRef) -> Result<()> {
        let conn = self.lock_conn()?;
        let state_json = serde_json::to_string(&session.run_state)?;
        let stalled_int: i64 = if session.stalled { 1 } else { 0 };
        conn.execute(
            "INSERT INTO sessions (peer_id, session_id, title, workspace_path, run_state, updated_at, summary, stalled, busy_since)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(peer_id, session_id) DO UPDATE SET
                title = COALESCE(excluded.title, sessions.title),
                workspace_path = COALESCE(excluded.workspace_path, sessions.workspace_path),
                run_state = excluded.run_state,
                updated_at = excluded.updated_at,
                summary = COALESCE(excluded.summary, sessions.summary),
                stalled = excluded.stalled,
                busy_since = excluded.busy_since",
            params![
                session.peer_id,
                session.session_id,
                session.title,
                session.workspace_path,
                state_json,
                session.updated_at,
                session.summary,
                stalled_int,
                session.busy_since
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn replace_peer_sessions(&self, peer_id: &str, sessions: &[SessionRef]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM sessions WHERE peer_id = ?1", params![peer_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        for s in sessions {
            let state_json = serde_json::to_string(&s.run_state)?;
            let stalled_int: i64 = if s.stalled { 1 } else { 0 };
            tx.execute(
                "INSERT INTO sessions (peer_id, session_id, title, workspace_path, run_state, updated_at, summary, stalled, busy_since)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    peer_id,
                    s.session_id,
                    s.title,
                    s.workspace_path,
                    state_json,
                    s.updated_at,
                    s.summary,
                    stalled_int,
                    s.busy_since
                ],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn mark_peer_sessions_offline(&self, peer_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        let offline_json = serde_json::to_string(&RunState::Offline)?;
        let now = now_unix_secs();
        conn.execute(
            "UPDATE sessions SET run_state = ?1, updated_at = ?2, stalled = 0, busy_since = NULL WHERE peer_id = ?3",
            params![offline_json, now, peer_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_session(&self, peer_id: &str, session_id: &str) -> Result<Option<SessionRef>> {
        let conn = self.lock_conn()?;
        Self::get_session_on(&conn, peer_id, session_id)
    }

    fn get_session_on(conn: &Connection, peer_id: &str, session_id: &str) -> Result<Option<SessionRef>> {
        let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE peer_id = ?1 AND session_id = ?2");
        conn.query_row(
            &sql,
            params![peer_id, session_id],
            row_to_session,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_sessions(&self, peer_id: Option<&str>) -> Result<Vec<SessionRef>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(pid) = peer_id {
            let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE peer_id = ?1 ORDER BY updated_at DESC");
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![pid], row_to_session)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        } else {
            let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions ORDER BY updated_at DESC");
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], row_to_session)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        }
        Ok(out)
    }

    /// Known checkout candidates without hydrating room histories or loading transcripts.
    pub fn workspace_candidates(&self) -> Result<Vec<String>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT workspace_path FROM sessions WHERE workspace_path IS NOT NULL
             UNION SELECT default_cwd FROM rooms WHERE default_cwd IS NOT NULL AND worktree_id IS NULL
             UNION SELECT repo_root FROM worktrees",
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| row.get(0))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_sessions_filtered(
        &self,
        peer_id: Option<&str>,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let conn = self.lock_conn()?;
        let limit = filter.limit.unwrap_or(25).min(200) as i64;
        let offset = filter.offset.unwrap_or(0) as i64;

        let mut conditions: Vec<String> = Vec::new();
        let mut params_vec: Vec<SqlValue> = Vec::new();

        if let Some(pid) = peer_id.map(str::trim).filter(|s| !s.is_empty()) {
            conditions.push("peer_id = ?".to_string());
            params_vec.push(SqlValue::Text(pid.to_string()));
        }

        if let Some(wp) = filter
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let pattern = format!("%{}%", escape_like_lower(wp));
            conditions.push("LOWER(COALESCE(workspace_path, '')) LIKE ? ESCAPE '\\'".to_string());
            params_vec.push(SqlValue::Text(pattern));
        }

        if let Some(q) = filter
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let pattern = format!("%{}%", escape_like_lower(q));
            conditions.push(
                "(LOWER(COALESCE(title, '')) LIKE ? ESCAPE '\\' \
                 OR LOWER(COALESCE(summary, '')) LIKE ? ESCAPE '\\' \
                 OR LOWER(session_id) LIKE ? ESCAPE '\\' \
                 OR LOWER(COALESCE(workspace_path, '')) LIKE ? ESCAPE '\\')"
                    .to_string(),
            );
            for _ in 0..4 {
                params_vec.push(SqlValue::Text(pattern.clone()));
            }
        }

        if let Some(run_state) = filter.run_state {
            let state_json = serde_json::to_string(&run_state)?;
            conditions.push("run_state = ?".to_string());
            params_vec.push(SqlValue::Text(state_json));
        }

        let mut sql = format!("SELECT {SESSION_COLUMNS} FROM sessions");
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY updated_at DESC LIMIT ? OFFSET ?");
        params_vec.push(SqlValue::Integer(limit));
        params_vec.push(SqlValue::Integer(offset));

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params_from_iter(params_vec), row_to_session)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    // --- Rooms & Messages ---

    /// Allocate a room identity for routing without making the room visible.
    pub fn draft_room(room_id: Option<&str>, title: Option<&str>) -> Room {
        let id = room_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("room-{}", Uuid::new_v4()));
        let now = now_unix_ms();
        let room_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Room {}", id.chars().take(12).collect::<String>()));
        Room {
            id,
            title: room_title,
            archived: false,
            created_at: now,
            updated_at: now,
            goal_id: None,
            cloud_opt_in_peers: Vec::new(),
            members: Vec::new(),
            default_cwd: None,
            worktree_id: None,
            peer_sessions: std::collections::HashMap::new(),
            peer_models: std::collections::HashMap::new(),
            summary: None,
            authority_hub_id: None,
            authority_epoch: 0,
            summary_rev: 0,
        }
    }

    fn insert_draft_room_on(conn: &Connection, room: &Room, members: &[String]) -> Result<()> {
        conn.execute(
            "INSERT INTO rooms (id, title, archived, created_at, updated_at, cloud_opt_in_peers_json, members_json, default_cwd, worktree_id, peer_models_json)
             VALUES (?1, ?2, 0, ?3, ?3, ?4, ?5, NULL, NULL, '{}')",
            params![
                room.id,
                room.title,
                room.created_at,
                serde_json::to_string(&room.cloud_opt_in_peers)?,
                serde_json::to_string(&normalize_room_members(members))?,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn ensure_room(&self, room_id: Option<&str>, title: Option<&str>) -> Result<Room> {
        let room = Self::draft_room(room_id, title);
        let conn = self.lock_conn()?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        if let Some(existing) = conn
            .query_row(&select_sql, params![room.id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        {
            return Ok(existing);
        }
        Self::insert_draft_room_on(&conn, &room, &[])?;
        Ok(room)
    }

    pub fn create_room(
        &self,
        title: Option<&str>,
        members: &[String],
        default_cwd: Option<&str>,
        worktree_id: Option<&str>,
    ) -> Result<Room> {
        let members = normalize_room_members(members);
        if members.is_empty() {
            return Err(FlockError::InvalidRequest(
                "room requires at least one non-human member".to_string(),
            ));
        }
        let id = format!("room-{}", Uuid::new_v4());
        let now = now_unix_ms();
        let room_title = title
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Room {}", id.chars().take(12).collect::<String>()));
        let default_cwd = normalize_optional_room_text(default_cwd);
        let worktree_id = normalize_optional_room_text(worktree_id);
        let members_json = serde_json::to_string(&members)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO rooms (id, title, archived, created_at, updated_at, cloud_opt_in_peers_json, members_json, default_cwd, worktree_id, peer_models_json)
             VALUES (?1, ?2, 0, ?3, ?4, '[]', ?5, ?6, ?7, '{}')",
            params![id, room_title, now, now, members_json, default_cwd, worktree_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        if let Some(ref wt) = worktree_id {
            tx.execute(
                "UPDATE worktrees SET room_id = COALESCE(room_id, ?1) WHERE id = ?2",
                params![id, wt],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Room {
            id,
            title: room_title,
            archived: false,
            created_at: now,
            updated_at: now,
            goal_id: None,
            cloud_opt_in_peers: Vec::new(),
            members,
            default_cwd,
            worktree_id,
            peer_sessions: std::collections::HashMap::new(),
            peer_models: std::collections::HashMap::new(),
            summary: None,
            authority_hub_id: None,
            authority_epoch: 0,
            summary_rev: 0,
        })
    }

    pub fn get_room(&self, room_id: &str) -> Result<Option<Room>> {
        let conn = self.lock_conn()?;
        Self::get_room_on(&conn, room_id)
    }

    fn get_room_on(conn: &Connection, room_id: &str) -> Result<Option<Room>> {
        let sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let room = conn
            .query_row(&sql, params![room_id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        room.map(|room| hydrate_room(conn, room)).transpose()
    }

    pub fn list_rooms(&self) -> Result<Vec<Room>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {ROOM_COLUMNS} FROM rooms ORDER BY updated_at DESC");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], row_to_room)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut rooms = Vec::new();
        for r in rows {
            rooms.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        drop(stmt);
        let mut out = Vec::with_capacity(rooms.len());
        for room in rooms {
            out.push(hydrate_room(&conn, room)?);
        }
        Ok(out)
    }

    pub fn set_room_members(&self, id: &str, members: &[String]) -> Result<Option<Room>> {
        let normalized = normalize_room_members(members);
        let conn = self.lock_conn()?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let Some(mut cur) = conn
            .query_row(&select_sql, params![id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        if cur.members != normalized {
            cur.members = normalized;
            cur.updated_at = now_unix_ms();
            let members_json = serde_json::to_string(&cur.members)?;
            conn.execute(
                "UPDATE rooms SET members_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![cur.id, members_json, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(Some(hydrate_room(&conn, cur)?))
    }

    pub fn add_room_members(&self, id: &str, peer_ids: &[String]) -> Result<Option<Room>> {
        let conn = self.lock_conn()?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let Some(cur) = conn
            .query_row(&select_sql, params![id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        let mut cur = hydrate_room(&conn, cur)?;
        let mut all_members = cur.members.clone();
        all_members.extend_from_slice(peer_ids);
        let normalized = normalize_room_members(&all_members);
        if cur.members != normalized {
            cur.members = normalized;
            cur.updated_at = now_unix_ms();
            let members_json = serde_json::to_string(&cur.members)?;
            conn.execute(
                "UPDATE rooms SET members_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![cur.id, members_json, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(Some(cur))
    }

    pub fn set_room_workspace(
        &self,
        id: &str,
        default_cwd: Option<&str>,
        worktree_id: Option<&str>,
    ) -> Result<Option<Room>> {
        self.update_room_workspace(id, default_cwd, worktree_id, false)
    }

    /// A lookup may finish after a user linked a checkout or another message
    /// selected one. Never replace either binding with a stale inference.
    pub fn set_room_workspace_if_unset(&self, id: &str, cwd: &str) -> Result<Option<Room>> {
        self.update_room_workspace(id, Some(cwd), None, true)
    }

    fn update_room_workspace(
        &self,
        id: &str,
        default_cwd: Option<&str>,
        worktree_id: Option<&str>,
        only_if_unset: bool,
    ) -> Result<Option<Room>> {
        let default_cwd = normalize_optional_room_text(default_cwd);
        let worktree_id = normalize_optional_room_text(worktree_id);
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let Some(mut cur) = tx
            .query_row(&select_sql, params![id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        if (!only_if_unset || (cur.default_cwd.is_none() && cur.worktree_id.is_none()))
            && (cur.default_cwd != default_cwd || cur.worktree_id != worktree_id)
        {
            cur.default_cwd = default_cwd;
            cur.worktree_id = worktree_id;
            cur.updated_at = now_unix_ms();
            tx.execute(
                "UPDATE rooms SET default_cwd = ?2, worktree_id = ?3, updated_at = ?4,
                workspace_changed_at = CASE WHEN worktree_id IS NOT ?3 THEN ?4 ELSE workspace_changed_at END WHERE id = ?1",
                params![cur.id, cur.default_cwd, cur.worktree_id, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        let room = hydrate_room(&tx, cur)?;
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Some(room))
    }

    pub fn update_room(
        &self,
        id: &str,
        title: Option<&str>,
        archived: Option<bool>,
    ) -> Result<Option<Room>> {
        let conn = self.lock_conn()?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let Some(mut cur) = conn
            .query_row(&select_sql, params![id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };

        let mut changed = false;
        if let Some(new_title) = title.map(str::trim).filter(|s| !s.is_empty())
            && cur.title != new_title
        {
            cur.title = new_title.to_string();
            changed = true;
        }
        if let Some(new_archived) = archived
            && cur.archived != new_archived
        {
            cur.archived = new_archived;
            changed = true;
        }
        if changed {
            cur.updated_at = now_unix_ms();
            let archived_int: i64 = if cur.archived { 1 } else { 0 };
            conn.execute(
                "UPDATE rooms SET title = ?2, archived = ?3, updated_at = ?4 WHERE id = ?1",
                params![cur.id, cur.title, archived_int, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(Some(cur))
    }

    pub fn set_room_cloud_opt_in_peers(
        &self,
        id: &str,
        peers: &[String],
    ) -> Result<Option<Room>> {
        let mut normalized: Vec<String> = Vec::new();
        for p in peers {
            let trimmed = p.trim();
            if !trimmed.is_empty() && !normalized.iter().any(|x| x == trimmed) {
                normalized.push(trimmed.to_string());
            }
        }
        let conn = self.lock_conn()?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let Some(mut cur) = conn
            .query_row(&select_sql, params![id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        if cur.cloud_opt_in_peers != normalized {
            cur.cloud_opt_in_peers = normalized;
            cur.updated_at = now_unix_ms();
            let json = serde_json::to_string(&cur.cloud_opt_in_peers)?;
            conn.execute(
                "UPDATE rooms SET cloud_opt_in_peers_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![cur.id, json, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(Some(cur))
    }

    pub fn set_room_peer_models(
        &self,
        id: &str,
        peer_models: &std::collections::HashMap<String, String>,
    ) -> Result<Option<Room>> {
        let mut normalized: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for (peer_id, model) in peer_models {
            let p = peer_id.trim();
            let m = model.trim();
            if !p.is_empty() && !m.is_empty() {
                normalized.insert(p.to_string(), m.to_string());
            }
        }
        let next_map: std::collections::HashMap<String, String> =
            normalized.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let conn = self.lock_conn()?;
        let select_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let Some(mut cur) = conn
            .query_row(&select_sql, params![id], row_to_room)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        if cur.peer_models != next_map {
            cur.peer_models = next_map;
            cur.updated_at = now_unix_ms();
            let json = serde_json::to_string(&normalized)?;
            conn.execute(
                "UPDATE rooms SET peer_models_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![cur.id, json, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(Some(hydrate_room(&conn, cur)?))
    }

    pub fn delete_room(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM federation_room_links WHERE local_room_id = ?1",
            params![id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM meta WHERE key = ?1", params![room_ai_handoff_key(id)])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM deliveries WHERE room_id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM messages WHERE room_id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let deleted = tx
            .execute("DELETE FROM rooms WHERE id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(deleted > 0)
    }

    pub fn insert_message(&self, msg: &ChatMessage) -> Result<()> {
        self.insert_message_and_deliveries(msg, &[])
    }

    /// Commit a locally published message and all its delivery records together.
    pub fn insert_message_and_deliveries(
        &self,
        msg: &ChatMessage,
        deliveries: &[DeliveryRecord],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Self::insert_message_on(&tx, msg)?;
        for delivery in deliveries {
            Self::insert_delivery_on(&tx, delivery, None)?;
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    /// The caller holds the hub publication and delivery locks. Re-read the
    /// tool targets, lineage and limits in the same write transaction as the
    /// reply so a concurrent stop cannot slip between the check and insertion.
    /// The decision callback must be synchronous and must not call the store.
    pub fn publish_handoff_reply(
        &self,
        reply: &ChatMessage,
        started_at: i64,
        decide: impl FnOnce(&HandoffSnapshot) -> (Vec<DeliveryRecord>, Option<ChatMessage>),
    ) -> Result<(bool, Vec<DeliveryRecord>, Option<ChatMessage>)> {
        self.publish_handoff_reply_on_node(reply, started_at, "", decide)
    }

    pub fn publish_handoff_reply_on_node(
        &self,
        reply: &ChatMessage,
        started_at: i64,
        local_node_id: &str,
        decide: impl FnOnce(&HandoffSnapshot) -> (Vec<DeliveryRecord>, Option<ChatMessage>),
    ) -> Result<(bool, Vec<DeliveryRecord>, Option<ChatMessage>)> {
        self.publish_handoff_reply_with_return(reply, started_at, local_node_id, None, decide)
    }

    pub fn publish_handoff_reply_with_return(
        &self,
        reply: &ChatMessage,
        started_at: i64,
        local_node_id: &str,
        return_delivery: Option<&DeliveryRecord>,
        decide: impl FnOnce(&HandoffSnapshot) -> (Vec<DeliveryRecord>, Option<ChatMessage>),
    ) -> Result<(bool, Vec<DeliveryRecord>, Option<ChatMessage>)> {
        let route = match return_delivery {
            Some(back) => NativeReplyRoute::Direct(Some(back)),
            None => NativeReplyRoute::Handoff,
        };
        self.publish_handoff_reply_with_updates(
            reply, started_at, local_node_id, route, &mut Vec::new(), decide,
        )
    }

    pub fn publish_handoff_reply_with_updates(
        &self,
        reply: &ChatMessage,
        started_at: i64,
        local_node_id: &str,
        route: NativeReplyRoute<'_>,
        refreshed: &mut Vec<String>,
        decide: impl FnOnce(&HandoffSnapshot) -> (Vec<DeliveryRecord>, Option<ChatMessage>),
    ) -> Result<(bool, Vec<DeliveryRecord>, Option<ChatMessage>)> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        // An immediate publication and a recovery worker can overlap.
        // Only one of them may insert the message or its downstream work.
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE id=?1)",
            params![reply.id], |r| r.get::<_,bool>(0))
            .map_err(|e| FlockError::Storage(e.to_string()))?
        {
            return Ok((false, Vec::new(), None));
        }
        tx.execute("DELETE FROM room_reply_outbox WHERE reply_id=?1", params![reply.id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let channel_id = match reply.reply_to.as_deref() {
            Some(parent) => Self::message_channel_on(&tx, &reply.room_id, parent)?
                .ok_or_else(|| FlockError::InvalidRequest("unknown handoff parent".into()))?,
            None => flock_core::MAIN_CHANNEL_ID.to_owned(),
        };
        let enabled = Self::room_ai_handoff_enabled_on(&tx, &reply.room_id)?;
        let source = room_handoffs::HandoffSource::resolve(&tx, reply, &Default::default())?;
        let return_delivery = match route {
            NativeReplyRoute::Direct(back) => back,
            NativeReplyRoute::Handoff => None,
        };
        let same_result = Self::matching_return_on(
            &tx,
            reply,
            &channel_id,
            Some(started_at),
            return_delivery,
            None,
            refreshed,
        )?;
        let (mut deliveries, notice) = if enabled {
            let mut previous: Vec<_> = match &source {
                Some(source) => source
                    .previous(&tx, reply, false)?
                    .into_iter()
                    .map(|(peer, _)| peer)
                    .collect(),
                None => Vec::new(),
            };
            // Explicit returns are not handoff requests. Count the verified
            // destination before budgeting any mentions in the transcript,
            // even if that window already finished its continuation.
            if let Some(saved) = &same_result {
                previous.push(
                    tx.query_row(
                        "SELECT return_peer FROM room_returns WHERE message_id=?1",
                        [&saved.id],
                        |row| row.get(0),
                    )
                    .map_err(|e| FlockError::Storage(e.to_string()))?,
                );
            }
            let snapshot = Self::handoff_snapshot(&tx, reply, &previous)?;
            decide(&snapshot)
        } else {
            (Vec::new(), None)
        };
        let stopped = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='stop_request:' || ?1)",
            params![reply.reply_to], |row| row.get::<_, bool>(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        let stale_round = match reply.reply_to.as_deref() {
            Some(parent) => room_rounds::stale_source_on(&tx, &reply.room_id, parent)?,
            None => false,
        };
        if stopped || stale_round {
            deliveries.clear();
        }
        if let Some(back) = return_delivery
            && same_result.is_none()
            && (!(stopped || stale_round) || back.target_peer == "human")
            && !deliveries.iter().any(|d| d.target_peer == back.target_peer
                && d.target_session == back.target_session)
        {
            deliveries.push(back.clone());
        }
        // Keep handoff targets even when the return itself was already sent.
        let publish = !deliveries.is_empty() || same_result.is_none();
        if publish {
            Self::insert_channel_message_on(&tx, reply, &channel_id)?;
            for delivery in &deliveries {
                if delivery.message_id != reply.id || delivery.room_id != reply.room_id {
                    return Err(FlockError::InvalidRequest("invalid reply delivery".into()));
                }
                Self::insert_delivery_on(&tx, delivery, None)?;
            }
            deliveries = Self::deliveries_for_message_on(&tx, &reply.id)?;
            // Keep a suppressed mention visible without turning a tool
            // echo or a blocked handoff into the coordinator's answer.
            let transcript = deliveries.is_empty() && matches!(route, NativeReplyRoute::Handoff);
            room_requests::record_request_on(
                &tx, reply, &channel_id, &deliveries, &room_requests::RequestOrigin {
                    local_node_id: (!local_node_id.is_empty()).then_some(local_node_id),
                    purpose: transcript.then_some("message"),
                    ..Default::default()
                },
            )?;
            Self::record_return_on(&tx, reply, &deliveries, true)?;
            if let Some(source) = source {
                source.record(&tx, reply, true)?;
            }
        }
        if let Some(msg) = &notice {
            Self::insert_checked_channel_message_on(&tx, msg, &channel_id)?;
        }
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok((publish, deliveries, notice))
    }

    fn handoff_snapshot<'a>(
        conn: &Connection,
        reply: &ChatMessage,
        previous: &'a [String],
    ) -> Result<HandoffSnapshot<'a>> {
        room_requests::handoff_snapshot_on(conn, reply, previous)
    }

    pub fn list_deliveries_for_message(&self, message_id: &str) -> Result<Vec<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        Self::deliveries_for_message_on(&conn, message_id)
    }

    fn deliveries_for_message_on(conn: &Connection, message_id: &str) -> Result<Vec<DeliveryRecord>> {
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS} FROM deliveries
             WHERE message_id = ?1 ORDER BY created_at ASC, rowid ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![message_id], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_message_op(
        &self,
        sender: &str,
        op_id: &str,
    ) -> Result<Option<(String, String, String)>> {
        let conn = self.lock_conn()?;
        Self::message_op_on(&conn, sender, op_id)
    }

    fn message_op_on(
        conn: &Connection,
        sender: &str,
        op_id: &str,
    ) -> Result<Option<(String, String, String)>> {
        let key = message_op_key(sender, op_id);
        let value: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let Some(value) = value else {
            return Ok(None);
        };
        let parsed: serde_json::Value = serde_json::from_str(&value)
            .map_err(|e| FlockError::Storage(format!("invalid message op metadata: {e}")))?;
        Ok(Some((
            parsed
                .get("message_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| FlockError::Storage("message op metadata missing message_id".into()))?
                .to_string(),
            parsed
                .get("room_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| FlockError::Storage("message op metadata missing room_id".into()))?
                .to_string(),
            parsed
                .get("fingerprint")
                .and_then(|v| v.as_str())
                .ok_or_else(|| FlockError::Storage("message op metadata missing fingerprint".into()))?
                .to_string(),
        )))
    }

    pub fn insert_message_and_deliveries_idempotent(
        &self,
        msg: &ChatMessage,
        deliveries: &[DeliveryRecord],
        sender: &str,
        op_id: &str,
        fingerprint: &str,
    ) -> Result<(bool, ChatMessage, Vec<DeliveryRecord>)> {
        let channel = self.inherited_channel(msg)?;
        self.publish_message_with_deliveries_idempotent(
            msg, Some(&channel), None, "", "", deliveries, Some((sender, op_id, fingerprint)),
        )
        .map(|(created, message, rows, _)| (created, message, rows))
    }

    fn inherited_channel(&self, msg: &ChatMessage) -> Result<String> {
        match msg.reply_to.as_deref() {
            None => Ok(flock_core::MAIN_CHANNEL_ID.to_owned()),
            Some(parent) => self.message_channel_id(&msg.room_id, parent)?.ok_or_else(|| {
                FlockError::InvalidRequest("reply_to must identify a message in this room".into())
            }),
        }
    }

    fn insert_message_on(conn: &Connection, msg: &ChatMessage) -> Result<()> {
        let channel_id = match msg.reply_to.as_deref() {
            None => flock_core::MAIN_CHANNEL_ID.to_owned(),
            Some(parent) => Self::message_channel_on(conn, &msg.room_id, parent)?.ok_or_else(|| {
                FlockError::InvalidRequest("reply_to must identify a message in this room".into())
            })?,
        };
        Self::insert_channel_message_on(conn, msg, &channel_id)
    }

    fn insert_channel_message_on(
        conn: &Connection,
        msg: &ChatMessage,
        channel_id: &str,
    ) -> Result<()> {
        let attachments_json = serde_json::to_string(&msg.attachments)?;
        let token_usage_json = msg
            .token_usage
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        conn.execute(
            &format!(
                "INSERT INTO messages ({MESSAGE_COLUMNS}, channel_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
            ),
            params![
                msg.id,
                msg.room_id,
                msg.from_peer,
                msg.from_session,
                msg.content,
                msg.reply_to,
                msg.hop_count,
                attachments_json,
                msg.created_at,
                token_usage_json,
                channel_id,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        conn.execute(
            "UPDATE rooms SET updated_at = MAX(updated_at, ?1) WHERE id = ?2",
            params![msg.created_at, msg.room_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_message(&self, message_id: &str) -> Result<Option<ChatMessage>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1");
        conn.query_row(&sql, params![message_id], row_to_message)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn attach_token_usage_to_latest_peer_message(
        &self,
        room_id: &str,
        peer_id: &str,
        session_id: Option<&str>,
        since_ms: i64,
        usage: &TokenUsage,
    ) -> Result<bool> {
        self.attach_channel_token_usage(
            room_id, flock_core::MAIN_CHANNEL_ID, peer_id, session_id, since_ms, usage,
        )
    }

    pub fn attach_channel_token_usage(
        &self,
        room_id: &str,
        channel_id: &str,
        peer_id: &str,
        session_id: Option<&str>,
        since_ms: i64,
        usage: &TokenUsage,
    ) -> Result<bool> {
        if usage.is_zero() {
            return Ok(false);
        }
        let session = session_id.map(str::trim).filter(|s| !s.is_empty());
        let json = serde_json::to_string(usage)?;
        let updated = self.lock_conn()?
            .execute(
                "UPDATE messages SET token_usage_json = ?6 WHERE id = (
                    SELECT id FROM messages
                    WHERE room_id = ?1 AND channel_id = ?2 AND from_peer = ?3
                      AND (?4 IS NULL OR from_session = ?4)
                      AND created_at >= ?5 AND token_usage_json IS NULL
                    ORDER BY created_at DESC, rowid DESC LIMIT 1
                )",
                params![room_id, channel_id, peer_id, session, since_ms, json],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(updated > 0)
    }

    pub fn room_token_usage(&self, room_id: &str) -> Result<RoomTokenUsageSummary> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT from_peer, token_usage_json FROM messages
                 WHERE room_id = ?1 AND token_usage_json IS NOT NULL",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![room_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let mut summary = RoomTokenUsageSummary {
            room_id: room_id.to_string(),
            ..Default::default()
        };
        for row in rows {
            let (from_peer, raw_json) = row.map_err(|e| FlockError::Storage(e.to_string()))?;
            let Ok(usage) = serde_json::from_str::<TokenUsage>(&raw_json) else {
                continue;
            };
            if usage.is_zero() {
                continue;
            }
            summary.message_count += 1;
            summary.input_tokens = summary.input_tokens.saturating_add(usage.input_tokens);
            summary.output_tokens = summary.output_tokens.saturating_add(usage.output_tokens);
            summary.cache_read_tokens = summary
                .cache_read_tokens
                .saturating_add(usage.cache_read_tokens);
            summary.cache_write_tokens = summary
                .cache_write_tokens
                .saturating_add(usage.cache_write_tokens);
            summary.total_tokens = summary.total_tokens.saturating_add(usage.total_tokens);
            if usage.estimated {
                summary.estimated_count += 1;
            }
            let entry = summary.by_peer.entry(from_peer).or_default();
            entry.input_tokens = entry.input_tokens.saturating_add(usage.input_tokens);
            entry.output_tokens = entry.output_tokens.saturating_add(usage.output_tokens);
            entry.cache_read_tokens = entry
                .cache_read_tokens
                .saturating_add(usage.cache_read_tokens);
            entry.cache_write_tokens = entry
                .cache_write_tokens
                .saturating_add(usage.cache_write_tokens);
            entry.total_tokens = entry.total_tokens.saturating_add(usage.total_tokens);
            entry.estimated |= usage.estimated;
        }
        Ok(summary)
    }

    /// Active rooms with an outbound message or a live/delivered route for this peer session.
    pub fn other_active_rooms_for_session(
        &self,
        room_id: &str,
        peer_id: &str,
        session_id: &str,
    ) -> Result<Vec<String>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT r.id FROM rooms r JOIN (
                 SELECT room_id FROM messages WHERE from_peer = ?2 AND trim(from_session) = ?3
                 UNION
                 SELECT room_id FROM deliveries WHERE target_peer = ?2 AND trim(target_session) = ?3
                     AND status NOT IN (?4, ?5, ?6, ?7)
                 UNION
                 SELECT local_room_id FROM federation_inbound_tasks
                     WHERE remote_peer_id = ?2 AND trim(worker_session_id) = ?3
             ) AS binding ON r.id = binding.room_id
             WHERE r.id <> ?1 AND r.archived = 0 ORDER BY r.id",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(
                params![
                    room_id,
                    peer_id,
                    session_id.trim(),
                    serde_json::to_string(&DeliveryStatus::Failed)?,
                    serde_json::to_string(&DeliveryStatus::Cancelled)?,
                    serde_json::to_string("Failed")?,
                    serde_json::to_string("Cancelled")?
                ],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Returns a pending Auto delivery to session resolution after its old route conflicts.
    pub fn clear_pending_auto_session(&self, id: &str) -> Result<Option<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "UPDATE deliveries SET target_session = NULL, debounce_until = NULL,
                          wait_reason = NULL, status = ?2, updated_at = ?3
                          WHERE id = ?1 AND json_extract(session_strategy_json, '$.kind') = 'auto'
                          AND status IN (?2, ?4, ?5) RETURNING {DELIVERY_COLUMNS}"
        );
        conn.query_row(
            &sql,
            params![
                id,
                serde_json::to_string(&DeliveryStatus::Queued)?,
                now_unix_ms(),
                serde_json::to_string(&DeliveryStatus::Debouncing)?,
                serde_json::to_string(&DeliveryStatus::WaitingIdle)?
            ],
            row_to_delivery,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Returns distinct local `room_id`s in which `session_id` participated (via `messages.from_session`,
    /// `deliveries.target_session`, or `federation_inbound_tasks.worker_session_id`).
    pub fn find_room_ids_for_session(&self, session_id: &str) -> Result<Vec<String>> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT room_id FROM (
                     SELECT room_id FROM messages WHERE from_session = ?1
                     UNION
                     SELECT room_id FROM deliveries WHERE target_session = ?1
                     UNION
                     SELECT local_room_id AS room_id FROM federation_inbound_tasks WHERE worker_session_id = ?1
                 )",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![sid], |row| row.get::<_, String>(0))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    /// Room-wide history across all channels, retained for existing callers.
    pub fn list_room_messages(&self, room_id: &str, limit: usize) -> Result<Vec<ChatMessage>> {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS}
             FROM messages WHERE room_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2"
        );
        self.recent_messages(&sql, params![room_id, limit as i64])
    }

    fn recent_messages(
        &self,
        sql: &str,
        bindings: impl rusqlite::Params,
    ) -> Result<Vec<ChatMessage>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(bindings, row_to_message)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        // Return in chronological order (oldest -> newest)
        out.reverse();
        Ok(out)
    }

    /// Chronological cursor pagination for a room. Preserve the inbox's
    /// default and cap, including its blank anchor meaning "from the start".
    pub fn list_room_messages_after(
        &self,
        room_id: &str,
        after_message_id: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<ChatMessage>, bool)> {
        let limit = if limit == 0 { 50 } else { limit.clamp(1, 200) };
        let anchor = after_message_id.map(str::trim).filter(|s| !s.is_empty());
        self.room_message_page(room_id, anchor, limit, false)
    }

    /// The newest page when no anchor is supplied, otherwise the page
    /// immediately preceding the anchor. The result is always chronological.
    pub fn list_room_messages_before(
        &self,
        room_id: &str,
        before_message_id: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<ChatMessage>, bool)> {
        self.room_message_page(room_id, before_message_id, limit.clamp(1, 500), true)
    }

    /// HTTP history accepts larger pages than the inbox and defaults to the tail.
    pub fn list_room_messages_page(
        &self,
        room_id: &str,
        after: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<ChatMessage>, bool)> {
        match (after, before) {
            (Some(_), Some(_)) => Err(FlockError::InvalidRequest(
                "after_message_id and before_message_id are mutually exclusive".into(),
            )),
            (Some(id), None) => self.room_message_page(room_id, Some(id), limit.clamp(1, 500), false),
            (None, id) => self.list_room_messages_before(room_id, id, limit),
        }
    }

    fn room_message_page(
        &self,
        room_id: &str,
        anchor: Option<&str>,
        limit: usize,
        backwards: bool,
    ) -> Result<(Vec<ChatMessage>, bool)> {
        self.channel_page(room_id, None, anchor, limit, backwards)
            .map(|(rows, more)| (rows.into_iter().map(|row| row.message).collect(), more))
    }

    pub fn search_messages(
        &self,
        query: &str,
        room_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MessageSearchHit>> {
        self.search_messages_in_channel(query, room_id, None, limit)
    }

    pub fn search_messages_in_channel(
        &self,
        query: &str,
        room_id: Option<&str>,
        channel_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MessageSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let room_id = room_id.map(str::trim).filter(|s| !s.is_empty());
        let limit = limit.min(200) as i64;
        let conn = self.lock_conn()?;
        // Scope both paths before applying LIMIT. CJK substrings and malformed
        // MATCH expressions still have the legacy literal LIKE fallback.
        let mut hits = conn.prepare(
            "SELECT m.id, m.room_id, m.from_peer, m.from_session, m.content,
                    m.reply_to, m.hop_count, m.attachments_json, m.created_at, m.token_usage_json
             FROM messages_fts f JOIN messages m ON m.id = f.message_id
             WHERE messages_fts MATCH ?1 AND (?2 IS NULL OR m.room_id = ?2)
                   AND (?3 IS NULL OR m.channel_id = ?3)
             ORDER BY m.created_at DESC, m.rowid DESC LIMIT ?4",
        ).and_then(|mut stmt| {
            stmt.query_map(params![trimmed, room_id, channel_id, limit], row_to_message)?
                .collect::<rusqlite::Result<Vec<_>>>()
        }).unwrap_or_default();
        if hits.is_empty() {
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE LOWER(content) LIKE ?1 ESCAPE '\\'
                   AND (?2 IS NULL OR room_id = ?2)
                   AND (?3 IS NULL OR channel_id = ?3)
                 ORDER BY created_at DESC, rowid DESC LIMIT ?4"
            );
            let pattern = format!("%{}%", escape_like_lower(trimmed));
            hits = conn.prepare(&sql).and_then(|mut stmt| {
                stmt.query_map(params![pattern, room_id, channel_id, limit], row_to_message)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            }).map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        Ok(hits.into_iter().map(|message| {
            let snippet = build_snippet(&message.content, trimmed);
            MessageSearchHit { message, snippet }
        }).collect())
    }

    // --- Deliveries ---

    pub fn insert_delivery(&self, delivery: &DeliveryRecord) -> Result<()> {
        let conn = self.lock_conn()?;
        Self::insert_delivery_on(&conn, delivery, None)
    }

    fn insert_delivery_on(
        conn: &Connection,
        delivery: &DeliveryRecord,
        origin: Option<(&str, &str, &str)>,
    ) -> Result<()> {
        Self::insert_routed_delivery_on(conn, delivery, origin, None)
    }

    fn insert_routed_delivery_on(
        conn: &Connection,
        delivery: &DeliveryRecord,
        origin: Option<(&str, &str, &str)>,
        confirmation: Option<&room_requests::HumanConfirmation>,
    ) -> Result<()> {
        let is_pull = matches!(
            delivery.wait_reason.as_deref(),
            Some(LOCAL_PULL_PENDING | LOCAL_PULL_TAKEN)
        );
        let mut delivery =
            Self::apply_pause_on_insert(conn, delivery)?.unwrap_or_else(|| delivery.clone());
        let workspace = Self::pin_delivery_route_on_insert(conn, &mut delivery, confirmation)?;
        let strategy_json = serde_json::to_string(&delivery.session_strategy)?;
        let status_json = serde_json::to_string(&delivery.status)?;
        let remote_status_json = delivery
            .remote_status
            .map(|rs| serde_json::to_string(&rs))
            .transpose()?;
        let (origin_hub_id, origin_delivery_id, origin_room_id) = origin
            .map_or((None, None, None), |(hub, id, room)| {
                (Some(hub), Some(id), Some(room))
            });
        let sql = format!(
            "INSERT INTO deliveries ({DELIVERY_COLUMNS}, origin_hub_id, origin_delivery_id, origin_room_id, local_pull, delivery_workspace)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)"
        );
        conn.execute(
            &sql,
            params![
                delivery.id,
                delivery.message_id,
                delivery.room_id,
                delivery.from_peer,
                delivery.target_peer,
                delivery.target_session,
                strategy_json,
                status_json,
                delivery.attempts,
                delivery.last_error,
                delivery.debounce_until,
                delivery.created_at,
                delivery.updated_at,
                delivery.delivered_at,
                delivery.next_retry_at,
                delivery.lease_until,
                delivery.wait_reason,
                delivery.remote_delivery_id,
                remote_status_json,
                delivery.remote_wait_reason,
                delivery.model,
                origin_hub_id,
                origin_delivery_id,
                origin_room_id,
                is_pull,
                workspace,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_delivery(&self, delivery_id: &str) -> Result<Option<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id = ?1");
        conn.query_row(&sql, params![delivery_id], row_to_delivery)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_deliveries(
        &self,
        status_filter: Option<DeliveryStatus>,
        limit: usize,
    ) -> Result<Vec<DeliveryRecord>> {
        self.list_deliveries_filtered(status_filter, None, None, false, limit)
    }

    pub fn list_deliveries_filtered(
        &self,
        status_filter: Option<DeliveryStatus>,
        peer_filter: Option<&str>,
        room_filter: Option<&str>,
        pending_only: bool,
        limit: usize,
    ) -> Result<Vec<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let mut conditions: Vec<String> = Vec::new();
        let mut params_vec: Vec<SqlValue> = Vec::new();

        if let Some(status) = status_filter {
            conditions.push("status = ?".to_string());
            params_vec.push(SqlValue::Text(serde_json::to_string(&status)?));
        } else if pending_only {
            let active = [
                DeliveryStatus::Queued,
                DeliveryStatus::WaitingIdle,
                DeliveryStatus::Debouncing,
                DeliveryStatus::Dispatched,
                DeliveryStatus::RemoteWaiting,
            ];
            let mut placeholders = Vec::with_capacity(active.len());
            for st in active {
                placeholders.push("?");
                params_vec.push(SqlValue::Text(serde_json::to_string(&st)?));
            }
            conditions.push(format!("status IN ({})", placeholders.join(", ")));
        }

        if let Some(peer) = peer_filter.map(str::trim).filter(|s| !s.is_empty()) {
            conditions.push("target_peer = ?".to_string());
            params_vec.push(SqlValue::Text(peer.to_string()));
        }

        if let Some(room) = room_filter.map(str::trim).filter(|s| !s.is_empty()) {
            conditions.push("room_id = ?".to_string());
            params_vec.push(SqlValue::Text(room.to_string()));
        }

        let mut sql = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries");
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY created_at DESC, rowid DESC LIMIT ?");
        params_vec.push(SqlValue::Integer(limit.max(1) as i64));

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params_vec.iter()), row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn list_blocked_deliveries(&self, limit: usize) -> Result<Vec<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let waiting = serde_json::to_string(&DeliveryStatus::WaitingIdle)?;
        let remote_waiting = serde_json::to_string(&DeliveryStatus::RemoteWaiting)?;
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS}
             FROM deliveries
             WHERE status IN (?1, ?2)
             ORDER BY created_at ASC, rowid ASC
             LIMIT ?3"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![waiting, remote_waiting, limit.max(1) as i64], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn set_delivery_wait_reason(
        &self,
        delivery_id: &str,
        wait_reason: Option<&str>,
    ) -> Result<Option<DeliveryRecord>> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let affected = conn
            .execute(
                "UPDATE deliveries SET wait_reason = ?2, updated_at = MAX(updated_at + 1, ?3)
                 WHERE id = ?1 AND status NOT IN (?4, ?5, ?6) AND local_pull=0",
                params![delivery_id, wait_reason, now, serde_json::to_string(&DeliveryStatus::Cancelled)?,
                        serde_json::to_string(&DeliveryStatus::Failed)?, serde_json::to_string(&DeliveryStatus::Delivered)?],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if affected == 0 {
            return Ok(None);
        }
        let sql = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id = ?1");
        conn.query_row(&sql, params![delivery_id], row_to_delivery)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn set_delivery_origin_meta(
        &self,
        delivery_id: &str,
        origin_hub_id: &str,
        origin_delivery_id: &str,
        origin_room_id: &str,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE deliveries
             SET origin_hub_id = ?2, origin_delivery_id = ?3, origin_room_id = ?4
             WHERE id = ?1",
            params![delivery_id, origin_hub_id, origin_delivery_id, origin_room_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_delivery_origin_meta(
        &self,
        delivery_id: &str,
    ) -> Result<Option<(String, String, String)>> {
        let conn = self.lock_conn()?;
        let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT origin_hub_id, origin_delivery_id, origin_room_id FROM deliveries WHERE id = ?1",
                params![delivery_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(row.and_then(|(h, d, r)| Some((h?, d?, r?))))
    }

    pub fn set_delivery_remote_waiting(
        &self,
        delivery_id: &str,
        target_session: Option<&str>,
        remote_delivery_id: &str,
        remote_status: DeliveryStatus,
        remote_wait_reason: Option<&str>,
    ) -> Result<Option<DeliveryRecord>> {
        let now = now_unix_ms();
        let local_status_json = serde_json::to_string(&DeliveryStatus::RemoteWaiting)?;
        let remote_status_json = serde_json::to_string(&remote_status)?;
        let mut connection = self.lock_conn()?;
        let conn = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let select_sql = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id = ?1");
        let Some((mut cur, prior)) = conn
            .query_row(&select_sql, params![delivery_id], |row| {
                Ok((row_to_delivery(row)?, row.get::<_, String>(7)?))
            })
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        // An inbound callback can precede the original HTTP response. The
        // first writer binds the remote id under the IMMEDIATE transaction.
        if cur.status.is_terminal()
            || remote_delivery_id.trim().is_empty()
            || cur.remote_delivery_id.as_deref().is_some_and(|id| id != remote_delivery_id)
        {
            return Ok(None);
        }
        if let Some(ts) = target_session {
            cur.target_session = Some(ts.to_string());
        }
        cur.status = DeliveryStatus::RemoteWaiting;
        cur.last_error = None;
        cur.debounce_until = None;
        cur.delivered_at = None;
        cur.remote_delivery_id = Some(remote_delivery_id.to_string());
        cur.remote_status = Some(remote_status);
        cur.remote_wait_reason = remote_wait_reason.map(str::to_string);
        cur.wait_reason = remote_wait_reason.map(str::to_string);
        cur.updated_at = now.max(cur.updated_at.saturating_add(1));
        conn.execute(
            "UPDATE deliveries
             SET target_session = ?2, status = ?3, last_error = NULL, debounce_until = NULL,
                 delivered_at = NULL, remote_delivery_id = ?4, remote_status = ?5,
                 remote_wait_reason = ?6, wait_reason = ?6, updated_at = ?7
             WHERE id = ?1 AND status = ?8",
            params![
                delivery_id,
                cur.target_session,
                local_status_json,
                cur.remote_delivery_id,
                remote_status_json,
                cur.remote_wait_reason,
                cur.updated_at,
                prior
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        let updated = conn
            .query_row(&select_sql, params![delivery_id], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        conn.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Some(updated))
    }

    pub fn apply_remote_delivery_status(
        &self,
        origin_delivery_id: &str,
        remote_delivery_id: &str,
        remote_status: DeliveryStatus,
        target_session: Option<&str>,
        remote_wait_reason: Option<&str>,
        last_error: Option<&str>,
    ) -> Result<Option<DeliveryRecord>> {
        let now = now_unix_ms();
        let mut connection = self.lock_conn()?;
        let conn = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let select_sql = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id = ?1");
        let Some((mut cur, prior)) = conn
            .query_row(&select_sql, params![origin_delivery_id], |row| {
                Ok((row_to_delivery(row)?, row.get::<_, String>(7)?))
            })
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        // An inbound callback can precede the original HTTP response. The
        // first writer binds the remote id under the IMMEDIATE transaction.
        if cur.status.is_terminal()
            || remote_delivery_id.trim().is_empty()
            || cur.remote_delivery_id.as_deref().is_some_and(|id| id != remote_delivery_id)
        {
            return Ok(None);
        }
        if let Some(ts) = target_session.filter(|s| !s.trim().is_empty()) {
            cur.target_session = Some(ts.to_string());
        }
        cur.remote_delivery_id = Some(remote_delivery_id.to_string());
        cur.remote_status = Some(remote_status);
        match remote_status {
            DeliveryStatus::Delivered => {
                cur.status = DeliveryStatus::Delivered;
                cur.delivered_at = Some(now);
                cur.wait_reason = None;
                cur.remote_wait_reason = None;
                cur.last_error = None;
            }
            DeliveryStatus::Failed => {
                cur.status = DeliveryStatus::Failed;
                let err = last_error.or(remote_wait_reason).map(str::to_string);
                cur.last_error = err.clone();
                cur.remote_wait_reason = remote_wait_reason.map(str::to_string);
                cur.wait_reason = err;
            }
            DeliveryStatus::Cancelled => {
                cur.status = DeliveryStatus::Cancelled;
                cur.remote_wait_reason = remote_wait_reason.map(str::to_string);
                cur.wait_reason = remote_wait_reason.map(str::to_string);
            }
            _ => {
                cur.status = DeliveryStatus::RemoteWaiting;
                cur.remote_wait_reason = remote_wait_reason.map(str::to_string);
                cur.wait_reason = remote_wait_reason.map(str::to_string);
                if let Some(err) = last_error {
                    cur.last_error = Some(err.to_string());
                }
            }
        }
        cur.updated_at = now.max(cur.updated_at.saturating_add(1));
        let local_status_json = serde_json::to_string(&cur.status)?;
        let remote_status_json = serde_json::to_string(&remote_status)?;
        conn.execute(
            "UPDATE deliveries
             SET target_session = ?2, status = ?3, last_error = ?4, delivered_at = ?5,
                 remote_delivery_id = ?6, remote_status = ?7, remote_wait_reason = ?8,
                 wait_reason = ?9, updated_at = ?10
             WHERE id = ?1 AND status = ?11",
            params![
                origin_delivery_id,
                cur.target_session,
                local_status_json,
                cur.last_error,
                cur.delivered_at,
                cur.remote_delivery_id,
                remote_status_json,
                cur.remote_wait_reason,
                cur.wait_reason,
                cur.updated_at,
                prior
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        let updated = conn
            .query_row(&select_sql, params![origin_delivery_id], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        conn.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Some(updated))
    }

    pub fn count_remote_waiting_deliveries(&self, peer_id: Option<&str>) -> Result<usize> {
        let conn = self.lock_conn()?;
        let rw = serde_json::to_string(&DeliveryStatus::RemoteWaiting)?;
        let count: i64 = if let Some(pid) = peer_id {
            conn.query_row(
                "SELECT COUNT(*) FROM deliveries WHERE target_peer = ?1 AND status = ?2",
                params![pid, rw],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM deliveries WHERE status = ?1",
                params![rw],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?
        };
        Ok(count.max(0) as usize)
    }

    pub fn resolve_remote_waiting_for_room_peer(
        &self,
        room_id: &str,
        target_peer: &str,
    ) -> Result<Vec<DeliveryRecord>> {
        let now = now_unix_ms();
        let rw = serde_json::to_string(&DeliveryStatus::RemoteWaiting)?;
        let delivered = serde_json::to_string(&DeliveryStatus::Delivered)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let ids = tx
            .prepare(
                "SELECT id FROM deliveries WHERE room_id = ?1 AND target_peer = ?2 AND status = ?3
             ORDER BY created_at ASC, rowid ASC",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![room_id, target_peer, rw], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut rows = Vec::with_capacity(ids.len());
        let sql = format!(
            "UPDATE deliveries SET status = ?2, remote_status = ?2, wait_reason = NULL,
             remote_wait_reason = NULL, last_error = NULL, delivered_at = ?3, updated_at = ?3
             WHERE id = ?1 AND status = ?4 RETURNING {DELIVERY_COLUMNS}"
        );
        for id in ids {
            rows.push(
                tx.query_row(&sql, params![id, delivered, now, rw], row_to_delivery)
                    .map_err(|e| FlockError::Storage(e.to_string()))?,
            );
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(rows)
    }

    /// A wakeup can be lost or the daemon restarted before the first poll.
    pub fn pending_local_pull(&self, peer: &str) -> Result<Vec<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS} FROM deliveries
             WHERE status = ?1 AND target_peer = ?2 AND wait_reason = ?3 AND local_pull = 1
               AND NOT EXISTS (SELECT 1 FROM meta WHERE
                    (key='global_paused' AND value IN ('1','true'))
                    OR key='room_pause:' || deliveries.room_id
                    OR key='stop_request:' || deliveries.message_id)
             ORDER BY created_at, rowid"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(
                params![
                    serde_json::to_string(&DeliveryStatus::Queued)?,
                    peer,
                    LOCAL_PULL_PENDING,
                ],
                row_to_delivery,
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Publish a transition only if its snapshot still owns this attempt.
    /// New work also checks the kill switch in the write itself. A receipt for
    /// an already started attempt is still allowed while paused.
    pub fn update_delivery_if_current(
        &self,
        expected: &DeliveryRecord,
        next: &DeliveryRecord,
        require_unpaused: bool,
    ) -> Result<Option<DeliveryRecord>> {
        Ok(self.update_delivery_with_changes(expected, next, require_unpaused)?.0)
    }

    /// Also return the attempts made obsolete by an automatic retry. The
    /// caller publishes those UI changes only after this transaction commits.
    pub fn update_delivery_with_changes(
        &self,
        expected: &DeliveryRecord,
        next: &DeliveryRecord,
        require_unpaused: bool,
    ) -> Result<(Option<DeliveryRecord>, Vec<DeliveryRecord>)> {
        let mut conn = self.lock_conn()?;
        let requeued = next.status.is_pending()
            && !expected.status.is_pending()
            && expected.wait_reason.as_deref() != Some(AWAITING_DISPATCH_START);
        let claiming_session = !matches!(expected.session_strategy, SessionStrategy::New { .. })
            && (expected.status.is_pending()
                || expected.wait_reason.as_deref() == Some(AWAITING_DISPATCH_START))
            && (next.status == DeliveryStatus::Delivered
                || next.wait_reason.as_deref() == Some(LOCAL_PULL_TAKEN));
        let retire = expected.attempts > 0 && (requeued || next.attempts != expected.attempts);
        if !claiming_session && !retire {
            return Ok((Self::update_current_on(&conn, expected, next, require_unpaused)?, Vec::new()));
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if claiming_session && !Self::delivery_session_matches_on(&tx, expected, next.target_session.as_deref())? {
            return Ok((None, Vec::new()));
        }
        let updated = Self::update_current_on(&tx, expected, next, require_unpaused)?;
        let retired = if retire && updated.is_some() {
            Self::retire_handoffs_on(&tx, expected)?
        } else {
            Vec::new()
        };
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok((updated, retired))
    }

    /// Either the prepared prompt still describes every reserved item, or
    /// roll back the entire start and let the caller rebuild the prompt.
    pub fn start_reserved_deliveries(
        &self,
        reserved: &[DeliveryRecord],
    ) -> Result<Option<Vec<DeliveryRecord>>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        for d in reserved {
            if let Some(session) = d.target_session.as_deref()
                && (Self::session_dispatch_active_on(&tx, &d.target_peer, session)?
                    || !Self::delivery_session_matches_on(&tx, d, Some(session))?)
            {
                return Ok(None);
            }
        }
        let mut started = Vec::with_capacity(reserved.len());
        for d in reserved {
            if d.status != DeliveryStatus::Dispatched
                || d.wait_reason.as_deref() != Some(AWAITING_DISPATCH_START)
            {
                return Ok(None);
            }
            let next = DeliveryRecord {
                attempts: d.attempts + 1,
                wait_reason: None,
                ..d.clone()
            };
            let Some(row) = Self::update_current_on(&tx, d, &next, true)? else {
                return Ok(None);
            };
            started.push(row);
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Some(started))
    }

    fn update_current_on(
        conn: &Connection,
        expected: &DeliveryRecord,
        next: &DeliveryRecord,
        require_unpaused: bool,
    ) -> Result<Option<DeliveryRecord>> {
        if expected.id != next.id
            || expected.room_id != next.room_id
            || expected.message_id != next.message_id
            || expected.target_peer != next.target_peer
            || expected.from_peer != next.from_peer
            || expected.session_strategy != next.session_strategy
            || expected.model != next.model
            || expected.status.is_terminal()
            || next.attempts < expected.attempts
        {
            return Ok(None);
        }
        let reserved = expected.status == DeliveryStatus::Dispatched
            && expected.wait_reason.as_deref() == Some(AWAITING_DISPATCH_START);
        // Starting or claiming new work is guarded even if the caller
        // accidentally uses the callback path. Receipts may arrive later.
        let require_unpaused = require_unpaused
            || ((expected.status.is_pending() || reserved)
                && !matches!(next.status, DeliveryStatus::Failed | DeliveryStatus::Cancelled)
                && !matches!(next.wait_reason.as_deref(), Some(ROOM_PAUSED_REASON | GLOBAL_PAUSED_REASON)));
        let sql = format!(
            "UPDATE deliveries
             SET status = ?7, attempts = ?8, target_session = ?9, wait_reason = ?10,
                 last_error = ?11, debounce_until = ?12, next_retry_at = ?13,
                 delivered_at = ?14, updated_at = MAX(updated_at + 1, ?15)
             WHERE id = ?1 AND status = ?2 AND attempts = ?3 AND updated_at = ?4
               AND target_session IS ?5 AND wait_reason IS ?6
               AND room_id = ?17 AND message_id = ?18 AND target_peer = ?19
               AND from_peer = ?20 AND model IS ?21
               AND (local_pull=0 OR ?10 IS NOT ?22)
               AND (NOT ?16 OR NOT EXISTS (
                    SELECT 1 FROM meta WHERE key = 'global_paused' AND value IN ('1','true')))
               AND (NOT ?16 OR NOT EXISTS (
                    SELECT 1 FROM meta WHERE key = 'room_pause:' || ?17))
               AND (NOT ?23 OR NOT EXISTS (
                    SELECT 1 FROM meta WHERE key = 'stop_request:' || ?18))
             RETURNING {DELIVERY_COLUMNS}"
        );
        conn.query_row(
            &sql,
            params![
                expected.id,
                serde_json::to_string(&expected.status)?,
                expected.attempts,
                expected.updated_at,
                expected.target_session,
                expected.wait_reason,
                serde_json::to_string(&next.status)?,
                next.attempts,
                next.target_session,
                next.wait_reason,
                next.last_error,
                next.debounce_until,
                next.next_retry_at,
                next.delivered_at,
                now_unix_ms(),
                require_unpaused,
                expected.room_id,
                expected.message_id,
                expected.target_peer,
                expected.from_peer,
                expected.model,
                AWAITING_DISPATCH_START,
                require_unpaused || next.status.is_pending(),
            ],
            row_to_delivery,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_pending_deliveries(&self) -> Result<Vec<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let q = serde_json::to_string(&DeliveryStatus::Queued)?;
        let w = serde_json::to_string(&DeliveryStatus::WaitingIdle)?;
        let d = serde_json::to_string(&DeliveryStatus::Debouncing)?;
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS}
             FROM deliveries
             WHERE status IN (?1, ?2, ?3)
               AND NOT EXISTS (
                 SELECT 1 FROM meta WHERE key = 'stop_request:' || deliveries.message_id
               )
             ORDER BY created_at ASC, rowid ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![q, w, d], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_delivery(
        &self,
        delivery_id: &str,
        status: DeliveryStatus,
        target_session: Option<&str>,
        attempts: Option<u32>,
        last_error: Option<Option<&str>>,
        debounce_until: Option<Option<i64>>,
        delivered_at: Option<Option<i64>>,
    ) -> Result<Option<DeliveryRecord>> {
        let Some(current) = self.get_delivery(delivery_id)? else {
            return Ok(None);
        };
        let mut next = current.clone();
        if let Some(session) = target_session {
            next.target_session = Some(session.to_owned());
        }
        next.status = status;
        next.attempts = attempts.unwrap_or(current.attempts);
        if let Some(error) = last_error {
            next.last_error = error.map(str::to_owned);
        }
        if let Some(until) = debounce_until {
            next.debounce_until = until;
        }
        if let Some(at) = delivered_at {
            next.delivered_at = at;
        }
        self.update_delivery_if_current(&current, &next, false)
    }

    pub fn schedule_delivery_retry(
        &self,
        id: &str,
        attempts: u32,
        last_error: &str,
        next_retry_at: i64,
    ) -> Result<Option<DeliveryRecord>> {
        let Some(current) = self.get_delivery(id)? else {
            return Ok(None);
        };
        let next = DeliveryRecord {
            status: DeliveryStatus::Queued,
            attempts,
            last_error: Some(last_error.into()),
            debounce_until: None,
            next_retry_at: Some(next_retry_at),
            ..current.clone()
        };
        self.update_delivery_if_current(&current, &next, false)
    }

    pub fn retry_delivery(&self, id: &str) -> Result<Option<DeliveryRecord>> {
        Ok(self.retry_delivery_with_changes(id)?.0)
    }

    pub fn retry_delivery_with_changes(
        &self,
        id: &str,
    ) -> Result<(Option<DeliveryRecord>, Vec<DeliveryRecord>)> {
        self.transition_delivery(id, DeliveryStatus::Queued, |s| s == DeliveryStatus::Failed)
    }

    pub fn cancel_delivery(&self, delivery_id: &str) -> Result<Option<DeliveryRecord>> {
        Ok(self.transition_delivery(
            delivery_id,
            DeliveryStatus::Cancelled,
            DeliveryStatus::is_pending,
        )?.0)
    }

    fn transition_delivery(
        &self,
        id: &str,
        next: DeliveryStatus,
        eligible: impl FnOnce(DeliveryStatus) -> bool,
    ) -> Result<(Option<DeliveryRecord>, Vec<DeliveryRecord>)> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let select = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id = ?1");
        let Some((current, prior)) = tx
            .query_row(&select, [id], |row| {
                Ok((row_to_delivery(row)?, row.get::<_, String>(7)?))
            })
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok((None, Vec::new()));
        };
        let reserved = current.status == DeliveryStatus::Dispatched
            && current.wait_reason.as_deref() == Some(AWAITING_DISPATCH_START);
        if !eligible(serde_json::from_str(&prior)?)
            && !(next == DeliveryStatus::Cancelled && reserved)
        {
            return Ok((Some(current), Vec::new()));
        }
        if next == DeliveryStatus::Queued && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='stop_request:' || ?1)",
            [&current.message_id],
            |row| row.get::<_, bool>(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))? {
            return Ok((Some(current), Vec::new()));
        }
        let sql = format!(
            "UPDATE deliveries
            SET status = ?2, debounce_until = NULL, next_retry_at = NULL,
                updated_at = MAX(updated_at + 1, ?3),
                wait_reason = CASE WHEN ?4 AND local_pull=1 THEN ?7 ELSE NULL END,
                last_error = CASE WHEN ?4 THEN NULL ELSE last_error END
            WHERE id = ?1 AND status = ?5 AND attempts = ?6 RETURNING {DELIVERY_COLUMNS}"
        );
        let updated = tx
            .query_row(
                &sql,
                params![
                    id,
                    serde_json::to_string(&next)?,
                    now_unix_ms(),
                    next == DeliveryStatus::Queued,
                    prior,
                    current.attempts,
                    LOCAL_PULL_PENDING
                ],
                row_to_delivery,
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let retired = if next == DeliveryStatus::Queued && current.attempts > 0 {
            Self::retire_handoffs_on(&tx, &current)?
        } else {
            Vec::new()
        };
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok((Some(updated), retired))
    }

    /// A taken local pull may already have executed. It has no replay lease.
    pub fn recover_deliveries_on_boot(&self) -> Result<Vec<DeliveryRecord>> {
        let queued = serde_json::to_string(&DeliveryStatus::Queued)?;
        let waiting = serde_json::to_string(&DeliveryStatus::WaitingIdle)?;
        let debouncing = serde_json::to_string(&DeliveryStatus::Debouncing)?;
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let now = now_unix_ms();
        {
            let conn = self.lock_conn()?;
            conn.execute(
                "UPDATE deliveries
                 SET status = ?1, debounce_until = NULL, lease_until = NULL,
                     updated_at = MAX(updated_at + 1, ?2),
                     wait_reason = CASE WHEN local_pull=1 THEN ?6 ELSE NULLIF(wait_reason, ?5) END
                 WHERE status = ?3 OR (status = ?4 AND (wait_reason = ?5 OR lease_until IS NOT NULL))",
                params![
                    queued,
                    now,
                    debouncing,
                    dispatched,
                    AWAITING_DISPATCH_START,
                    LOCAL_PULL_PENDING,
                ],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;

            // A local adapter may already have run externally. A restart
            // cannot turn that uncertainty into an invitation to re-execute.
            conn.execute(
                "UPDATE deliveries SET wait_reason=?2, updated_at=MAX(updated_at + 1,?3)
                 WHERE status=?1 AND local_pull=0 AND lease_until IS NULL
                   AND wait_reason IS NOT ?2 AND wait_reason IS NOT ?4",
                params![dispatched, DISPATCH_RESULT_UNKNOWN, now, LOCAL_PULL_TAKEN],
            ).map_err(|e| FlockError::Storage(e.to_string()))?;

            let sql = format!(
                "SELECT {DELIVERY_COLUMNS}
                 FROM deliveries
                 WHERE status IN (?1, ?2)
                   AND NOT EXISTS(SELECT 1 FROM meta WHERE key = 'stop_request:' || deliveries.message_id)
                 ORDER BY created_at ASC, rowid ASC"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![queued, waiting], row_to_delivery)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            Ok(out)
        }
    }

    pub fn count_queued_deliveries(&self, peer_id: Option<&str>) -> Result<usize> {
        let conn = self.lock_conn()?;
        let q = serde_json::to_string(&DeliveryStatus::Queued)?;
        let w = serde_json::to_string(&DeliveryStatus::WaitingIdle)?;
        let d = serde_json::to_string(&DeliveryStatus::Debouncing)?;
        let count: i64 = if let Some(pid) = peer_id {
            conn.query_row(
                "SELECT COUNT(*) FROM deliveries WHERE target_peer = ?1 AND status IN (?2, ?3, ?4)",
                params![pid, q, w, d],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM deliveries WHERE status IN (?1, ?2, ?3)",
                params![q, w, d],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?
        };
        Ok(count.max(0) as usize)
    }

    pub fn count_unacked_deliveries(&self, peer_id: Option<&str>) -> Result<usize> {
        let conn = self.lock_conn()?;
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let count: i64 = if let Some(pid) = peer_id {
            conn.query_row(
                "SELECT COUNT(*) FROM deliveries WHERE target_peer = ?1 AND status = ?2",
                params![pid, dispatched],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM deliveries WHERE status = ?1",
                params![dispatched],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?
        };
        Ok(count.max(0) as usize)
    }

    pub fn set_delivery_lease_until(
        &self,
        delivery_id: &str,
        lease_until: Option<i64>,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn
            .execute(
                "UPDATE deliveries SET lease_until = ?2 WHERE id = ?1",
                params![delivery_id, lease_until],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(affected > 0)
    }

    /// Reclaims `Dispatched` deliveries whose `lease_until` has expired (`<= now_ms`),
    /// rolling them back to `Queued` with `lease_until = NULL`.
    /// Uses a read-only `EXISTS` check first so idle queue ticks never start a write transaction.
    pub fn reclaim_expired_cloud_leases(&self, now_ms: i64) -> Result<Vec<DeliveryRecord>> {
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let queued = serde_json::to_string(&DeliveryStatus::Queued)?;
        let mut conn = self.lock_conn()?;
        let has_expired: bool = conn
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM deliveries
                    WHERE status = ?1 AND lease_until IS NOT NULL AND lease_until <= ?2
                )",
                params![dispatched, now_ms],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if !has_expired {
            return Ok(Vec::new());
        }
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let reclaimed = reclaim_expired_leases_in_tx(&tx, &dispatched, &queued, None, now_ms)?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(reclaimed)
    }

    /// Returns the earliest `lease_until` timestamp (Unix ms) among `Dispatched` deliveries, if any.
    pub fn earliest_active_cloud_lease_until(&self) -> Result<Option<i64>> {
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let conn = self.lock_conn()?;
        let earliest: Option<i64> = conn
            .query_row(
                "SELECT MIN(lease_until) FROM deliveries
                 WHERE status = ?1 AND lease_until IS NOT NULL",
                params![dispatched],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(earliest)
    }

    /// Atomically reclaims expired leases for `peer_id`, then claims up to `limit` `Queued`
    /// deliveries targeting `peer_id` (only in non-archived rooms that currently opt in `peer_id`),
    /// transitioning them to `Dispatched` with `lease_until = now_ms + lease_ms`.
    pub fn claim_cloud_inbox_deliveries(
        &self,
        peer_id: &str,
        limit: usize,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<Vec<(DeliveryRecord, ChatMessage, Room)>> {
        let queued = serde_json::to_string(&DeliveryStatus::Queued)?;
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let _ = reclaim_expired_leases_in_tx(&tx, &dispatched, &queued, Some(peer_id), now_ms)?;

        let select_sql = format!(
            "SELECT {DELIVERY_COLUMNS}
             FROM deliveries
             WHERE target_peer = ?1 AND status = ?2 AND local_pull = 0
               AND NOT EXISTS (SELECT 1 FROM meta WHERE
                   (key='global_paused' AND value IN ('1','true'))
                   OR key='room_pause:' || deliveries.room_id
                   OR key='stop_request:' || deliveries.message_id)
               AND EXISTS (SELECT 1 FROM messages m WHERE m.id = deliveries.message_id
                           AND m.room_id = deliveries.room_id AND m.channel_id = 'main')
             ORDER BY created_at ASC, rowid ASC"
        );
        let candidates = {
            let mut stmt = tx
                .prepare(&select_sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![peer_id, queued], row_to_delivery)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut list = Vec::new();
            for r in rows {
                list.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            list
        };

        let lease_until = now_ms.saturating_add(lease_ms.max(1));
        let room_sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let mut claimed = Vec::new();
        for mut d in candidates {
            if d.id.starts_with(LOCAL_HANDOFF_PREFIX) {
                continue;
            }
            if claimed.len() >= limit {
                break;
            }
            let Some(room) = tx
                .query_row(&room_sql, params![d.room_id], row_to_room)
                .optional()
                .map_err(|e| FlockError::Storage(e.to_string()))?
            else {
                continue;
            };
            if room.archived || !room.cloud_opt_in_peers.iter().any(|p| p == peer_id) {
                continue;
            }
            let msg_sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1");
            let Some(msg) = tx
                .query_row(&msg_sql, params![d.message_id], row_to_message)
                .optional()
                .map_err(|e| FlockError::Storage(e.to_string()))?
            else {
                continue;
            };

            d.status = DeliveryStatus::Dispatched;
            d.attempts = d.attempts.saturating_add(1);
            d.lease_until = Some(lease_until);
            d.updated_at = now_ms.max(d.updated_at.saturating_add(1));

            tx.execute(
                "UPDATE deliveries
                 SET status = ?2, attempts = ?3, lease_until = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![d.id, dispatched, d.attempts, d.lease_until, d.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;

            claimed.push((d, msg, room));
        }

        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(claimed)
    }

    /// Idempotently acknowledges `delivery_ids` for `peer_id`.
    /// Rejects missing deliveries or deliveries whose `target_peer != peer_id`.
    pub fn ack_cloud_deliveries(
        &self,
        peer_id: &str,
        delivery_ids: &[String],
        now_ms: i64,
    ) -> Result<CloudInboxAckResult> {
        let delivered_json = serde_json::to_string(&DeliveryStatus::Delivered)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let select_sql = format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id = ?1");

        let mut acked_ids = Vec::new();
        let mut already_delivered_ids = Vec::new();
        let mut updated_deliveries = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for raw_id in delivery_ids {
            let did = raw_id.trim();
            if did.is_empty() || !seen.insert(did.to_string()) {
                continue;
            }
            let Some(mut cur) = tx
                .query_row(&select_sql, params![did], row_to_delivery)
                .optional()
                .map_err(|e| FlockError::Storage(e.to_string()))?
            else {
                return Err(FlockError::NotFound(format!("unknown delivery '{did}'")));
            };
            if cur.target_peer != peer_id {
                return Err(FlockError::PermissionDenied(format!(
                    "delivery '{did}' does not belong to target_peer '{peer_id}'"
                )));
            }
            // A peer can change endpoints after enqueue. The v1 CloudPull wire
            // cannot represent a subset, even if a caller already knows its ID.
            if Self::message_channel_on(&tx, &cur.room_id, &cur.message_id)?.as_deref()
                != Some(flock_core::MAIN_CHANNEL_ID)
            {
                return Err(FlockError::InvalidRequest(
                    "CloudPull cannot acknowledge a subset delivery".into(),
                ));
            }
            if cur.status == DeliveryStatus::Delivered {
                already_delivered_ids.push(cur.id);
                continue;
            }
            if matches!(cur.status, DeliveryStatus::Failed | DeliveryStatus::Cancelled) {
                return Err(FlockError::InvalidRequest(format!(
                    "delivery '{did}' is in terminal status '{}'",
                    cur.status
                )));
            }
            if cur.status != DeliveryStatus::Dispatched || cur.lease_until.is_none_or(|t| t <= now_ms) {
                return Err(FlockError::InvalidRequest(format!(
                    "delivery '{did}' has no active CloudPull lease"
                )));
            }
            cur.status = DeliveryStatus::Delivered;
            cur.lease_until = None;
            cur.delivered_at = Some(now_ms);
            cur.updated_at = now_ms.max(cur.updated_at.saturating_add(1));
            tx.execute(
                "UPDATE deliveries
                 SET status = ?2, lease_until = NULL, delivered_at = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![cur.id, delivered_json, cur.delivered_at, cur.updated_at],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
            acked_ids.push(cur.id.clone());
            updated_deliveries.push(cur);
        }

        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(CloudInboxAckResult {
            acked_ids,
            already_delivered_ids,
            updated_deliveries,
        })
    }

    /// v1 CloudPull can reply to live participants of main. A subset or an
    /// imported transcript cannot establish a destination for a cloud call.
    pub fn list_room_participant_peers(&self, room_id: &str) -> Result<Vec<String>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT peer_id FROM (
                     SELECT from_peer AS peer_id, created_at, rowid FROM messages
                     WHERE room_id = ?1 AND channel_id = 'main' AND id NOT LIKE ?2
                     UNION ALL
                     SELECT d.target_peer AS peer_id, d.created_at, d.rowid
                     FROM deliveries d JOIN messages m ON m.id = d.message_id AND m.room_id = d.room_id
                     WHERE d.room_id = ?1 AND m.channel_id = 'main' AND m.id NOT LIKE ?2
                 )
                 ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![room_id, format!("{}%", flock_core::FEDERATION_HISTORY_ID_PREFIX)], |row| row.get::<_, String>(0))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for r in rows {
            let p = r.map_err(|e| FlockError::Storage(e.to_string()))?;
            if !p.trim().is_empty() && seen.insert(p.clone()) {
                out.push(p);
            }
        }
        Ok(out)
    }

    /// Finds a live main-channel session for a v1 CloudPull reply (prioritizing
    /// `reply_to` message `from_session`, then room messages, then delivered/dispatched deliveries).
    pub fn find_latest_peer_session_in_room(
        &self,
        room_id: &str,
        peer_id: &str,
        reply_to: Option<&str>,
    ) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        let history = format!("{}%", flock_core::FEDERATION_HISTORY_ID_PREFIX);
        if let Some(parent_id) = reply_to.map(str::trim).filter(|s| !s.is_empty()) {
            let parent_sid: Option<Option<String>> = conn
                .query_row(
                    "SELECT from_session FROM messages WHERE id = ?1 AND room_id = ?2
                     AND from_peer = ?3 AND channel_id = 'main' AND id NOT LIKE ?4",
                    params![parent_id, room_id, peer_id, history],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            if let Some(Some(sid)) = parent_sid {
                let trimmed = sid.trim();
                if !trimmed.is_empty() && !flock_core::is_new_session_key(trimmed) {
                    return Ok(Some(trimmed.to_string()));
                }
            }
        }

        let msg_sid: Option<String> = conn
            .query_row(
                "SELECT from_session FROM messages
                 WHERE room_id = ?1 AND from_peer = ?2 AND from_session IS NOT NULL AND TRIM(from_session) != ''
                   AND channel_id = 'main' AND id NOT LIKE ?3
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                params![room_id, peer_id, history],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if let Some(sid) = msg_sid {
            let trimmed = sid.trim();
            if !trimmed.is_empty() && !flock_core::is_new_session_key(trimmed) {
                return Ok(Some(trimmed.to_string()));
            }
        }

        let delivered = serde_json::to_string(&DeliveryStatus::Delivered)?;
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let del_sid: Option<String> = conn
            .query_row(
                "SELECT d.target_session FROM deliveries d
                 JOIN messages m ON m.id = d.message_id AND m.room_id = d.room_id
                 WHERE d.room_id = ?1 AND d.target_peer = ?2 AND d.status IN (?3, ?4)
                   AND d.target_session IS NOT NULL AND TRIM(d.target_session) != ''
                   AND m.channel_id = 'main' AND m.id NOT LIKE ?5
                 ORDER BY d.created_at DESC, d.rowid DESC LIMIT 1",
                params![room_id, peer_id, delivered, dispatched, history],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(del_sid
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !flock_core::is_new_session_key(s)))
    }

    /// Reverse-looks up the unique non-human, non-system peer associated with `session_id`.
    ///
    /// Priority:
    /// 1. `sessions` table exact match (canonicalized, deduplicated).
    /// 2. `messages` (`from_peer`, `from_session`) and `deliveries` (`target_peer`, `target_session`
    ///    with `Delivered`/`Dispatched` status), scoped to `room_id` when provided.
    ///
    /// Returns `Ok(None)` when no non-human peer matches or when multiple distinct peers share the
    /// same `session_id` (ambiguous — callers must never guess).
    pub fn find_unique_peer_by_session(
        &self,
        session_id: &str,
        room_id: Option<&str>,
    ) -> Result<Option<String>> {
        let sid = session_id.trim();
        if sid.is_empty() || flock_core::is_new_session_key(sid) {
            return Ok(None);
        }

        let is_non_peer = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return true;
            }
            let norm = normalize_peer_alias(trimmed);
            matches!(
                norm.as_deref(),
                None | Some("human") | Some("flock-goal") | Some("goal-system")
            )
        };

        enum PeerMatch {
            None,
            Unique(String),
            Ambiguous,
        }

        let classify_candidates = |raws: Vec<String>| -> Result<PeerMatch> {
            let mut unique: Vec<String> = Vec::new();
            for raw in raws {
                if is_non_peer(&raw) {
                    continue;
                }
                let canonical = self
                    .resolve_peer(&raw)?
                    .map(|p| p.id)
                    .or_else(|| normalize_peer_alias(&raw))
                    .unwrap_or_else(|| raw.trim().to_string());
                if is_non_peer(&canonical) {
                    continue;
                }
                if !unique.iter().any(|existing| existing == &canonical) {
                    unique.push(canonical);
                    if unique.len() > 1 {
                        return Ok(PeerMatch::Ambiguous);
                    }
                }
            }
            Ok(match unique.into_iter().next() {
                Some(peer) => PeerMatch::Unique(peer),
                None => PeerMatch::None,
            })
        };

        let session_candidates = {
            let conn = self.lock_conn()?;
            let mut stmt = conn
                .prepare("SELECT DISTINCT peer_id FROM sessions WHERE session_id = ?1")
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![sid], |row| row.get::<_, String>(0))
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            out
        };
        match classify_candidates(session_candidates)? {
            PeerMatch::Unique(peer) => return Ok(Some(peer)),
            // Multiple distinct peers share this session_id in `sessions`; never guess from activity.
            PeerMatch::Ambiguous => return Ok(None),
            PeerMatch::None => {}
        }

        let delivered = serde_json::to_string(&DeliveryStatus::Delivered)?;
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let scoped_room = room_id.map(str::trim).filter(|s| !s.is_empty());

        let activity_candidates = {
            let conn = self.lock_conn()?;
            if let Some(rid) = scoped_room {
                let mut stmt = conn
                    .prepare(
                        "SELECT DISTINCT peer_id FROM (
                            SELECT from_peer AS peer_id FROM messages
                            WHERE room_id = ?1 AND from_session = ?2
                            UNION ALL
                            SELECT target_peer AS peer_id FROM deliveries
                            WHERE room_id = ?1 AND target_session = ?2 AND status IN (?3, ?4)
                        )",
                    )
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
                let rows = stmt
                    .query_map(params![rid, sid, delivered, dispatched], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
                }
                out
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT DISTINCT peer_id FROM (
                            SELECT from_peer AS peer_id FROM messages
                            WHERE from_session = ?1
                            UNION ALL
                            SELECT target_peer AS peer_id FROM deliveries
                            WHERE target_session = ?1 AND status IN (?2, ?3)
                        )",
                    )
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
                let rows = stmt
                    .query_map(params![sid, delivered, dispatched], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
                }
                out
            }
        };

        Ok(match classify_candidates(activity_candidates)? {
            PeerMatch::Unique(peer) => Some(peer),
            PeerMatch::None | PeerMatch::Ambiguous => None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloudInboxAckResult {
    pub acked_ids: Vec<String>,
    pub already_delivered_ids: Vec<String>,
    pub updated_deliveries: Vec<DeliveryRecord>,
}

fn reclaim_expired_leases_in_tx(
    tx: &rusqlite::Transaction<'_>,
    dispatched_json: &str,
    queued_json: &str,
    peer_filter: Option<&str>,
    now_ms: i64,
) -> Result<Vec<DeliveryRecord>> {
    let mut out = Vec::new();
    if let Some(pid) = peer_filter {
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS}
             FROM deliveries
             WHERE target_peer = ?1 AND status = ?2 AND lease_until IS NOT NULL AND lease_until <= ?3
             ORDER BY created_at ASC, rowid ASC"
        );
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![pid, dispatched_json, now_ms], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
    } else {
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS}
             FROM deliveries
             WHERE status = ?1 AND lease_until IS NOT NULL AND lease_until <= ?2
             ORDER BY created_at ASC, rowid ASC"
        );
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![dispatched_json, now_ms], row_to_delivery)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
    }
    for d in &mut out {
        d.status = DeliveryStatus::Queued;
        d.lease_until = None;
        d.updated_at = now_ms;
        tx.execute(
            "UPDATE deliveries
             SET status = ?2, lease_until = NULL, updated_at = ?3
             WHERE id = ?1",
            params![d.id, queued_json, now_ms],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    }
    Ok(out)
}

fn row_to_peer(row: &rusqlite::Row<'_>) -> rusqlite::Result<PeerProfile> {
    let id: String = row.get(0)?;
    let display_name: String = row.get(1)?;
    let kind_raw: String = row.get(2)?;
    let caps_raw: String = row.get(3)?;
    let description: String = row.get(4)?;
    let endpoint_raw: String = row.get(5)?;
    let perms_raw: String = row.get(6)?;
    let aliases_raw: String = row.get(7)?;

    let harness_kind: HarnessKind =
        serde_json::from_str(&kind_raw).unwrap_or(HarnessKind::Remote);
    let aliases: Vec<String> = serde_json::from_str(&aliases_raw).unwrap_or_default();
    let capabilities: Vec<String> = serde_json::from_str(&caps_raw).unwrap_or_default();
    let endpoint: PeerEndpoint = serde_json::from_str(&endpoint_raw).unwrap_or_default();
    let permissions: PeerPermissions = serde_json::from_str(&perms_raw).unwrap_or_default();

    Ok(PeerProfile {
        id,
        display_name,
        aliases,
        harness_kind,
        capabilities,
        description,
        endpoint,
        permissions,
    })
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRef> {
    let peer_id: String = row.get(0)?;
    let session_id: String = row.get(1)?;
    let title: Option<String> = row.get(2)?;
    let workspace_path: Option<String> = row.get(3)?;
    let state_raw: String = row.get(4)?;
    let updated_at: i64 = row.get(5)?;
    let summary: Option<String> = row.get(6)?;
    let stalled_int: i64 = row.get::<_, Option<i64>>(7)?.unwrap_or(0);
    let busy_since: Option<i64> = row.get(8)?;
    let run_state: RunState = serde_json::from_str(&state_raw).unwrap_or(RunState::Offline);

    Ok(SessionRef {
        peer_id,
        session_id,
        title,
        workspace_path,
        run_state,
        updated_at,
        summary,
        stalled: stalled_int != 0,
        busy_since,
    })
}

fn row_to_room(row: &rusqlite::Row<'_>) -> rusqlite::Result<Room> {
    let id: String = row.get(0)?;
    let archived_int: i64 = row.get(2)?;
    let opt_in_raw: String = row.get::<_, Option<String>>(6)?.unwrap_or_else(|| "[]".to_string());
    let cloud_opt_in_peers: Vec<String> = serde_json::from_str(&opt_in_raw).unwrap_or_default();
    let members_raw: String = row.get::<_, Option<String>>(7)?.unwrap_or_else(|| "[]".to_string());
    let members: Vec<String> = serde_json::from_str(&members_raw).unwrap_or_default();
    let peer_models_raw: String =
        row.get::<_, Option<String>>(10)?.unwrap_or_else(|| "{}".to_string());
    let peer_models: std::collections::HashMap<String, String> =
        serde_json::from_str(&peer_models_raw).unwrap_or_default();
    let summary = row
        .get::<_, Option<String>>(11)?
        .map(|json| {
            serde_json::from_str(&json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    11,
                    rusqlite::types::Type::Text,
                    format!(
                        "invalid summary_json for room '{id}' at line {}, column {}",
                        error.line(),
                        error.column()
                    )
                    .into(),
                )
            })
        })
        .transpose()?;
    Ok(Room {
        id,
        title: row.get(1)?,
        archived: archived_int != 0,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        goal_id: row.get(5)?,
        cloud_opt_in_peers,
        members,
        default_cwd: row.get(8)?,
        worktree_id: row.get(9)?,
        peer_sessions: std::collections::HashMap::new(),
        peer_models,
        summary,
        authority_hub_id: row.get(12)?,
        authority_epoch: row.get(13)?,
        summary_rev: row.get(14)?,
    })
}

fn hydrate_room(conn: &Connection, mut room: Room) -> Result<Room> {
    room.members = normalize_room_members(&room.members);
    if room.members.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT peer_id FROM (
                    SELECT from_peer AS peer_id FROM messages WHERE room_id = ?1 AND id NOT LIKE ?2
                    UNION ALL
                    SELECT target_peer AS peer_id FROM deliveries WHERE room_id = ?1
                )
                WHERE trim(peer_id) <> '' AND lower(trim(peer_id)) <> 'human'
                ORDER BY peer_id",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![room.id, format!("{}%", flock_core::FEDERATION_HISTORY_ID_PREFIX)], |row| row.get::<_, String>(0))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut backfilled = Vec::new();
        for row in rows {
            backfilled.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        room.members = normalize_room_members(&backfilled);
    }

    let delivered = serde_json::to_string(&DeliveryStatus::Delivered)?;
    let queued = serde_json::to_string(&DeliveryStatus::Queued)?;
    let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
    let mut stmt = conn
        .prepare(
            "SELECT peer_id, session_id, source, status_json, strategy_json FROM (
                SELECT from_peer AS peer_id, from_session AS session_id,
                       created_at AS event_ts, 0 AS source, rowid AS sequence,
                       '' AS status_json, '' AS strategy_json
                FROM messages
                WHERE room_id = ?1 AND from_session IS NOT NULL AND trim(from_session) <> ''
                  AND created_at >= (SELECT workspace_changed_at FROM rooms WHERE id = ?1)
                  AND created_at >= COALESCE((SELECT changed_at FROM room_peer_worktrees b WHERE b.room_id=?1 AND b.peer_id=messages.from_peer), 0)
                UNION ALL
                SELECT target_peer AS peer_id, target_session AS session_id,
                       updated_at AS event_ts, 1 AS source, rowid AS sequence,
                       status AS status_json, session_strategy_json AS strategy_json
                FROM deliveries
                WHERE room_id = ?1 AND target_session IS NOT NULL AND trim(target_session) <> ''
                  AND status IN (?2, ?3, ?4)
                  AND created_at >= (SELECT workspace_changed_at FROM rooms WHERE id = ?1)
                  AND created_at >= COALESCE((SELECT changed_at FROM room_peer_worktrees b WHERE b.room_id=?1 AND b.peer_id=deliveries.target_peer), 0)
            )
            ORDER BY event_ts DESC, source DESC, sequence DESC",
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(params![room.id, delivered, queued, dispatched], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let mut peer_sessions = std::collections::HashMap::new();
    for row in rows {
        let (peer_id, session_id, source, status_json, strategy_json) =
            row.map_err(|e| FlockError::Storage(e.to_string()))?;
        if source == 1 && status_json != delivered {
            let targets_existing = matches!(
                serde_json::from_str::<SessionStrategy>(&strategy_json),
                Ok(SessionStrategy::Existing { .. })
            );
            if !targets_existing {
                continue;
            }
        }
        let Some(peer_id) = normalize_peer_alias(&peer_id) else {
            continue;
        };
        let session_id = session_id.trim();
        if peer_id == "human" || session_id.is_empty() || flock_core::is_new_session_key(session_id) {
            continue;
        }
        peer_sessions
            .entry(peer_id)
            .or_insert_with(|| session_id.to_string());
    }
    room.peer_sessions = peer_sessions;
    Ok(room)
}

fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatMessage> {
    let attachments_raw: String = row.get(7)?;
    let attachments: Vec<Attachment> = serde_json::from_str(&attachments_raw).unwrap_or_default();
    let token_usage_raw: Option<String> = row.get(9)?;
    let token_usage: Option<TokenUsage> =
        token_usage_raw.and_then(|raw| serde_json::from_str(&raw).ok());
    Ok(ChatMessage {
        id: row.get(0)?,
        room_id: row.get(1)?,
        from_peer: row.get(2)?,
        from_session: row.get(3)?,
        content: row.get(4)?,
        reply_to: row.get(5)?,
        hop_count: row.get(6)?,
        attachments,
        created_at: row.get(8)?,
        token_usage,
    })
}

fn row_to_delivery(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeliveryRecord> {
    let strategy_raw: String = row.get(6)?;
    let status_raw: String = row.get(7)?;
    let session_strategy: SessionStrategy =
        serde_json::from_str(&strategy_raw).unwrap_or(SessionStrategy::Auto);
    let status: DeliveryStatus =
        serde_json::from_str(&status_raw).unwrap_or(DeliveryStatus::Queued);
    let remote_status_raw: Option<String> = row.get(18)?;
    let remote_status: Option<DeliveryStatus> =
        remote_status_raw.and_then(|s| serde_json::from_str(&s).ok());
    Ok(DeliveryRecord {
        id: row.get(0)?,
        message_id: row.get(1)?,
        room_id: row.get(2)?,
        from_peer: row.get(3)?,
        target_peer: row.get(4)?,
        target_session: row.get(5)?,
        session_strategy,
        status,
        attempts: row.get(8)?,
        last_error: row.get(9)?,
        debounce_until: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
        delivered_at: row.get(13)?,
        next_retry_at: row.get(14)?,
        lease_until: row.get(15)?,
        wait_reason: row.get(16)?,
        remote_delivery_id: row.get(17)?,
        remote_status,
        remote_wait_reason: row.get(19)?,
        model: row.get(20)?,
    })
}

fn escape_like_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.to_lowercase().chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn build_snippet(content: &str, query: &str) -> String {
    let chars: Vec<char> = content.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let query_lower: Vec<char> = query.trim().to_lowercase().chars().collect();
    let match_pos = if !query_lower.is_empty() {
        find_subslice_case_insensitive(&chars, &query_lower).or_else(|| {
            query
                .split_whitespace()
                .next()
                .map(|tok| tok.to_lowercase().chars().collect::<Vec<char>>())
                .filter(|tok| !tok.is_empty())
                .and_then(|tok| find_subslice_case_insensitive(&chars, &tok))
        })
    } else {
        None
    };

    let max_len = 140usize;
    if chars.len() <= max_len {
        return content.to_string();
    }

    let start = match match_pos {
        Some(pos) => pos.saturating_sub(40),
        None => 0,
    };
    let end = (start + max_len).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    let slice: String = chars[start..end].iter().collect();
    out.push_str(&slice);
    if end < chars.len() {
        out.push_str("...");
    }
    out
}

fn find_subslice_case_insensitive(haystack: &[char], needle_lower: &[char]) -> Option<usize> {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return None;
    }
    let hay_lower: Vec<char> = haystack.iter().flat_map(|c| c.to_lowercase()).collect();
    if hay_lower.len() == haystack.len() {
        return hay_lower
            .windows(needle_lower.len())
            .position(|w| w == needle_lower);
    }
    let needle_str: String = needle_lower.iter().collect();
    haystack.iter().enumerate().find_map(|(idx, _)| {
        let candidate: String = haystack[idx..]
            .iter()
            .take(needle_lower.len())
            .flat_map(|c| c.to_lowercase())
            .collect();
        (candidate == needle_str).then_some(idx)
    })
}

#[cfg(test)]
mod audit_store {
    use super::*;

    #[test]
    fn list_room_messages_after_preserves_inbox_defaults_and_cap() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("room"), None).unwrap();
        for i in 0..205 {
            store.insert_message(&ChatMessage {
                id: format!("m{i}"),
                room_id: "room".into(),
                from_peer: "human".into(),
                from_session: None,
                content: "history".into(),
                reply_to: None,
                hop_count: 0,
                attachments: Vec::new(),
                created_at: i / 3,
                token_usage: None,
            }).unwrap();
        }
        let (page, more) = store.list_room_messages_after("room", Some(" "), 0).unwrap();
        assert_eq!(page.len(), 50);
        assert_eq!(page[0].id, "m0");
        assert!(more);
        let (page, more) = store.list_room_messages_after("room", Some("m0"), 500).unwrap();
        assert_eq!(page.len(), 200);
        assert_eq!(page[199].id, "m200");
        assert!(more);
        let (tail, more) = store.list_room_messages_before("room", None, 3).unwrap();
        assert_eq!(tail, store.list_room_messages("room", 3).unwrap());
        assert!(more);
        let (page, more) = store.list_room_messages_before("room", Some("m4"), 4).unwrap();
        assert_eq!(page.first().unwrap().id, "m0");
        assert_eq!(page.last().unwrap().id, "m3");
        assert!(!more);
    }

    #[test]
    fn room_ai_handoff_requires_explicit_opt_in_and_resets_on_delete() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("room"), None).unwrap();
        store.lock_conn().unwrap().execute(
            "INSERT INTO meta (key, value) VALUES ('room_ai_handoff:room', 'unexpected')",
            [],
        ).unwrap();
        assert!(!store.is_room_ai_handoff_enabled("room").unwrap());
        store.set_room_ai_handoff_enabled("room", true).unwrap();
        assert!(store.is_room_ai_handoff_enabled("room").unwrap());
        store.delete_room("room").unwrap();
        store.ensure_room(Some("room"), None).unwrap();
        assert!(!store.is_room_ai_handoff_enabled("room").unwrap());
    }

    #[test]
    fn room_sessions_ignore_placeholders_and_undelivered_attempts() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("r"), None).unwrap();
        {
            let conn = store.lock_conn().unwrap();
            conn.execute_batch(
                "INSERT INTO messages(id,room_id,from_peer,from_session,content,created_at)
                 VALUES ('m','r','sender','  __new__:pending','hello',5);",
            )
            .unwrap();
            for (ts, status, session) in [
                (1, DeliveryStatus::Delivered, "actual"),
                (2, DeliveryStatus::Queued, "queued"),
                (3, DeliveryStatus::Dispatched, "dispatched"),
                (4, DeliveryStatus::Delivered, "__new__:pending"),
            ] {
                conn.execute(
                    "INSERT INTO deliveries(id,message_id,room_id,from_peer,target_peer,
                     target_session,session_strategy_json,status,created_at,updated_at)
                     VALUES (?1,'m','r','sender','peer',?2,?3,?4,?1,?1)",
                    params![
                        ts,
                        session,
                        serde_json::to_string(&SessionStrategy::Auto).unwrap(),
                        serde_json::to_string(&status).unwrap()
                    ],
                )
                .unwrap();
            }
        }
        let room = store.get_room("r").unwrap().unwrap();
        assert_eq!(room.peer_sessions.len(), 1);
        assert_eq!(room.peer_sessions["peer"], "actual");
    }

    #[test]
    fn inferred_checkout_cannot_replace_a_concurrent_user_or_worktree_binding() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("r"), None).unwrap();
        for (cwd, tree) in [
            (Some("/explicit"), None),
            (None, Some("wt")),
            (Some("/linked"), Some("wt")),
        ] {
            let current = store.set_room_workspace("r", cwd, tree).unwrap();
            let observed = store.set_room_workspace_if_unset("r", "/inferred").unwrap();
            assert_eq!(observed, current);
            assert_eq!(store.get_room("r").unwrap(), current);
        }
        store.set_room_workspace("r", None, None).unwrap();
        let first = store
            .set_room_workspace_if_unset("r", "/first")
            .unwrap()
            .unwrap();
        assert_eq!(first.default_cwd.as_deref(), Some("/first"));
        assert_eq!(
            store.set_room_workspace_if_unset("r", "/later").unwrap(),
            Some(first)
        );
    }

    #[test]
    fn workspace_update_rolls_back_if_room_hydration_fails() {
        let store = FlockStore::open_in_memory().unwrap();
        let room = store.ensure_room(Some("r"), None).unwrap();
        // Simulate a read failure after the workspace UPDATE succeeds.
        let rename = |sql| store.lock_conn().unwrap().execute_batch(sql).unwrap();
        rename("ALTER TABLE deliveries RENAME TO unavailable");
        assert!(
            store
                .set_room_workspace("r", Some("/repo"), Some("wt"))
                .is_err()
        );
        rename("ALTER TABLE unavailable RENAME TO deliveries");
        let loaded = store.get_room("r").unwrap().unwrap();
        assert_eq!(loaded.default_cwd, room.default_cwd);
        assert_eq!(loaded.worktree_id, room.worktree_id);
    }

    #[test]
    fn detects_persisted_goal_and_task_states() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        assert!(!store.has_active_goals_or_tasks().unwrap());
        store.lock_conn().unwrap().execute_batch(
            "INSERT INTO goals(id,title,description,acceptance,workspace_path,canonical_workspace,
                origin_peer,room_id,status,created_at,updated_at)
             VALUES ('g','','','','','','peer','room','active',1,1);"
        ).unwrap();
        for state in [
            "active",
            "pending_approval",
            "needs_attention",
            "completed",
            "failed",
            "cancelled",
        ] {
            store
                .lock_conn()
                .unwrap()
                .execute("UPDATE goals SET status=?1", [state])
                .unwrap();
            assert_eq!(
                store.has_active_goals_or_tasks().unwrap(),
                matches!(state, "active" | "pending_approval" | "needs_attention"),
                "{state}"
            );
        }
        store.lock_conn().unwrap().execute_batch(
            "INSERT INTO goal_tasks(id,goal_id,key,title,instruction,assignee_peer,status,created_at,updated_at)
             VALUES ('t','g','work','','','peer','pending',1,1);"
        ).unwrap();
        for state in [
            "pending",
            "running",
            "needs_input",
            "needs_review",
            "done",
            "failed",
            "cancelled",
        ] {
            store
                .lock_conn()
                .unwrap()
                .execute("UPDATE goal_tasks SET status=?1", [state])
                .unwrap();
            assert_eq!(
                store.has_active_goals_or_tasks().unwrap(),
                !matches!(state, "done" | "failed" | "cancelled"),
                "{state}"
            );
        }
    }

    #[test]
    fn checkpoint_reports_busy_writer() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store
            .lock_conn()
            .unwrap()
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        let writer = Connection::open(dir.path().join("flock.db")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(store.checkpoint_wal_truncate().is_err());
        writer.execute_batch("ROLLBACK").unwrap();
        store.checkpoint_wal_truncate().unwrap();
    }

    #[test]
    fn lock_collision_rolls_back_entire_migration() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store.lock_conn().unwrap().execute_batch(
            r"INSERT INTO goals(id,title,description,workspace_path,canonical_workspace,origin_peer,
                    room_id,status,created_at,updated_at)
               VALUES ('g','','','x','\\?\C:\repo','peer','r','active',1,1);
               INSERT INTO goal_tasks(id,goal_id,key,title,instruction,assignee_peer,status,created_at,updated_at)
               VALUES ('a','g','a','','','peer','running',1,1),('b','g','b','','','peer','running',1,1);
               INSERT INTO goal_locks VALUES ('workspace:\\?\C:\repo','g','a',1),('workspace:C:\repo','g','b',1);
               DROP INDEX idx_goals_parent;"
        ).unwrap();
        drop(store);
        assert!(FlockStore::open(dir.path()).is_err());
        let conn = Connection::open(dir.path().join("flock.db")).unwrap();
        let state: (String, i64, i64) = conn
            .query_row(
                "SELECT canonical_workspace, (SELECT COUNT(*) FROM goal_locks),
             (SELECT COUNT(*) FROM sqlite_master WHERE name='idx_goals_parent') FROM goals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, (r"\\?\C:\repo".into(), 2, 0));
        conn.execute("DELETE FROM goal_locks WHERE task_id='b'", [])
            .unwrap();
        drop(conn);
        for _ in 0..2 {
            let store = FlockStore::open(dir.path()).unwrap();
            assert_eq!(
                store.find_held_lock_by_task("a").unwrap().as_deref(),
                Some(r"workspace:C:\repo")
            );
        }
    }

    #[test]
    fn delivery_batch_rolls_back_and_preserves_terminal_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store.ensure_room(Some("r"), None).unwrap();
        let waiting = serde_json::to_string(&DeliveryStatus::RemoteWaiting).unwrap();
        {
            let conn = store.lock_conn().unwrap();
            conn.execute_batch(
                "INSERT INTO messages(id,room_id,from_peer,content,created_at)
                VALUES ('m','r','p','hello',1);
                CREATE TRIGGER stop_second BEFORE UPDATE ON deliveries WHEN OLD.id='b'
                BEGIN SELECT RAISE(ABORT, 'simulated write error'); END;",
            )
            .unwrap();
            for id in ["a", "b"] {
                conn.execute("INSERT INTO deliveries(id,message_id,room_id,from_peer,target_peer,
                    session_strategy_json,status,created_at,updated_at) VALUES (?1,'m','r','p','q',?2,?3,1,1)",
                    params![id,serde_json::to_string(&SessionStrategy::Auto).unwrap(),waiting]).unwrap();
            }
        }
        assert!(
            store
                .resolve_remote_waiting_for_room_peer("r", "q")
                .is_err()
        );
        assert_eq!(
            store.get_delivery("a").unwrap().unwrap().status,
            DeliveryStatus::RemoteWaiting
        );
        store
            .lock_conn()
            .unwrap()
            .execute_batch("DROP TRIGGER stop_second")
            .unwrap();
        let rows = store
            .resolve_remote_waiting_for_room_peer("r", "q")
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], store.get_delivery("a").unwrap().unwrap());
        assert_eq!(
            store.cancel_delivery("a").unwrap().unwrap().status,
            DeliveryStatus::Delivered
        );
        assert_eq!(
            store.retry_delivery("a").unwrap().unwrap().status,
            DeliveryStatus::Delivered
        );
        assert!(
            store
                .resolve_remote_waiting_for_room_peer("r", "q")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn invalid_active_manifest_aborts_gc_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store.lock_conn().unwrap().execute_batch(
            "INSERT INTO workspace_projections(id,role,origin_node_id,status,created_at,updated_at,
                candidate_manifest_json) VALUES ('proj','worker','node','ready',1,1,'{');"
        ).unwrap();
        assert!(store.list_active_projection_blob_hashes().is_err());
    }

    #[test]
    fn find_unique_peer_by_session_resolves_unique_and_rejects_ambiguous() {
        let store = FlockStore::open_in_memory().unwrap();
        for (id, alias) in [("chatgpt", "codex"), ("claude", "cc")] {
            store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![alias.into()],
                    harness_kind: HarnessKind::DshDesktop,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions::default(),
                })
                .unwrap();
        }
        store
            .upsert_session(&SessionRef {
                peer_id: "chatgpt".into(),
                session_id: "sid-codex-1".into(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: 1,
                summary: None,
                stalled: false,
                busy_since: None,
            })
            .unwrap();
        // Ambiguous across two peers in sessions table.
        for peer in ["chatgpt", "claude"] {
            store
                .upsert_session(&SessionRef {
                    peer_id: peer.into(),
                    session_id: "sid-shared".into(),
                    title: None,
                    workspace_path: None,
                    run_state: RunState::Idle,
                    updated_at: 1,
                    summary: None,
                    stalled: false,
                    busy_since: None,
                })
                .unwrap();
        }

        // Empty and ephemeral placeholders never resolve.
        assert_eq!(store.find_unique_peer_by_session("", None).unwrap(), None);
        assert_eq!(
            store
                .find_unique_peer_by_session("__new__:room:1", None)
                .unwrap(),
            None
        );
        // Unique match in `sessions`.
        assert_eq!(
            store
                .find_unique_peer_by_session("sid-codex-1", None)
                .unwrap()
                .as_deref(),
            Some("chatgpt")
        );
        // Ambiguous match in `sessions` returns None even if a single message exists in room.
        let room = store
            .create_room(Some("r-ambig"), &["chatgpt".into(), "claude".into()], None, None)
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "m-ambig".into(),
                room_id: room.id.clone(),
                from_peer: "chatgpt".into(),
                from_session: Some("sid-shared".into()),
                content: "hi".into(),
                reply_to: None,
                hop_count: 1,
                attachments: vec![],
                created_at: 10,
                token_usage: None,
            })
            .unwrap();
        assert_eq!(
            store
                .find_unique_peer_by_session("sid-shared", Some(&room.id))
                .unwrap(),
            None
        );

        // Fallback to messages/deliveries ignores prior buggy `human` / `flock-goal` rows.
        store
            .insert_message(&ChatMessage {
                id: "m-human-bug".into(),
                room_id: room.id.clone(),
                from_peer: "human".into(),
                from_session: Some("sid-del-only".into()),
                content: "misattributed".into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: 11,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "m-goal-sys".into(),
                room_id: room.id.clone(),
                from_peer: "flock-goal".into(),
                from_session: Some("sid-del-only".into()),
                content: "system".into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: 12,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_delivery(&DeliveryRecord {
                id: "d-del-only".into(),
                message_id: "m-human-bug".into(),
                room_id: room.id.clone(),
                from_peer: "human".into(),
                target_peer: "cc".into(),
                target_session: Some("sid-del-only".into()),
                session_strategy: SessionStrategy::Existing {
                    session_id: "sid-del-only".into(),
                    fallback_to_new: false,
                },
                status: DeliveryStatus::Delivered,
                attempts: 1,
                last_error: None,
                debounce_until: None,
                next_retry_at: None,
                created_at: 13,
                updated_at: 13,
                delivered_at: Some(13),
                lease_until: None,
                wait_reason: None,
                remote_delivery_id: None,
                remote_status: None,
                remote_wait_reason: None,
                model: None,
            })
            .unwrap();
        assert_eq!(
            store
                .find_unique_peer_by_session("sid-del-only", Some(&room.id))
                .unwrap()
                .as_deref(),
            Some("claude")
        );
    }

    #[test]
    fn peer_models_and_room_token_usage_persist_and_aggregate() {
        let store = FlockStore::open_in_memory().unwrap();
        let room = store
            .create_room(
                Some("Usage Room"),
                &["pi".into(), "chatgpt".into()],
                None,
                None,
            )
            .unwrap();
        assert!(room.peer_models.is_empty());

        let mut models = std::collections::HashMap::new();
        models.insert("pi".to_string(), "  openai/gpt-5  ".to_string());
        models.insert("chatgpt".to_string(), "   ".to_string());
        let updated = store
            .set_room_peer_models(&room.id, &models)
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.peer_models.get("pi").map(String::as_str),
            Some("openai/gpt-5")
        );
        assert!(!updated.peer_models.contains_key("chatgpt"));

        let listed = store.list_rooms().unwrap();
        assert_eq!(
            listed
                .iter()
                .find(|r| r.id == room.id)
                .unwrap()
                .peer_models
                .get("pi")
                .map(String::as_str),
            Some("openai/gpt-5")
        );

        let u_pi = TokenUsage {
            input_tokens: 100,
            output_tokens: 40,
            cache_read_tokens: 20,
            cache_write_tokens: 5,
            total_tokens: 165,
            estimated: false,
        };
        store
            .insert_message(&ChatMessage {
                id: "m-pi-1".into(),
                room_id: room.id.clone(),
                from_peer: "pi".into(),
                from_session: Some("s-pi".into()),
                content: "needle exact".into(),
                reply_to: None,
                hop_count: 1,
                attachments: vec![],
                created_at: 100,
                token_usage: Some(u_pi.clone()),
            })
            .unwrap();
        let u_est = TokenUsage::estimate_from_text("hello world", "reply text");
        store
            .insert_message(&ChatMessage {
                id: "m-gpt-1".into(),
                room_id: room.id.clone(),
                from_peer: "chatgpt".into(),
                from_session: Some("s-gpt".into()),
                content: "estimated reply".into(),
                reply_to: Some("m-pi-1".into()),
                hop_count: 1,
                attachments: vec![],
                created_at: 200,
                token_usage: Some(u_est.clone()),
            })
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "m-human-1".into(),
                room_id: room.id.clone(),
                from_peer: "human".into(),
                from_session: None,
                content: "no usage".into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: 50,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "m-pi-2".into(),
                room_id: room.id.clone(),
                from_peer: "pi".into(),
                from_session: Some("s-pi".into()),
                content: "sent via flock_send".into(),
                reply_to: None,
                hop_count: 1,
                attachments: vec![],
                created_at: 300,
                token_usage: None,
            })
            .unwrap();
        assert!(
            store
                .attach_token_usage_to_latest_peer_message(
                    &room.id,
                    "pi",
                    Some("s-pi"),
                    250,
                    &TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        total_tokens: 15,
                        estimated: false,
                    }
                )
                .unwrap()
        );

        assert_eq!(
            store.get_message("m-pi-1").unwrap().unwrap().token_usage,
            Some(u_pi)
        );
        assert_eq!(
            store
                .search_messages("needle", Some(&room.id), 10)
                .unwrap()[0]
                .message
                .token_usage
                .as_ref()
                .map(|u| u.total_tokens),
            Some(165)
        );

        let summary = store.room_token_usage(&room.id).unwrap();
        assert_eq!(summary.room_id, room.id);
        assert_eq!(summary.message_count, 3);
        assert_eq!(summary.estimated_count, 1);
        assert_eq!(summary.input_tokens, 110 + u_est.input_tokens);
        assert_eq!(summary.output_tokens, 45 + u_est.output_tokens);
        assert_eq!(summary.cache_read_tokens, 20);
        assert_eq!(summary.cache_write_tokens, 5);
        assert_eq!(summary.total_tokens, 180 + u_est.total_tokens);
        assert_eq!(summary.by_peer["pi"].total_tokens, 180);
        assert!(!summary.by_peer["pi"].estimated);
        assert_eq!(summary.by_peer["chatgpt"].total_tokens, u_est.total_tokens);
        assert!(summary.by_peer["chatgpt"].estimated);
    }
}
