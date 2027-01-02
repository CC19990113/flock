use crate::{
    AWAITING_DISPATCH_START, DELIVERY_COLUMNS, FlockStore, MESSAGE_COLUMNS, room_requests,
    row_to_delivery, row_to_message,
};
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, MAIN_CHANNEL_ID, Result,
    SessionStrategy, now_unix_ms,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

/// A reply is evidence for the direct parent only. The v1 wire format
/// cannot distinguish retries of a turn or an unstarted reservation.
fn reply_route_on(conn: &Connection, msg: &ChatMessage) -> Result<Option<DeliveryRecord>> {
    let Some(parent) = msg.reply_to.as_deref() else {
        return Ok(None);
    };
    let Some(session) = msg.from_session.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    if FlockStore::message_channel_on(conn, &msg.room_id, parent)?.as_deref()
        != Some(MAIN_CHANNEL_ID)
    {
        return Ok(None);
    }
    let Some(route) = room_requests::source_turn(conn, msg, parent)? else {
        return Ok(None);
    };
    if route.attempts == 0
        || route.wait_reason.as_deref() == Some(AWAITING_DISPATCH_START)
        || !matches!(
            route.status,
            DeliveryStatus::Dispatched | DeliveryStatus::RemoteWaiting | DeliveryStatus::Delivered
        )
        || matches!(&route.session_strategy,
            SessionStrategy::Existing { session_id, fallback_to_new: false } if session_id != session)
    {
        return Ok(None);
    }
    Ok(Some(route))
}

fn acknowledge_on(
    conn: &Connection,
    route: &DeliveryRecord,
    msg: &ChatMessage,
    human_receipt: bool,
) -> Result<Option<DeliveryRecord>> {
    if route.attempts != 1 {
        return Ok(None);
    }
    if route.status.is_terminal() {
        if !human_receipt
            || route.status != DeliveryStatus::Delivered
            || route.target_session.is_some()
        {
            return Ok(None);
        }
        // A legacy dispatch ACK may omit both the delivery id and the native
        // session. Only a confirmed return can fill in that missing session.
        let sql = format!(
            "UPDATE deliveries SET target_session=?2, updated_at=MAX(updated_at+1, ?3)
             WHERE id=?1 AND status=?4 AND attempts=1 AND updated_at=?5 AND target_session IS NULL
             RETURNING {DELIVERY_COLUMNS}"
        );
        return conn
            .query_row(
                &sql,
                params![
                    route.id,
                    msg.from_session,
                    now_unix_ms(),
                    serde_json::to_string(&DeliveryStatus::Delivered)?,
                    route.updated_at
                ],
                row_to_delivery,
            )
            .map(Some)
            .map_err(storage);
    }
    // A reply may beat the dispatch RPC. Do not invent a remote delivery id.
    // The RPC's later compare-and-set must observe this terminal state.
    let sql = format!(
        "UPDATE deliveries SET status=?2, remote_status=?2, delivered_at=?3,
            target_session=COALESCE(target_session, ?4), wait_reason=NULL,
            last_error=NULL, remote_wait_reason=NULL, updated_at=MAX(updated_at+1, ?3)
         WHERE id=?1 AND status=?5 AND attempts=?6 AND updated_at=?7
         RETURNING {DELIVERY_COLUMNS}"
    );
    conn.query_row(
        &sql,
        params![
            route.id,
            serde_json::to_string(&DeliveryStatus::Delivered)?,
            now_unix_ms(),
            msg.from_session,
            serde_json::to_string(&route.status)?,
            route.attempts,
            route.updated_at,
        ],
        row_to_delivery,
    )
    .map(Some)
    .map_err(storage)
}

impl FlockStore {
    /// A mapping must never become visible before its reply and receipts.
    /// Only an authenticated, linked room can prove a local return route.
    pub fn publish_federated_reply(
        &self,
        msg: &ChatMessage,
        link: Option<(&str, &str)>,
        authenticated_return: bool,
        progress: bool,
        human_receipt: Option<DeliveryRecord>,
    ) -> Result<Vec<DeliveryRecord>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let route = if authenticated_return && !progress {
            reply_route_on(&tx, msg)?
        } else {
            None
        };
        let origin = route.as_ref().filter(|d| d.attempts == 1);
        let mut changed = Vec::new();
        if origin.is_some()
            && let Some(receipt) = human_receipt
        {
            if receipt.target_peer != "human"
                || receipt.room_id != msg.room_id
                || receipt.message_id != msg.id
                || receipt.from_peer != msg.from_peer
                || receipt.status != DeliveryStatus::Delivered
            {
                return Err(FlockError::InvalidRequest(
                    "invalid federation return receipt".into(),
                ));
            }
            changed.push(receipt);
        }
        // Unproven, pre-start replies remain ordinary text on future replays.
        let purpose = if progress {
            Some("progress")
        } else if origin.is_none() {
            Some("message")
        } else {
            None
        };
        Self::publish_federated_rows_on(&tx, Some(msg), link, &changed, None, purpose)?;
        if let Some(route) = origin {
            // A v1 receipt can arrive before its dispatch RPC, or after an
            // ACK which omitted the native session. Record the authenticated
            // attempt here. A link or a transport ACK alone proves no return.
            if !changed.is_empty() {
                tx.execute(
                    "INSERT INTO room_returns(message_id,source_delivery_id,source_attempt,return_peer,return_session)
                     SELECT message_id,turn_id,?3,return_peer,return_session
                       FROM room_message_requests WHERE message_id=?1 AND room_id=?2
                        AND turn_id=?4 AND return_peer='human' AND purpose='answer'",
                    params![msg.id, msg.room_id, route.attempts, route.id],
                )
                .map_err(storage)?;
            }
            if let Some(updated) = acknowledge_on(&tx, route, msg, !changed.is_empty())? {
                changed.push(updated);
            }
        } else if let Some(route) = route {
            // The sender and parent match, but v1 supplies no attempt ID.
            // Remember when this text arrived, never credit it to that attempt.
            tx.execute(
                "UPDATE room_message_requests SET ambiguous_reply_at_attempt=?1
                 WHERE message_id=?2 AND room_id=?3 AND turn_id=?4 AND purpose='message'",
                params![route.attempts, msg.id, msg.room_id, route.id],
            )
            .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        Ok(changed)
    }

