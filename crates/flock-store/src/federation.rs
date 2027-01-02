mod reply;
mod room_sync;
pub use room_sync::StagedHistory;

use crate::{DELIVERY_COLUMNS, FlockStore, row_to_delivery};
use flock_core::{
    now_unix_ms, FederationGoalLink, FederationInboundTask, FederationPairRequest,
    FederationRoomLink, FlockError, PairRequestStatus, RemoteHubMode, RemoteHubRecord, Result,
    StoredPairRequest,
};
use rusqlite::{params, OptionalExtension};

/// Inbound room changes authorized by the hub's final membership check.
/// Absent fields leave the current room title and checkout untouched.
pub struct FederatedRoomUpdate<'a> {
    pub link: &'a FederationRoomLink,
    pub new_room: Option<&'a flock_core::Room>,
    pub history: Option<&'a StagedHistory<'a>>,
    pub title: Option<&'a str>,
    pub default_cwd: Option<&'a str>,
}

const REMOTE_HUB_COLUMNS: &str = "id, remote_node_id, display_name, os, url, fallback_urls_json, auth_token, peer_prefix, mode, enabled, auto_sync_peers, exposed_remote_peers_json, last_seen_at, last_error, created_at, updated_at";
const PAIR_REQUEST_COLUMNS: &str = "request_id, from_node_id, from_name, from_os, from_url, from_ip, verification_code, status, callback_token, poll_secret, issued_token, token_consumed, created_at, expires_at";

fn parse_hub_mode(raw: &str) -> RemoteHubMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "paired" => RemoteHubMode::Paired,
        _ => RemoteHubMode::Manual,
    }
}

fn hub_mode_str(mode: RemoteHubMode) -> &'static str {
    match mode {
        RemoteHubMode::Paired => "paired",
        RemoteHubMode::Manual => "manual",
    }
}

