use crate::FlockStore;
use flock_core::{
    FlockError, InboundWebhook, InboundWebhookAction, OutboundWebhook, Result, SessionStrategy,
    WebhookDeliveryLog, WebhookDeliveryStatus, WebhookEventKind, WebhookRetryPolicy,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

const OUTBOUND_COLUMNS: &str = "id, name, url, enabled, events_json, signing_secret, headers_json, retry_policy_json, created_at, updated_at";
const DELIVERY_LOG_COLUMNS: &str =
    "id, webhook_id, event, status, http_status, duration_ms, attempts, error_summary, created_at";
const INBOUND_COLUMNS: &str = "id, name, enabled, token_hash, token_prefix, signing_secret, action, default_peer_id, default_room_id, default_cwd, default_session_strategy_json, default_model, allow_model_override, created_at, updated_at, last_triggered_at";

const MAX_DELIVERY_LOGS_PER_WEBHOOK: i64 = 500;
pub const WEBHOOKS_SCHEMA_VERSION: &str = "1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebhookConfigField {
    Events,
    Headers,
    RetryPolicy,
    DeliveryStatus,
    Action,
    DefaultSessionStrategy,
}

impl WebhookConfigField {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Headers => "headers",
            Self::RetryPolicy => "retry_policy",
            Self::DeliveryStatus => "delivery_status",
            Self::Action => "action",
            Self::DefaultSessionStrategy => "default_session_strategy",
        }
    }
}

#[derive(Debug)]
struct WebhookDecodeError(WebhookConfigField);

impl fmt::Display for WebhookDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid webhook configuration field {}", self.0.as_str())
    }
}

impl Error for WebhookDecodeError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookConfigIssue {
    pub id: String,
    pub field: &'static str,
}

fn decode_error(field: WebhookConfigField) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(WebhookDecodeError(field)),
    )
}

fn decode_json<T: DeserializeOwned>(raw: &str, field: WebhookConfigField) -> rusqlite::Result<T> {
    serde_json::from_str(raw).map_err(|_| decode_error(field))
}

fn decode_field(error: &rusqlite::Error) -> Option<&'static str> {
    match error {
        rusqlite::Error::FromSqlConversionFailure(_, _, source) => source
            .downcast_ref::<WebhookDecodeError>()
            .map(|error| error.0.as_str()),
        _ => None,
    }
}

pub(crate) fn init_webhooks_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS outbound_webhooks (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            url TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            events_json TEXT NOT NULL DEFAULT '[]',
            signing_secret TEXT,
            headers_json TEXT NOT NULL DEFAULT '{}',
            retry_policy_json TEXT NOT NULL DEFAULT '{}',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS webhook_delivery_logs (
            id TEXT PRIMARY KEY,
            webhook_id TEXT NOT NULL,
            event TEXT NOT NULL,
            status TEXT NOT NULL,
            http_status INTEGER,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            attempts INTEGER NOT NULL DEFAULT 1,
            error_summary TEXT,
            created_at INTEGER NOT NULL,
            FOREIGN KEY (webhook_id) REFERENCES outbound_webhooks(id) ON DELETE CASCADE
        );

        CREATE INDEX IF NOT EXISTS idx_webhook_delivery_logs_webhook_created
            ON webhook_delivery_logs (webhook_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_webhook_delivery_logs_created
            ON webhook_delivery_logs (created_at DESC);

        CREATE TABLE IF NOT EXISTS inbound_webhooks (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            token_hash TEXT NOT NULL,
            token_prefix TEXT NOT NULL,
            signing_secret TEXT,
            action TEXT NOT NULL DEFAULT 'send_message',
            default_peer_id TEXT,
            default_room_id TEXT,
            default_cwd TEXT,
            default_session_strategy_json TEXT,
            default_model TEXT,
            allow_model_override INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            last_triggered_at INTEGER
        );",
    )
    .map_err(|e| FlockError::Storage(e.to_string()))?;

    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('webhooks_schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![WEBHOOKS_SCHEMA_VERSION],
    )
    .map_err(|e| FlockError::Storage(e.to_string()))?;

    Ok(())
}