    /// Repair old, partially committed replies using only the stored sender,
    /// parent and session. A retry's payload cannot choose a different turn.
    pub fn reconcile_federated_reply(
        &self,
        room: &str,
        local_id: &str,
        sender: &str,
    ) -> Result<Option<DeliveryRecord>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE room_id=?1 AND id=?2
             AND from_peer=?3 AND channel_id=?4 AND EXISTS (
                SELECT 1 FROM room_message_requests
                WHERE room_id=?1 AND message_id=?2 AND purpose IN ('answer','final')
                AND source_message_id=messages.reply_to AND turn_id IS NOT NULL)"
        );
        let Some(msg) = tx
            .query_row(
                &sql,
                params![room, local_id, sender, MAIN_CHANNEL_ID],
                row_to_message,
            )
            .optional()
            .map_err(storage)?
        else {
            return Ok(None);
        };
        let Some(route) = reply_route_on(&tx, &msg)? else {
            return Ok(None);
        };
        let updated = acknowledge_on(&tx, &route, &msg, false)?;
        tx.commit().map_err(storage)?;
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn federation_receipt_failure_rolls_back_the_entire_reply() {
        let db = FlockStore::open_in_memory().unwrap();
        db.ensure_room(Some("r"), None).unwrap();
        let parent: ChatMessage = serde_json::from_value(json!({
            "id":"question","room_id":"r","from_peer":"human","content":"ask","created_at":1,
            "hop_count":0, "attachments":[]
        }))
        .unwrap();
        let route: DeliveryRecord = serde_json::from_value(json!({
            "id":"route","room_id":"r","message_id":"question","from_peer":"human",
            "target_peer":"a:dsh","target_session":"D2","attempts":1,"status":"remote_waiting",
            "remote_delivery_id":"remote-route","created_at":1,"updated_at":1
        }))
        .unwrap();
        db.publish_federated_message(Some(&parent), None, &[route.clone()], None)
            .unwrap();
        let reply = ChatMessage {
            id: "reply".into(),
            content: "answer".into(),
            from_peer: "a:dsh".into(),
            from_session: Some("D2".into()),
            reply_to: Some(parent.id.clone()),
            ..parent
        };
        let back: DeliveryRecord = serde_json::from_value(json!({
            "id":"back","room_id":"r","message_id":"reply","from_peer":"a:dsh",
            "target_peer":"human","attempts":1,"status":"delivered","created_at":1,"updated_at":1
        }))
        .unwrap();
        db.lock_conn()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_reply_ack BEFORE UPDATE OF status ON deliveries
             WHEN OLD.id='route' BEGIN SELECT RAISE(ABORT, 'injected reply ack error'); END;",
            )
            .unwrap();
        let publish = || {
            db.publish_federated_reply(
                &reply,
                Some(("a", "remote-reply")),
                true,
                false,
                Some(back.clone()),
            )
        };
        let err = publish().unwrap_err().to_string();
        assert!(err.contains("injected reply ack error"), "{err}");
        assert!(db.get_message("reply").unwrap().is_none());
        assert!(db.room_request("r", "reply").unwrap().is_none());
        assert!(
            db.federation_local_message_id("a", "remote-reply", "r")
                .unwrap()
                .is_none()
        );
        assert!(db.get_delivery("back").unwrap().is_none());
        assert_eq!(db.get_delivery("route").unwrap(), Some(route));
        db.lock_conn()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_reply_ack")
            .unwrap();
        let changed = publish().unwrap();
        assert_eq!(changed.len(), 2);
        assert_eq!(changed[0], back);
        assert_eq!(changed[1].status, DeliveryStatus::Delivered);
        assert_eq!(
            changed[1].remote_delivery_id.as_deref(),
            Some("remote-route")
        );
    }
}