fn row_to_remote_hub(row: &rusqlite::Row<'_>) -> rusqlite::Result<RemoteHubRecord> {
    let fallback_raw: String = row.get(5)?;
    let mode_raw: String = row.get(8)?;
    let enabled_i: i64 = row.get(9)?;
    let auto_sync_i: i64 = row.get(10)?;
    let exposed_raw: Option<String> = row.get(11)?;

    let fallback_urls: Vec<String> = serde_json::from_str(&fallback_raw).unwrap_or_default();
    let exposed_remote_peers: Option<Vec<String>> =
        exposed_raw.and_then(|raw| serde_json::from_str(&raw).ok());

    Ok(RemoteHubRecord {
        id: row.get(0)?,
        remote_node_id: row.get(1)?,
        display_name: row.get(2)?,
        os: row.get(3)?,
        url: row.get(4)?,
        fallback_urls,
        auth_token: row.get(6)?,
        peer_prefix: row.get(7)?,
        mode: parse_hub_mode(&mode_raw),
        enabled: enabled_i != 0,
        auto_sync_peers: auto_sync_i != 0,
        exposed_remote_peers,
        last_seen_at: row.get(12)?,
        last_error: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

fn row_to_stored_pair_request(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredPairRequest> {
    let status_raw: String = row.get(7)?;
    let consumed_i: i64 = row.get(11)?;
    Ok(StoredPairRequest {
        request: FederationPairRequest {
            request_id: row.get(0)?,
            from_node_id: row.get(1)?,
            from_name: row.get(2)?,
            from_os: row.get(3)?,
            from_url: row.get(4)?,
            from_ip: row.get(5)?,
            verification_code: row.get(6)?,
            status: PairRequestStatus::parse_str(&status_raw).unwrap_or(PairRequestStatus::Pending),
            created_at: row.get(12)?,
            expires_at: row.get(13)?,
        },
        callback_token: row.get(8)?,
        poll_secret: row.get(9)?,
        issued_token: row.get(10)?,
        token_consumed: consumed_i != 0,
    })
}

impl FlockStore {
    pub fn list_remote_hubs(&self) -> Result<Vec<RemoteHubRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {REMOTE_HUB_COLUMNS} FROM remote_hubs ORDER BY created_at ASC, id ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], row_to_remote_hub)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_remote_hub(&self, id: &str) -> Result<Option<RemoteHubRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {REMOTE_HUB_COLUMNS} FROM remote_hubs WHERE id = ?1");
        conn.query_row(&sql, params![id], row_to_remote_hub)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn get_remote_hub_by_node_id(&self, remote_node_id: &str) -> Result<Option<RemoteHubRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {REMOTE_HUB_COLUMNS} FROM remote_hubs WHERE remote_node_id = ?1 LIMIT 1"
        );
        conn.query_row(&sql, params![remote_node_id], row_to_remote_hub)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn upsert_remote_hub(&self, hub: &RemoteHubRecord) -> Result<()> {
        let conn = self.lock_conn()?;
        let fallback_json = serde_json::to_string(&hub.fallback_urls)?;
        let exposed_json = hub
            .exposed_remote_peers
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        conn.execute(
            "INSERT INTO remote_hubs (
                id, remote_node_id, display_name, os, url, fallback_urls_json, auth_token,
                peer_prefix, mode, enabled, auto_sync_peers, exposed_remote_peers_json,
                last_seen_at, last_error, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(id) DO UPDATE SET
                remote_node_id = excluded.remote_node_id,
                display_name = excluded.display_name,
                os = excluded.os,
                url = excluded.url,
                fallback_urls_json = excluded.fallback_urls_json,
                auth_token = excluded.auth_token,
                peer_prefix = excluded.peer_prefix,
                mode = excluded.mode,
                enabled = excluded.enabled,
                auto_sync_peers = excluded.auto_sync_peers,
                exposed_remote_peers_json = excluded.exposed_remote_peers_json,
                last_seen_at = excluded.last_seen_at,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at",
            params![
                hub.id,
                hub.remote_node_id,
                hub.display_name,
                hub.os,
                hub.url,
                fallback_json,
                hub.auth_token,
                hub.peer_prefix,
                hub_mode_str(hub.mode),
                if hub.enabled { 1 } else { 0 },
                if hub.auto_sync_peers { 1 } else { 0 },
                exposed_json,
                hub.last_seen_at,
                hub.last_error,
                hub.created_at,
                hub.updated_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn update_remote_hub_status(
        &self,
        hub_id: &str,
        remote_node_id: Option<&str>,
        os: Option<&str>,
        last_seen_at: Option<i64>,
        last_error: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        let now = now_unix_ms();
        conn.execute(
            "UPDATE remote_hubs
             SET remote_node_id = COALESCE(?2, remote_node_id),
                 os = COALESCE(?3, os),
                 last_seen_at = COALESCE(?4, last_seen_at),
                 last_error = ?5,
                 updated_at = ?6
             WHERE id = ?1",
            params![hub_id, remote_node_id, os, last_seen_at, last_error, now],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_remote_hub(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM federation_room_links WHERE remote_hub_id = ?1",
            params![id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM federation_goal_links WHERE remote_hub_id = ?1",
            params![id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "DELETE FROM federation_message_links WHERE remote_hub_id = ?1",
            params![id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        let affected = tx
            .execute("DELETE FROM remote_hubs WHERE id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(affected > 0)
    }

    pub fn insert_pair_request(&self, stored: &StoredPairRequest) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO federation_pair_requests (
                request_id, from_node_id, from_name, from_os, from_url, from_ip,
                verification_code, status, callback_token, poll_secret,
                issued_token, token_consumed, created_at, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                stored.request.request_id,
                stored.request.from_node_id,
                stored.request.from_name,
                stored.request.from_os,
                stored.request.from_url,
                stored.request.from_ip,
                stored.request.verification_code,
                stored.request.status.as_str(),
                stored.callback_token,
                stored.poll_secret,
                stored.issued_token,
                if stored.token_consumed { 1 } else { 0 },
                stored.request.created_at,
                stored.request.expires_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn prune_expired_pair_requests(&self, now_ms: i64) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE federation_pair_requests
             SET status = 'expired'
             WHERE status = 'pending' AND expires_at <= ?1",
            params![now_ms],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn list_pair_requests(&self, status: Option<PairRequestStatus>) -> Result<Vec<FederationPairRequest>> {
        let now_ms = now_unix_ms();
        self.prune_expired_pair_requests(now_ms)?;
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(st) = status {
            let sql = format!(
                "SELECT {PAIR_REQUEST_COLUMNS} FROM federation_pair_requests
                 WHERE status = ?1 ORDER BY created_at DESC"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![st.as_str()], row_to_stored_pair_request)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for row in rows {
                out.push(
                    row.map_err(|e| FlockError::Storage(e.to_string()))?
                        .request,
                );
            }
        } else {
            let sql = format!(
                "SELECT {PAIR_REQUEST_COLUMNS} FROM federation_pair_requests
                 ORDER BY created_at DESC LIMIT 50"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], row_to_stored_pair_request)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for row in rows {
                out.push(
                    row.map_err(|e| FlockError::Storage(e.to_string()))?
                        .request,
                );
            }
        }
        Ok(out)
    }

    pub fn get_pair_request(&self, request_id: &str) -> Result<Option<StoredPairRequest>> {
        let now_ms = now_unix_ms();
        self.prune_expired_pair_requests(now_ms)?;
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {PAIR_REQUEST_COLUMNS} FROM federation_pair_requests WHERE request_id = ?1"
        );
        conn.query_row(&sql, params![request_id], row_to_stored_pair_request)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn approve_pair_request(
        &self,
        request_id: &str,
        issued_token: &str,
    ) -> Result<Option<StoredPairRequest>> {
        let now_ms = now_unix_ms();
        self.prune_expired_pair_requests(now_ms)?;
        let conn = self.lock_conn()?;
        let affected = conn
            .execute(
                "UPDATE federation_pair_requests
                 SET status = 'approved', issued_token = ?2
                 WHERE request_id = ?1 AND status = 'pending' AND expires_at > ?3",
                params![request_id, issued_token, now_ms],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if affected == 0 {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {PAIR_REQUEST_COLUMNS} FROM federation_pair_requests WHERE request_id = ?1"
        );
        conn.query_row(&sql, params![request_id], row_to_stored_pair_request)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn reject_pair_request(&self, request_id: &str) -> Result<Option<FederationPairRequest>> {
        let now_ms = now_unix_ms();
        self.prune_expired_pair_requests(now_ms)?;
        let conn = self.lock_conn()?;
        let affected = conn
            .execute(
                "UPDATE federation_pair_requests
                 SET status = 'rejected'
                 WHERE request_id = ?1 AND status = 'pending'",
                params![request_id],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if affected == 0 {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {PAIR_REQUEST_COLUMNS} FROM federation_pair_requests WHERE request_id = ?1"
        );
        let stored = conn
            .query_row(&sql, params![request_id], row_to_stored_pair_request)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(stored.map(|s| s.request))
    }

    /// Reads and atomically consumes the one-time `issued_token` for an approved pairing request
    /// when `poll_secret` matches. Returns `(status, Option<issued_token>)`.
    pub fn consume_pair_request_token(
        &self,
        request_id: &str,
        poll_secret: &str,
    ) -> Result<Option<(PairRequestStatus, Option<String>)>> {
        let now_ms = now_unix_ms();
        self.prune_expired_pair_requests(now_ms)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let sql = format!(
            "SELECT {PAIR_REQUEST_COLUMNS} FROM federation_pair_requests WHERE request_id = ?1"
        );
        let stored: Option<StoredPairRequest> = tx
            .query_row(&sql, params![request_id], row_to_stored_pair_request)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        if stored.poll_secret != poll_secret {
            return Err(FlockError::PermissionDenied(
                "invalid pairing poll secret".to_string(),
            ));
        }
        let mut token_out = None;
        if stored.request.status == PairRequestStatus::Approved && !stored.token_consumed {
            token_out = stored.issued_token.clone();
            tx.execute(
                "UPDATE federation_pair_requests
                 SET token_consumed = 1, issued_token = NULL
                 WHERE request_id = ?1",
                params![request_id],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Some((stored.request.status, token_out)))
    }

    pub fn link_federation_message(
        &self,
        hub: &str,
        remote_id: &str,
        local_id: &str,
        room_id: &str,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        Self::link_federation_message_on(&conn, hub, remote_id, local_id, room_id)
    }

    fn link_federation_message_on(
        conn: &rusqlite::Connection,
        hub: &str,
        remote_id: &str,
        local_id: &str,
        room_id: &str,
    ) -> Result<()> {
        let count = conn.execute(
            "INSERT INTO federation_message_links (remote_hub_id, remote_message_id, local_message_id, room_id)
             SELECT ?1, ?2, id, room_id FROM messages WHERE id = ?3 AND room_id = ?4
             ON CONFLICT(remote_hub_id, remote_message_id) DO UPDATE SET room_id = excluded.room_id
             WHERE federation_message_links.local_message_id = excluded.local_message_id
               AND federation_message_links.room_id = excluded.room_id",
            params![hub, remote_id, local_id, room_id],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        if count == 0 {
            return Err(FlockError::InvalidRequest(
                "cannot link remote message to this local message and room".into(),
            ));
        }
        Ok(())
    }

    pub fn federation_local_message_id(
        &self,
        hub: &str,
        remote_id: &str,
        room_id: &str,
    ) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT local_message_id FROM federation_message_links
             WHERE remote_hub_id = ?1 AND remote_message_id = ?2 AND room_id = ?3",
            params![hub, remote_id, room_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn federation_remote_message_id(
        &self,
        hub: &str,
        local_id: &str,
        room_id: &str,
    ) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT remote_message_id FROM federation_message_links
             WHERE remote_hub_id = ?1 AND local_message_id = ?2 AND room_id = ?3",
            params![hub, local_id, room_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// The message, its federation identity and all new routes become visible together.
    pub fn publish_federated_message(
        &self,
        new_message: Option<&flock_core::ChatMessage>,
        link: Option<(&str, &str)>,
        deliveries: &[flock_core::DeliveryRecord],
        origin: Option<(&str, &str, &str)>,
    ) -> Result<()> {
        self.publish_federated_message_with_room(new_message, link, deliveries, origin, None)?;
        Ok(())
    }

    /// Commit dispatch metadata in the same transaction as the message and
    /// its deduplication keys. Return the room only when its fields changed.
    pub fn publish_federated_message_with_room(
        &self,
        new_message: Option<&flock_core::ChatMessage>,
        link: Option<(&str, &str)>,
        deliveries: &[flock_core::DeliveryRecord],
        origin: Option<(&str, &str, &str)>,
        room: Option<FederatedRoomUpdate<'_>>,
    ) -> Result<Option<flock_core::Room>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut changed_room = None;
        if let Some(update) = room {
            let id = &update.link.local_room_id;
            if let Some(draft) = update.new_room {
                let msg = new_message
                    .filter(|msg| msg.room_id == *id && draft.id == *id)
                    .ok_or_else(|| FlockError::InvalidRequest("missing initial room message".into()))?;
                let mut members = vec![msg.from_peer.clone()];
                members.extend(deliveries.iter().map(|d| d.target_peer.clone()));
                // Strict INSERT: a draft must never adopt an existing room.
                Self::insert_draft_room_on(&tx, draft, &members)?;
                // Record keys are local aliases. Only authenticated node identities
                // may bind the authority of a newly mirrored room.
                if let Some(node) = update.link.verified_node_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    tx.execute("UPDATE rooms SET authority_hub_id = ?2 WHERE id = ?1", params![id, node])
                        .map_err(|e| FlockError::Storage(e.to_string()))?;
                }
                if let Some(history) = update.history {
                    Self::import_federation_history_on(&tx, id, history)?;
                }
                changed_room = Some(id);
            }
            Self::upsert_federation_room_link_on(&tx, update.link)?;
            if update.title.is_some() || update.default_cwd.is_some() {
                tx.execute(
                    "UPDATE rooms SET title = COALESCE(?2, title), default_cwd = COALESCE(?3, default_cwd),
                     updated_at = MAX(updated_at, ?4) WHERE id = ?1",
                    params![id, update.title, update.default_cwd, now_unix_ms()],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
                changed_room = Some(id);
            }
        }
        Self::publish_federated_rows_on(&tx, new_message, link, deliveries, origin, None)?;
        let updated = match changed_room {
            Some(id) => Self::get_room_on(&tx, id)?,
            None => None,
        };
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(updated)
    }

    fn publish_federated_rows_on(
        tx: &rusqlite::Connection,
        new_message: Option<&flock_core::ChatMessage>,
        link: Option<(&str, &str)>,
        deliveries: &[flock_core::DeliveryRecord],
        origin: Option<(&str, &str, &str)>,
        purpose: Option<&str>,
    ) -> Result<()> {
        if let Some(msg) = new_message {
            Self::insert_message_on(tx, msg)?;
            if let Some((hub, remote_id)) = link {
                Self::link_federation_message_on(tx, hub, remote_id, &msg.id, &msg.room_id)?;
            }
        }
        for delivery in deliveries {
            Self::insert_delivery_on(tx, delivery, origin)?;
        }
        if let Some(msg) = new_message {
            // Only live publication establishes provenance. Historical imports
            // above remain read-only rows with no invented request identity.
            let channel = Self::message_channel_on(tx, &msg.room_id, &msg.id)?
                .ok_or_else(|| FlockError::Storage("missing federated message".into()))?;
            super::room_requests::record_request_on(
                tx, msg, &channel, deliveries,
                &super::room_requests::RequestOrigin { purpose, ..Default::default() },
            )?;
        } else {
            for delivery in deliveries {
                super::room_requests::extend_federated_request_on(tx, delivery)?;
            }
        }
        Ok(())
    }

    /// Only the originating hub and room may receive this dispatch's correlation ID.
    /// With ambiguous deliveries, wait for the authoritative message mapping instead.
    pub fn stream_origin_delivery(
        &self,
        message: &str,
        target: &str,
        hub: &str,
        remote_room: &str,
    ) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT MIN(origin_delivery_id) FROM deliveries
             WHERE message_id = ?1 AND target_peer = ?2
               AND origin_hub_id = ?3 AND origin_room_id = ?4
               AND origin_delivery_id IS NOT NULL
             HAVING COUNT(*) = 1",
            params![message, target, hub, remote_room],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn find_federated_delivery(
        &self,
        message_id: &str,
        target: &str,
        origin_delivery_id: &str,
    ) -> Result<Option<flock_core::DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS} FROM deliveries
             WHERE message_id = ?1 AND target_peer = ?2 AND origin_delivery_id = ?3"
        );
        conn.query_row(
            &sql,
            params![message_id, target, origin_delivery_id],
            row_to_delivery,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn upsert_federation_room_link(&self, link: &FederationRoomLink) -> Result<()> {
        let conn = self.lock_conn()?;
        Self::upsert_federation_room_link_on(&conn, link)
    }

    fn upsert_federation_room_link_on(
        conn: &rusqlite::Connection,
        link: &FederationRoomLink,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO federation_room_links (
                local_room_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id,
                origin_token_id, verified_node_id, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(local_room_id, remote_hub_id, local_peer_id) DO UPDATE SET
                remote_room_id = excluded.remote_room_id,
                remote_peer_id = excluded.remote_peer_id,
                origin_token_id = COALESCE(excluded.origin_token_id, federation_room_links.origin_token_id),
                verified_node_id = COALESCE(excluded.verified_node_id, federation_room_links.verified_node_id),
                updated_at = excluded.updated_at",
            params![
                link.local_room_id,
                link.remote_hub_id,
                link.remote_room_id,
                link.remote_peer_id,
                link.local_peer_id,
                link.origin_token_id,
                link.verified_node_id,
                link.updated_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn find_room_links_by_local(
        &self,
        local_room_id: &str,
    ) -> Result<Vec<FederationRoomLink>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT local_room_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, origin_token_id, verified_node_id, updated_at
                 FROM federation_room_links
                 WHERE local_room_id = ?1
                 ORDER BY updated_at DESC",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![local_room_id], |row| {
                Ok(FederationRoomLink {
                    local_room_id: row.get(0)?,
                    remote_hub_id: row.get(1)?,
                    remote_room_id: row.get(2)?,
                    remote_peer_id: row.get(3)?,
                    local_peer_id: row.get(4)?,
                    origin_token_id: row.get(5)?,
                    verified_node_id: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn find_room_link_by_remote(
        &self,
        remote_hub_id: &str,
        remote_room_id: &str,
    ) -> Result<Option<FederationRoomLink>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT local_room_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, origin_token_id, verified_node_id, updated_at
             FROM federation_room_links
             WHERE remote_hub_id = ?1 AND remote_room_id = ?2
             ORDER BY updated_at DESC
             LIMIT 1",
            params![remote_hub_id, remote_room_id],
            |row| {
                Ok(FederationRoomLink {
                    local_room_id: row.get(0)?,
                    remote_hub_id: row.get(1)?,
                    remote_room_id: row.get(2)?,
                    remote_peer_id: row.get(3)?,
                    local_peer_id: row.get(4)?,
                    origin_token_id: row.get(5)?,
                    verified_node_id: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            },
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// All links for `(remote_hub_id, remote_room_id)`, newest first. Several local
    /// rooms/tokens may share one remote room, so callers must disambiguate.
    pub fn find_room_links_by_remote(
        &self,
        remote_hub_id: &str,
        remote_room_id: &str,
    ) -> Result<Vec<FederationRoomLink>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT local_room_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, origin_token_id, verified_node_id, updated_at
                 FROM federation_room_links
                 WHERE remote_hub_id = ?1 AND remote_room_id = ?2
                 ORDER BY updated_at DESC",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![remote_hub_id, remote_room_id], |row| {
                Ok(FederationRoomLink {
                    local_room_id: row.get(0)?,
                    remote_hub_id: row.get(1)?,
                    remote_room_id: row.get(2)?,
                    remote_peer_id: row.get(3)?,
                    local_peer_id: row.get(4)?,
                    origin_token_id: row.get(5)?,
                    verified_node_id: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn find_room_links_by_remote_room(
        &self,
        remote_room_id: &str,
    ) -> Result<Vec<FederationRoomLink>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT local_room_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, origin_token_id, verified_node_id, updated_at
                 FROM federation_room_links
                 WHERE remote_room_id = ?1
                 ORDER BY updated_at DESC",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![remote_room_id], |row| {
                Ok(FederationRoomLink {
                    local_room_id: row.get(0)?,
                    remote_hub_id: row.get(1)?,
                    remote_room_id: row.get(2)?,
                    remote_peer_id: row.get(3)?,
                    local_peer_id: row.get(4)?,
                    origin_token_id: row.get(5)?,
                    verified_node_id: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn upsert_federation_goal_link(&self, link: &FederationGoalLink) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO federation_goal_links (
                local_task_id, local_goal_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(local_task_id) DO UPDATE SET
                local_goal_id = excluded.local_goal_id,
                remote_hub_id = excluded.remote_hub_id,
                remote_room_id = excluded.remote_room_id,
                remote_peer_id = excluded.remote_peer_id,
                local_peer_id = excluded.local_peer_id",
            params![
                link.local_task_id,
                link.local_goal_id,
                link.remote_hub_id,
                link.remote_room_id,
                link.remote_peer_id,
                link.local_peer_id,
                link.created_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_federation_goal_link(&self, local_task_id: &str) -> Result<Option<FederationGoalLink>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT local_task_id, local_goal_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, created_at
             FROM federation_goal_links
             WHERE local_task_id = ?1",
            params![local_task_id],
            |row| {
                Ok(FederationGoalLink {
                    local_task_id: row.get(0)?,
                    local_goal_id: row.get(1)?,
                    remote_hub_id: row.get(2)?,
                    remote_room_id: row.get(3)?,
                    remote_peer_id: row.get(4)?,
                    local_peer_id: row.get(5)?,
                    created_at: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_federation_goal_links_for_goal(
        &self,
        local_goal_id: &str,
    ) -> Result<Vec<FederationGoalLink>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT local_task_id, local_goal_id, remote_hub_id, remote_room_id, remote_peer_id, local_peer_id, created_at
                 FROM federation_goal_links
                 WHERE local_goal_id = ?1",
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![local_goal_id], |row| {
                Ok(FederationGoalLink {
                    local_task_id: row.get(0)?,
                    local_goal_id: row.get(1)?,
                    remote_hub_id: row.get(2)?,
                    remote_room_id: row.get(3)?,
                    remote_peer_id: row.get(4)?,
                    local_peer_id: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn delete_federation_goal_links_for_goal(&self, local_goal_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM federation_goal_links WHERE local_goal_id = ?1",
            params![local_goal_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn upsert_federation_inbound_task(&self, task: &FederationInboundTask) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO federation_inbound_tasks (
                task_id, origin_node_id, origin_goal_id, origin_room_id,
                origin_callback_url, origin_callback_token, remote_peer_id,
                local_room_id, worker_session_id, workspace_path, verify_cmd, awaiting_input, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(task_id) DO UPDATE SET
                origin_node_id = excluded.origin_node_id,
                origin_goal_id = excluded.origin_goal_id,
                origin_room_id = excluded.origin_room_id,
                origin_callback_url = excluded.origin_callback_url,
                origin_callback_token = excluded.origin_callback_token,
                remote_peer_id = excluded.remote_peer_id,
                local_room_id = excluded.local_room_id,
                worker_session_id = excluded.worker_session_id,
                workspace_path = COALESCE(excluded.workspace_path, federation_inbound_tasks.workspace_path),
                verify_cmd = COALESCE(excluded.verify_cmd, federation_inbound_tasks.verify_cmd),
                awaiting_input = excluded.awaiting_input,
                created_at = excluded.created_at",
            params![
                task.task_id,
                task.origin_node_id,
                task.origin_goal_id,
                task.origin_room_id,
                task.origin_callback_url,
                task.origin_callback_token,
                task.remote_peer_id,
                task.local_room_id,
                task.worker_session_id,
                task.workspace_path,
                task.verify_cmd,
                i64::from(task.awaiting_input),
                task.created_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_federation_inbound_task(
        &self,
        task_id: &str,
    ) -> Result<Option<FederationInboundTask>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT task_id, origin_node_id, origin_goal_id, origin_room_id,
                    origin_callback_url, origin_callback_token, remote_peer_id,
                    local_room_id, worker_session_id, workspace_path, verify_cmd, awaiting_input, created_at
             FROM federation_inbound_tasks
             WHERE task_id = ?1",
            params![task_id],
            |row| {
                Ok(FederationInboundTask {
                    task_id: row.get(0)?,
                    origin_node_id: row.get(1)?,
                    origin_goal_id: row.get(2)?,
                    origin_room_id: row.get(3)?,
                    origin_callback_url: row.get(4)?,
                    origin_callback_token: row.get(5)?,
                    remote_peer_id: row.get(6)?,
                    local_room_id: row.get(7)?,
                    worker_session_id: row.get(8)?,
                    workspace_path: row.get(9)?,
                    verify_cmd: row.get(10)?,
                    awaiting_input: row.get::<_, i64>(11)? != 0,
                    created_at: row.get(12)?,
                })
            },
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn find_federation_inbound_task_by_room(
        &self,
        local_room_id: &str,
    ) -> Result<Option<FederationInboundTask>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT task_id, origin_node_id, origin_goal_id, origin_room_id,
                    origin_callback_url, origin_callback_token, remote_peer_id,
                    local_room_id, worker_session_id, workspace_path, verify_cmd, awaiting_input, created_at
             FROM federation_inbound_tasks
             WHERE local_room_id = ?1
             ORDER BY created_at DESC
             LIMIT 1",
            params![local_room_id],
            |row| {
                Ok(FederationInboundTask {
                    task_id: row.get(0)?,
                    origin_node_id: row.get(1)?,
                    origin_goal_id: row.get(2)?,
                    origin_room_id: row.get(3)?,
                    origin_callback_url: row.get(4)?,
                    origin_callback_token: row.get(5)?,
                    remote_peer_id: row.get(6)?,
                    local_room_id: row.get(7)?,
                    worker_session_id: row.get(8)?,
                    workspace_path: row.get(9)?,
                    verify_cmd: row.get(10)?,
                    awaiting_input: row.get::<_, i64>(11)? != 0,
                    created_at: row.get(12)?,
                })
            },
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn find_federation_inbound_task_by_worker_session(
        &self,
        peer_id: &str,
        worker_session_id: &str,
        local_room_id: Option<&str>,
    ) -> Result<Option<FederationInboundTask>> {
        let conn = self.lock_conn()?;
        let row_mapper = |row: &rusqlite::Row<'_>| {
            Ok(FederationInboundTask {
                task_id: row.get(0)?,
                origin_node_id: row.get(1)?,
                origin_goal_id: row.get(2)?,
                origin_room_id: row.get(3)?,
                origin_callback_url: row.get(4)?,
                origin_callback_token: row.get(5)?,
                remote_peer_id: row.get(6)?,
                local_room_id: row.get(7)?,
                worker_session_id: row.get(8)?,
                workspace_path: row.get(9)?,
                verify_cmd: row.get(10)?,
                awaiting_input: row.get::<_, i64>(11)? != 0,
                created_at: row.get(12)?,
            })
        };
        if let Some(rid) = local_room_id.map(str::trim).filter(|s| !s.is_empty()) {
            return conn
                .query_row(
                    "SELECT task_id, origin_node_id, origin_goal_id, origin_room_id,
                            origin_callback_url, origin_callback_token, remote_peer_id,
                            local_room_id, worker_session_id, workspace_path, verify_cmd, awaiting_input, created_at
                     FROM federation_inbound_tasks
                     WHERE remote_peer_id = ?1 AND local_room_id = ?2 AND worker_session_id = ?3
                     ORDER BY created_at DESC LIMIT 1",
                    params![peer_id, rid, worker_session_id],
                    row_mapper,
                )
                .optional()
                .map_err(|e| FlockError::Storage(e.to_string()));
        }
        if local_room_id.is_some() {
            return Ok(None);
        }
        conn.query_row(
            "SELECT task_id, origin_node_id, origin_goal_id, origin_room_id,
                    origin_callback_url, origin_callback_token, remote_peer_id,
                    local_room_id, worker_session_id, workspace_path, verify_cmd, awaiting_input, created_at
             FROM federation_inbound_tasks
             WHERE remote_peer_id = ?1 AND worker_session_id = ?2
             ORDER BY created_at DESC LIMIT 1",
            params![peer_id, worker_session_id],
            row_mapper,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn update_federation_inbound_task_session(
        &self,
        task_id: &str,
        worker_session_id: &str,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE federation_inbound_tasks SET worker_session_id = ?2 WHERE task_id = ?1",
            params![task_id, worker_session_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn set_federation_inbound_task_awaiting_input(
        &self,
        task_id: &str,
        awaiting_input: bool,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE federation_inbound_tasks SET awaiting_input = ?2 WHERE task_id = ?1",
            params![task_id, i64::from(awaiting_input)],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_peers_for_remote_hub(&self, remote_hub_id: &str) -> Result<Vec<String>> {
        let peers = self.list_peers()?;
        let mut deleted_ids = Vec::new();
        for p in peers {
            if let flock_core::PeerEndpoint::Remote {
                remote_hub_id: Some(ref hid),
                ..
            } = p.endpoint
                && hid == remote_hub_id
                && self.delete_peer(&p.id)?
            {
                deleted_ids.push(p.id);
            }
        }
        Ok(deleted_ids)
    }

    pub fn delete_federation_inbound_task(&self, task_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM federation_inbound_tasks WHERE task_id = ?1",
            params![task_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_core::{
        generate_federation_token, generate_verification_code, HarnessKind, PeerEndpoint,
        PeerPermissions, PeerProfile,
    };

    #[test]
    fn remote_hub_pair_request_and_links_roundtrip() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();

        let hub = RemoteHubRecord {
            id: "hub-win".to_string(),
            remote_node_id: Some("node-win-1".to_string()),
            display_name: "Windows PC".to_string(),
            os: Some("windows".to_string()),
            url: "http://192.168.1.88:47200".to_string(),
            fallback_urls: vec!["https://win.example.com".to_string()],
            auth_token: generate_federation_token(),
            peer_prefix: "win".to_string(),
            mode: RemoteHubMode::Manual,
            enabled: true,
            auto_sync_peers: true,
            exposed_remote_peers: None,
            last_seen_at: Some(now),
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        store.upsert_remote_hub(&hub).unwrap();
        let loaded = store.get_remote_hub("hub-win").unwrap().unwrap();
        assert_eq!(loaded.fallback_urls, vec!["https://win.example.com"]);

        // Synced peer deletion by remote_hub_id
        store
            .upsert_peer(&PeerProfile {
                id: "win:claude".to_string(),
                display_name: "Claude (Win)".to_string(),
                aliases: vec!["win:cc".to_string()],
                harness_kind: HarnessKind::Remote,
                capabilities: vec!["chat".to_string()],
                description: "Remote".to_string(),
                endpoint: PeerEndpoint::Remote {
                    url: hub.url.clone(),
                    auth_ref: None,
                    remote_hub_id: Some("hub-win".to_string()),
                    remote_peer_id: Some("claude".to_string()),
                    remote_harness_kind: Some(HarnessKind::Claude),
                },
                permissions: PeerPermissions::default(),
            })
            .unwrap();
        let deleted = store.delete_peers_for_remote_hub("hub-win").unwrap();
        assert_eq!(deleted, vec!["win:claude"]);
        assert!(store.get_peer("win:claude").unwrap().is_none());

        // Pair request one-time token consumption
        let req = StoredPairRequest {
            request: FederationPairRequest {
                request_id: "pair-1".to_string(),
                from_node_id: "node-mac".to_string(),
                from_name: "MacBook".to_string(),
                from_os: "macos".to_string(),
                from_url: "http://192.168.1.10:47200".to_string(),
                from_ip: "192.168.1.10".to_string(),
                verification_code: generate_verification_code(),
                status: PairRequestStatus::Pending,
                created_at: now,
                expires_at: now + 300_000,
            },
            callback_token: "cb-tok".to_string(),
            poll_secret: "secret-123".to_string(),
            issued_token: None,
            token_consumed: false,
        };
        store.insert_pair_request(&req).unwrap();
        let issued = generate_federation_token();
        let approved = store.approve_pair_request("pair-1", &issued).unwrap().unwrap();
        assert_eq!(approved.request.status, PairRequestStatus::Approved);

        assert!(store
            .consume_pair_request_token("pair-1", "wrong-secret")
            .is_err());
        let (st1, tok1) = store
            .consume_pair_request_token("pair-1", "secret-123")
            .unwrap()
            .unwrap();
        assert_eq!(st1, PairRequestStatus::Approved);
        assert_eq!(tok1.as_deref(), Some(issued.as_str()));

        // Second consume returns None for token
        let (st2, tok2) = store
            .consume_pair_request_token("pair-1", "secret-123")
            .unwrap()
            .unwrap();
        assert_eq!(st2, PairRequestStatus::Approved);
        assert!(tok2.is_none());

        // Inbound task
        let inbound = FederationInboundTask {
            task_id: "gtask-1".to_string(),
            origin_node_id: "node-mac".to_string(),
            origin_goal_id: "goal-1".to_string(),
            origin_room_id: "room-1".to_string(),
            origin_callback_url: Some("http://192.168.1.10:47200".to_string()),
            origin_callback_token: Some("cb-tok".to_string()),
            remote_peer_id: "claude".to_string(),
            local_room_id: "room-local-1".to_string(),
            worker_session_id: None,
            workspace_path: Some("C:\\repo".to_string()),
            verify_cmd: None,
            awaiting_input: false,
            created_at: now,
        };
        store.upsert_federation_inbound_task(&inbound).unwrap();
        store
            .update_federation_inbound_task_session("gtask-1", "sess-win-1")
            .unwrap();
        store
            .set_federation_inbound_task_awaiting_input("gtask-1", true)
            .unwrap();
        let found = store
            .find_federation_inbound_task_by_worker_session("claude", "sess-win-1", None)
            .unwrap()
            .unwrap();
        assert_eq!(found.workspace_path.as_deref(), Some("C:\\repo"));
        assert!(found.awaiting_input);
        store
            .set_federation_inbound_task_awaiting_input("gtask-1", false)
            .unwrap();
        assert!(
            !store
                .get_federation_inbound_task("gtask-1")
                .unwrap()
                .unwrap()
                .awaiting_input
        );

        // Cascade cleanup on delete_room and delete_remote_hub
        let room = store.ensure_room(Some("room-link-1"), Some("Room Link 1")).unwrap();
        store
            .upsert_federation_room_link(&FederationRoomLink {
                local_room_id: room.id.clone(),
                remote_hub_id: "hub-win".to_string(),
                remote_room_id: "remote-room-1".to_string(),
                remote_peer_id: "claude".to_string(),
                local_peer_id: "win:claude".to_string(),
                origin_token_id: None,
                verified_node_id: None,
                updated_at: now,
            })
            .unwrap();
        assert_eq!(store.find_room_links_by_local(&room.id).unwrap().len(), 1);
        assert_eq!(
            store
                .find_room_links_by_remote_room("remote-room-1")
                .unwrap()
                .len(),
            1
        );
        assert!(store.delete_room(&room.id).unwrap());
        assert!(store.find_room_links_by_local(&room.id).unwrap().is_empty());

        store
            .upsert_federation_room_link(&FederationRoomLink {
                local_room_id: "room-link-2".to_string(),
                remote_hub_id: "hub-win".to_string(),
                remote_room_id: "remote-room-2".to_string(),
                remote_peer_id: "claude".to_string(),
                local_peer_id: "win:claude".to_string(),
                origin_token_id: None,
                verified_node_id: None,
                updated_at: now,
            })
            .unwrap();
        store
            .upsert_federation_goal_link(&FederationGoalLink {
                local_task_id: "ltask-1".to_string(),
                local_goal_id: "lgoal-1".to_string(),
                remote_hub_id: "hub-win".to_string(),
                remote_room_id: "remote-room-goal".to_string(),
                remote_peer_id: "claude".to_string(),
                local_peer_id: "win:claude".to_string(),
                created_at: now,
            })
            .unwrap();
        assert!(store.delete_remote_hub("hub-win").unwrap());
        assert!(store.find_room_links_by_local("room-link-2").unwrap().is_empty());
        assert!(store.get_federation_goal_link("ltask-1").unwrap().is_none());
    }

    fn room_link(
        room: &str,
        remote_room: &str,
        local_peer: &str,
        token: Option<&str>,
        node: Option<&str>,
        updated_at: i64,
    ) -> FederationRoomLink {
        FederationRoomLink {
            local_room_id: room.to_string(),
            remote_hub_id: "hub-x".to_string(),
            remote_room_id: remote_room.to_string(),
            remote_peer_id: "claude".to_string(),
            local_peer_id: local_peer.to_string(),
            origin_token_id: token.map(str::to_string),
            verified_node_id: node.map(str::to_string),
            updated_at,
        }
    }

    #[test]
    fn room_link_ownership_persists_and_coalesce_preserves_non_null() {
        let store = FlockStore::open_in_memory().unwrap();
        store
            .upsert_federation_room_link(&room_link(
                "r1",
                "rr1",
                "p1",
                Some("tok-1"),
                Some("node-1"),
                10,
            ))
            .unwrap();
        let got = store.find_room_links_by_local("r1").unwrap();
        assert_eq!(got[0].origin_token_id.as_deref(), Some("tok-1"));
        assert_eq!(got[0].verified_node_id.as_deref(), Some("node-1"));

        // Upsert with None must not erase existing credentials.
        store
            .upsert_federation_room_link(&room_link("r1", "rr1b", "p1", None, None, 20))
            .unwrap();
        let got = store.find_room_links_by_local("r1").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].remote_room_id, "rr1b");
        assert_eq!(got[0].updated_at, 20);
        assert_eq!(got[0].origin_token_id.as_deref(), Some("tok-1"));
        assert_eq!(got[0].verified_node_id.as_deref(), Some("node-1"));

        // Non-null values do overwrite.
        store
            .upsert_federation_room_link(&room_link("r1", "rr1b", "p1", Some("tok-2"), None, 30))
            .unwrap();
        let got = store.find_room_links_by_local("r1").unwrap();
        assert_eq!(got[0].origin_token_id.as_deref(), Some("tok-2"));
        assert_eq!(got[0].verified_node_id.as_deref(), Some("node-1"));

        let by_remote = store.find_room_link_by_remote("hub-x", "rr1b").unwrap().unwrap();
        assert_eq!(by_remote.origin_token_id.as_deref(), Some("tok-2"));
        let by_room = store.find_room_links_by_remote_room("rr1b").unwrap();
        assert_eq!(by_room[0].verified_node_id.as_deref(), Some("node-1"));
    }

    #[test]
    fn find_room_links_by_remote_returns_all_tokens() {
        let store = FlockStore::open_in_memory().unwrap();
        store
            .upsert_federation_room_link(&room_link("ra", "shared", "pa", Some("tok-a"), None, 1))
            .unwrap();
        store
            .upsert_federation_room_link(&room_link("rb", "shared", "pb", Some("tok-b"), None, 3))
            .unwrap();
        store
            .upsert_federation_room_link(&room_link("rc", "other", "pc", Some("tok-c"), None, 2))
            .unwrap();
        let links = store.find_room_links_by_remote("hub-x", "shared").unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].origin_token_id.as_deref(), Some("tok-b"));
        assert_eq!(links[1].origin_token_id.as_deref(), Some("tok-a"));
        assert!(store
            .find_room_links_by_remote("hub-y", "shared")
            .unwrap()
            .is_empty());
    }

    fn msg(id: &str, room: &str, created_at: i64) -> flock_core::ChatMessage {
        flock_core::ChatMessage {
            id: id.to_string(),
            room_id: room.to_string(),
            from_peer: "claude".to_string(),
            from_session: None,
            content: format!("content-{id}"),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at,
            token_usage: None,
        }
    }

    #[test]
    fn message_links_survive_reopen_and_conflicting_publication_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        let room = store.ensure_room(None, None).unwrap().id;
        let link = Some(("hub", "remote"));
        store
            .publish_federated_message(Some(&msg("local", &room, 1)), link, &[], None)
            .unwrap();
        drop(store);

        let store = FlockStore::open(dir.path()).unwrap();
        assert!(
            store
                .publish_federated_message(Some(&msg("conflict", &room, 2)), link, &[], None)
                .is_err()
        );
        assert!(store.get_message("conflict").unwrap().is_none());
        assert_eq!(
            store
                .federation_remote_message_id("hub", "local", &room)
                .unwrap()
                .as_deref(),
            Some("remote")
        );
        assert_eq!(
            store
                .federation_local_message_id("hub", "remote", &room)
                .unwrap()
                .as_deref(),
            Some("local")
        );
        assert!(
            store
                .federation_local_message_id("hub", "remote", "different-room")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .federation_local_message_id("other", "remote", &room)
                .unwrap()
                .is_none()
        );
        store.delete_room(&room).unwrap();
        assert!(
            store
                .federation_local_message_id("hub", "remote", &room)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn list_room_messages_after_pagination_and_tie_break() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("rm-1"), Some("Room 1")).unwrap();
        store.ensure_room(Some("rm-2"), Some("Room 2")).unwrap();
        // m2/m3/m4 share a millisecond; insertion order (rowid) must break the tie.
        store.insert_message(&msg("m1", "rm-1", 100)).unwrap();
        store.insert_message(&msg("m2", "rm-1", 200)).unwrap();
        store.insert_message(&msg("m3", "rm-1", 200)).unwrap();
        store.insert_message(&msg("m4", "rm-1", 200)).unwrap();
        store.insert_message(&msg("m5", "rm-1", 300)).unwrap();
        store.insert_message(&msg("other", "rm-2", 150)).unwrap();

        let ids = |v: &[flock_core::ChatMessage]| -> Vec<String> {
            v.iter().map(|m| m.id.clone()).collect()
        };

        // Initial fetch (None and blank anchors).
        let (page, more) = store.list_room_messages_after("rm-1", None, 2).unwrap();
        assert_eq!(ids(&page), ["m1", "m2"]);
        assert!(more);
        let (page, more) = store.list_room_messages_after("rm-1", Some("  "), 10).unwrap();
        assert_eq!(ids(&page), ["m1", "m2", "m3", "m4", "m5"]);
        assert!(!more);

        // Paginate across the same-millisecond group.
        let (page, more) = store
            .list_room_messages_after("rm-1", Some("m2"), 1)
            .unwrap();
        assert_eq!(ids(&page), ["m3"]);
        assert!(more);
        let (page, more) = store
            .list_room_messages_after("rm-1", Some("m3"), 1)
            .unwrap();
        assert_eq!(ids(&page), ["m4"]);
        assert!(more);
        let (page, more) = store
            .list_room_messages_after("rm-1", Some("m4"), 1)
            .unwrap();
        assert_eq!(ids(&page), ["m5"]);
        assert!(!more);
        let (page, more) = store
            .list_room_messages_after("rm-1", Some("m5"), 5)
            .unwrap();
        assert!(page.is_empty());
        assert!(!more);

        // limit == 0 defaults to 50; returned values match get_message.
        let (page, _) = store.list_room_messages_after("rm-1", None, 0).unwrap();
        assert_eq!(page.len(), 5);
        assert_eq!(page[2], store.get_message("m3").unwrap().unwrap());

        // Cross-room and unknown anchors are rejected.
        for anchor in ["other", "missing"] {
            match store.list_room_messages_after("rm-1", Some(anchor), 10) {
                Err(FlockError::InvalidRequest(m)) => {
                    assert_eq!(m, "unknown after_message_id in room")
                }
                other => panic!("expected InvalidRequest, got {other:?}"),
            }
        }
    }

    #[test]
    fn open_migrates_room_links_table_missing_ownership_columns() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE federation_room_links (
                    local_room_id TEXT NOT NULL,
                    remote_hub_id TEXT NOT NULL,
                    remote_room_id TEXT NOT NULL,
                    remote_peer_id TEXT NOT NULL,
                    local_peer_id TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (local_room_id, remote_hub_id, local_peer_id)
                );
                INSERT INTO federation_room_links VALUES ('r-old','hub-x','rr-old','claude','p-old',5);",
            )
            .unwrap();
        }
        let store = FlockStore::open(dir.path()).unwrap();
        let old = store.find_room_links_by_local("r-old").unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].origin_token_id, None);
        assert_eq!(old[0].verified_node_id, None);
        store
            .upsert_federation_room_link(&room_link("r-old", "rr-old", "p-old", Some("t"), Some("n"), 6))
            .unwrap();
        let new = store.find_room_links_by_local("r-old").unwrap();
        assert_eq!(new[0].origin_token_id.as_deref(), Some("t"));
        assert_eq!(new[0].verified_node_id.as_deref(), Some("n"));
        drop(store);
        // Re-opening an already-migrated DB stays clean.
        FlockStore::open(dir.path()).unwrap();
    }
}