fn map_outbound_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OutboundWebhook> {
    let events_json: String = row.get(4)?;
    let headers_json: String = row.get(6)?;
    let retry_policy_json: String = row.get(7)?;
    let events: Vec<WebhookEventKind> = decode_json(&events_json, WebhookConfigField::Events)?;
    let headers: BTreeMap<String, String> = decode_json(&headers_json, WebhookConfigField::Headers)?;
    let retry_policy: WebhookRetryPolicy =
        decode_json(&retry_policy_json, WebhookConfigField::RetryPolicy)?;
    Ok(OutboundWebhook {
        id: row.get(0)?,
        name: row.get(1)?,
        url: row.get(2)?,
        enabled: row.get::<_, i64>(3)? != 0,
        events,
        signing_secret: row.get(5)?,
        headers,
        retry_policy: retry_policy.normalized(),
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn map_delivery_log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WebhookDeliveryLog> {
    let status_raw: String = row.get(3)?;
    let status = match status_raw.trim() {
        "pending" => WebhookDeliveryStatus::Pending,
        "delivered" => WebhookDeliveryStatus::Delivered,
        "failed" => WebhookDeliveryStatus::Failed,
        _ => return Err(decode_error(WebhookConfigField::DeliveryStatus)),
    };
    let http_status: Option<i64> = row.get(4)?;
    let duration_ms: i64 = row.get(5)?;
    let attempts: i64 = row.get(6)?;
    Ok(WebhookDeliveryLog {
        id: row.get(0)?,
        webhook_id: row.get(1)?,
        event: row.get(2)?,
        status,
        http_status: http_status.and_then(|v| u16::try_from(v).ok()),
        duration_ms: u64::try_from(duration_ms.max(0)).unwrap_or(0),
        attempts: u32::try_from(attempts.max(0)).unwrap_or(0),
        error_summary: row.get(7)?,
        created_at: row.get(8)?,
    })
}

fn map_inbound_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboundWebhook> {
    let action_raw: String = row.get(6)?;
    let action = match action_raw.trim() {
        "send_message" => InboundWebhookAction::SendMessage,
        "create_goal" => InboundWebhookAction::CreateGoal,
        _ => return Err(decode_error(WebhookConfigField::Action)),
    };
    let strategy_json: Option<String> = row.get(10)?;
    let default_session_strategy: Option<SessionStrategy> =
        strategy_json
            .map(|raw| decode_json(&raw, WebhookConfigField::DefaultSessionStrategy))
            .transpose()?;
    Ok(InboundWebhook {
        id: row.get(0)?,
        name: row.get(1)?,
        enabled: row.get::<_, i64>(2)? != 0,
        token_hash: row.get(3)?,
        token_prefix: row.get(4)?,
        signing_secret: row.get(5)?,
        action,
        default_peer_id: row.get(7)?,
        default_room_id: row.get(8)?,
        default_cwd: row.get(9)?,
        default_session_strategy,
        default_model: row.get(11)?,
        allow_model_override: row.get::<_, i64>(12)? != 0,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        last_triggered_at: row.get(15)?,
    })
}

impl FlockStore {
    pub fn list_outbound_webhooks(&self) -> Result<Vec<OutboundWebhook>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {OUTBOUND_COLUMNS} FROM outbound_webhooks ORDER BY created_at DESC, id ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], map_outbound_row)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn list_outbound_webhooks_tolerant(
        &self,
    ) -> Result<(Vec<OutboundWebhook>, Vec<WebhookConfigIssue>)> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {OUTBOUND_COLUMNS} FROM outbound_webhooks ORDER BY created_at DESC, id ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut hooks = Vec::new();
        let mut issues = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        {
            let id: String = row
                .get(0)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            match map_outbound_row(row) {
                Ok(hook) => hooks.push(hook),
                Err(error) => {
                    let Some(field) = decode_field(&error) else {
                        return Err(FlockError::Storage(error.to_string()));
                    };
                    issues.push(WebhookConfigIssue { id, field });
                }
            }
        }
        Ok((hooks, issues))
    }

    pub fn get_outbound_webhook(&self, id: &str) -> Result<Option<OutboundWebhook>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {OUTBOUND_COLUMNS} FROM outbound_webhooks WHERE id = ?1");
        conn.query_row(&sql, params![id], map_outbound_row)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn upsert_outbound_webhook(&self, hook: &OutboundWebhook) -> Result<()> {
        let events_json = serde_json::to_string(&hook.events)?;
        let headers_json = serde_json::to_string(&hook.headers)?;
        let retry_policy_json = serde_json::to_string(&hook.retry_policy.clone().normalized())?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO outbound_webhooks (
                id, name, url, enabled, events_json, signing_secret,
                headers_json, retry_policy_json, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                url = excluded.url,
                enabled = excluded.enabled,
                events_json = excluded.events_json,
                signing_secret = excluded.signing_secret,
                headers_json = excluded.headers_json,
                retry_policy_json = excluded.retry_policy_json,
                updated_at = excluded.updated_at",
            params![
                hook.id,
                hook.name,
                hook.url,
                i64::from(hook.enabled),
                events_json,
                hook.signing_secret,
                headers_json,
                retry_policy_json,
                hook.created_at,
                hook.updated_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_outbound_webhook(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn
            .execute("DELETE FROM outbound_webhooks WHERE id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(affected > 0)
    }

    pub fn insert_webhook_delivery_log(&self, log: &WebhookDeliveryLog) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let http_status = log.http_status.map(i64::from);
        let duration_ms = i64::try_from(log.duration_ms).unwrap_or(i64::MAX);
        let attempts = i64::from(log.attempts);
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO webhook_delivery_logs (
                id, webhook_id, event, status, http_status,
                duration_ms, attempts, error_summary, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                log.id,
                log.webhook_id,
                log.event,
                log.status.as_str(),
                http_status,
                duration_ms,
                attempts,
                log.error_summary,
                log.created_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        tx.execute(
            "DELETE FROM webhook_delivery_logs
             WHERE webhook_id = ?1
               AND id NOT IN (
                   SELECT id FROM webhook_delivery_logs
                   WHERE webhook_id = ?1
                   ORDER BY created_at DESC, rowid DESC
                   LIMIT ?2
               )",
            params![log.webhook_id, MAX_DELIVERY_LOGS_PER_WEBHOOK],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_webhook_delivery_logs(
        &self,
        webhook_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<WebhookDeliveryLog>> {
        let limit = limit.clamp(1, 500) as i64;
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(wid) = webhook_id {
            let sql = format!(
                "SELECT {DELIVERY_LOG_COLUMNS} FROM webhook_delivery_logs
                 WHERE webhook_id = ?1
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?2"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![wid, limit], map_delivery_log_row)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for row in rows {
                out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        } else {
            let sql = format!(
                "SELECT {DELIVERY_LOG_COLUMNS} FROM webhook_delivery_logs
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?1"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![limit], map_delivery_log_row)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for row in rows {
                out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        }
        Ok(out)
    }

    pub fn list_inbound_webhooks(&self) -> Result<Vec<InboundWebhook>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {INBOUND_COLUMNS} FROM inbound_webhooks ORDER BY created_at DESC, id ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], map_inbound_row)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get_inbound_webhook(&self, id: &str) -> Result<Option<InboundWebhook>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {INBOUND_COLUMNS} FROM inbound_webhooks WHERE id = ?1");
        conn.query_row(&sql, params![id], map_inbound_row)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn upsert_inbound_webhook(&self, hook: &InboundWebhook) -> Result<()> {
        let strategy_json = hook
            .default_session_strategy
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO inbound_webhooks (
                id, name, enabled, token_hash, token_prefix, signing_secret,
                action, default_peer_id, default_room_id, default_cwd,
                default_session_strategy_json, default_model, allow_model_override,
                created_at, updated_at, last_triggered_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                enabled = excluded.enabled,
                token_hash = excluded.token_hash,
                token_prefix = excluded.token_prefix,
                signing_secret = excluded.signing_secret,
                action = excluded.action,
                default_peer_id = excluded.default_peer_id,
                default_room_id = excluded.default_room_id,
                default_cwd = excluded.default_cwd,
                default_session_strategy_json = excluded.default_session_strategy_json,
                default_model = excluded.default_model,
                allow_model_override = excluded.allow_model_override,
                updated_at = excluded.updated_at,
                last_triggered_at = excluded.last_triggered_at",
            params![
                hook.id,
                hook.name,
                i64::from(hook.enabled),
                hook.token_hash,
                hook.token_prefix,
                hook.signing_secret,
                hook.action.as_str(),
                hook.default_peer_id,
                hook.default_room_id,
                hook.default_cwd,
                strategy_json,
                hook.default_model,
                i64::from(hook.allow_model_override),
                hook.created_at,
                hook.updated_at,
                hook.last_triggered_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn delete_inbound_webhook(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn
            .execute("DELETE FROM inbound_webhooks WHERE id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(affected > 0)
    }

    pub fn touch_inbound_webhook_triggered(&self, id: &str, triggered_at: i64) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE inbound_webhooks SET last_triggered_at = ?2, updated_at = ?2 WHERE id = ?1",
            params![id, triggered_at],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }
}
