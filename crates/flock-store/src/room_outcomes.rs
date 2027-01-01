//! A receipt confirms transport. Request outcomes also require a reply
//! for the current attempt and a receipt at its actual return destination.
use super::{AWAITING_DISPATCH_START, DISPATCH_RESULT_UNKNOWN, FlockStore, LOCAL_PULL_TAKEN};
use flock_core::{DeliveryStatus, FlockError, Result};
use rusqlite::{Connection, params_from_iter};
use std::collections::{HashMap, HashSet};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

/// Use the root row for a logical clock shared by its questions and replies.
/// SQL transitions include boot recovery, pause, retry, federation and direct
/// receipts. A timestamp or an ordering of states cannot fence those races.
pub(super) fn init_schema(conn: &Connection) -> Result<()> {
    FlockStore::ensure_column_exists(
        conn,
        "room_message_requests",
        "outcome_rev",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    FlockStore::ensure_column_exists(
        conn,
        "room_message_requests",
        "ambiguous_reply_at_attempt",
        "INTEGER",
    )?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_request_owner ON room_message_requests(room_id, request_id);
         CREATE TRIGGER IF NOT EXISTS room_outcome_publication AFTER INSERT ON room_message_requests
         BEGIN
             UPDATE room_message_requests SET outcome_rev=outcome_rev+1
             WHERE message_id=NEW.root_request_id AND room_id=NEW.room_id;
         END;
         CREATE TRIGGER IF NOT EXISTS room_outcome_correction AFTER UPDATE OF purpose ON room_message_requests
         WHEN OLD.purpose IS NOT NEW.purpose
         BEGIN
             UPDATE room_message_requests SET outcome_rev=outcome_rev+1
             WHERE message_id=NEW.root_request_id AND room_id=NEW.room_id;
         END;
         CREATE TRIGGER IF NOT EXISTS room_outcome_added_target AFTER INSERT ON deliveries
         BEGIN
             UPDATE room_message_requests SET outcome_rev=outcome_rev+1
             WHERE message_id=(SELECT root_request_id FROM room_message_requests
                               WHERE message_id=NEW.message_id AND room_id=NEW.room_id);
         END;
         CREATE TRIGGER IF NOT EXISTS room_outcome_transition
         AFTER UPDATE OF status, attempts, wait_reason, target_session, remote_wait_reason, remote_status ON deliveries
         WHEN OLD.status IS NOT NEW.status OR OLD.attempts IS NOT NEW.attempts
            OR OLD.wait_reason IS NOT NEW.wait_reason OR OLD.target_session IS NOT NEW.target_session
            OR OLD.remote_wait_reason IS NOT NEW.remote_wait_reason OR OLD.remote_status IS NOT NEW.remote_status
         BEGIN
             UPDATE room_message_requests SET outcome_rev=outcome_rev+1
             WHERE message_id=(SELECT root_request_id FROM room_message_requests
                               WHERE message_id=NEW.message_id AND room_id=NEW.room_id);
         END;
         CREATE TRIGGER IF NOT EXISTS room_outcome_stopped AFTER INSERT ON meta
         WHEN substr(NEW.key,1,13)='stop_request:'
         BEGIN
             UPDATE room_message_requests SET outcome_rev=outcome_rev+1
             WHERE message_id=(SELECT root_request_id FROM room_message_requests
                               WHERE message_id=substr(NEW.key,14));
         END;",
    )
    .map_err(storage)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestOutcome {
    pub status: &'static str,
    pub revision: u64,
}

#[derive(Default)]
struct Evidence {
    revision: u64,
    stopped: bool,
    answered: usize,
    failed: usize,
    pending: HashSet<String>,
    uncertain: bool,
    ready_reviews: HashSet<String>,
    open_reviews: HashSet<String>,
}

impl Evidence {
    fn outcome(self) -> RequestOutcome {
        let status = if self.stopped {
            "stopped"
        } else if self.uncertain {
            "unconfirmed"
        } else if !self.pending.is_empty() {
            if self.pending.is_subset(&self.ready_reviews)
                && self.pending.is_disjoint(&self.open_reviews)
            {
                "pending_summary"
            } else {
                "pending_answer"
            }
        } else if self.failed > 0 {
            if self.answered > 0 {
                "partial_success"
            } else {
                "failed"
            }
        } else {
            "delivered"
        };
        RequestOutcome {
            status,
            revision: self.revision,
        }
    }
}

// Only declared targets of this question and its Human supplements count.
// Direct reviews determine whether the coordinator has material to summarize.
// A review's own return is never a second result for its parent. Rank evidence
// per source delivery, even if a peer posts multiple answers. A receipt wins
// over an uncertain, pending, or failed return (in that order).
fn select_targets(count: usize) -> String {
    let ids = (7..count + 7)
        .map(|n| format!("?{n}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "WITH questions AS (
            SELECT r.request_id, r.message_id, r.root_request_id
            FROM room_message_requests r JOIN messages m ON m.id=r.message_id AND m.room_id=r.room_id
            WHERE r.room_id=?1 AND r.request_id IN ({ids})
              AND (r.message_id=r.request_id OR (m.from_peer='human' AND r.purpose='question'))
        ), scope AS (
            SELECT request_id AS owner, message_id, 0 AS review FROM questions
            UNION ALL
            SELECT q.request_id, child.message_id, 1 FROM questions q
            JOIN room_message_requests child ON child.source_message_id=q.message_id
              AND child.room_id=?1 AND child.root_request_id=q.root_request_id
              AND child.message_id=child.request_id AND child.return_message_id=q.message_id
            JOIN deliveries parent ON parent.message_id=q.message_id AND parent.room_id=?1
              AND parent.id=child.parent_turn_id AND parent.target_peer=child.return_peer
              AND parent.target_session=child.return_session
            WHERE NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || child.message_id)
        )
        SELECT s.owner, root.outcome_rev,
          EXISTS(SELECT 1 FROM meta WHERE key='stop_request:' || s.owner), s.review,
          d.status, d.wait_reason, d.remote_wait_reason,
          (
            SELECT MAX(CASE
                WHEN back.status=?2 THEN 4
                WHEN back.status IN (?3,?4) THEN 1
                WHEN back.wait_reason IN (?5,?6) OR back.remote_wait_reason=?5 THEN 3
                ELSE 2 END)
            FROM room_returns rr
            JOIN room_message_requests a ON a.message_id=rr.message_id
            JOIN messages m ON m.id=a.message_id AND m.room_id=?1
              AND m.reply_to=q.message_id AND m.channel_id=question.channel_id
              AND m.from_peer=d.target_peer AND length(trim(m.from_session))>0
            JOIN deliveries back ON back.message_id=a.message_id AND back.room_id=?1
              AND back.target_peer=q.return_peer
              AND (q.return_peer='human' OR back.target_session=q.return_session)
            WHERE a.source_message_id=q.message_id AND a.room_id=?1
              AND a.root_request_id=q.root_request_id
              AND ((a.purpose IN ('answer','final') AND a.turn_id=d.id AND a.request_id=q.request_id)
                OR (a.purpose='handoff' AND a.parent_turn_id=d.id))
              AND rr.source_delivery_id=d.id AND rr.source_attempt=d.attempts
              AND rr.return_peer=q.return_peer AND rr.return_session IS q.return_session
              AND m.from_session=d.target_session
          ), CASE WHEN s.review THEN q.parent_turn_id ELSE d.id END,
          d.attempts > 1 AND EXISTS(
              SELECT 1 FROM room_message_requests a
              WHERE a.room_id=?1 AND a.source_message_id=q.message_id AND a.turn_id=d.id
                AND a.ambiguous_reply_at_attempt=d.attempts AND a.purpose='message'
          )
        FROM scope s
        JOIN room_message_requests q ON q.message_id=s.message_id AND q.room_id=?1
        JOIN messages question ON question.id=s.message_id AND question.room_id=?1
        JOIN room_message_requests root ON root.message_id=q.root_request_id AND root.room_id=?1
        JOIN deliveries d ON d.message_id=s.message_id AND d.room_id=?1 AND d.target_peer<>'human'
        WHERE NOT EXISTS (SELECT 1 FROM room_returns mixed WHERE mixed.message_id=s.message_id
            AND mixed.return_peer=d.target_peer AND mixed.return_session=d.target_session)"
    )
}

impl FlockStore {
    /// Batch by the request IDs actually referenced on this page, including
    /// roots of child messages. Unattributed history has no synthetic outcome.
    pub fn room_request_outcomes(
        &self,
        room_id: &str,
        request_ids: &[&str],
    ) -> Result<HashMap<String, RequestOutcome>> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage)?;
        let delivered = serde_json::to_string(&DeliveryStatus::Delivered)?;
        let failed = serde_json::to_string(&DeliveryStatus::Failed)?;
        let cancelled = serde_json::to_string(&DeliveryStatus::Cancelled)?;
        let unique: HashSet<_> = request_ids.iter().copied().collect();
        let ids: Vec<_> = unique.into_iter().collect();
        let mut evidence: HashMap<String, Evidence> = HashMap::new();
        for chunk in ids.chunks(400) {
            let mut stmt = tx.prepare(&select_targets(chunk.len())).map_err(storage)?;
            let args = [
                room_id,
                &delivered,
                &failed,
                &cancelled,
                DISPATCH_RESULT_UNKNOWN,
                LOCAL_PULL_TAKEN,
            ]
            .into_iter()
            .chain(chunk.iter().copied());
            let mut rows = stmt.query(params_from_iter(args)).map_err(storage)?;
            while let Some(row) = rows.next().map_err(storage)? {
                let id: String = row.get(0).map_err(storage)?;
                let item = evidence.entry(id).or_default();
                item.revision = row.get(1).map_err(storage)?;
                item.stopped = row.get(2).map_err(storage)?;
                let review: bool = row.get(3).map_err(storage)?;
                let status: DeliveryStatus =
                    serde_json::from_str(&row.get::<_, String>(4).map_err(storage)?)?;
                let wait: Option<String> = row.get(5).map_err(storage)?;
                let remote: Option<String> = row.get(6).map_err(storage)?;
                let back: Option<u8> = row.get(7).map_err(storage)?;
                let turn: String = row.get(8).map_err(storage)?;
                let ambiguous_return: bool = row.get(9).map_err(storage)?;
                let started = !status.is_pending()
                    && status != DeliveryStatus::Cancelled
                    && wait.as_deref() != Some(AWAITING_DISPATCH_START);
                let uncertain = ambiguous_return
                    || back == Some(3)
                    || matches!(
                        wait.as_deref(),
                        Some(DISPATCH_RESULT_UNKNOWN | LOCAL_PULL_TAKEN)
                    )
                    || remote.as_deref() == Some(DISPATCH_RESULT_UNKNOWN);
                if review {
                    // A posted review is ready to summarize even while the
                    // return RPC is running. Only its ACK closes the child.
                    if started && matches!(back, Some(2 | 4)) {
                        item.ready_reviews.insert(turn);
                    } else if !matches!(status, DeliveryStatus::Failed | DeliveryStatus::Cancelled)
                    {
                        item.open_reviews.insert(turn);
                    }
                } else if started && back == Some(4) {
                    item.answered += 1;
                } else if matches!(status, DeliveryStatus::Failed | DeliveryStatus::Cancelled)
                    || (started && back == Some(1))
                {
                    item.failed += 1;
                } else {
                    item.pending.insert(turn);
                    item.uncertain |= uncertain;
                }
            }
        }
        tx.commit().map_err(storage)?;
        Ok(evidence
            .into_iter()
            .filter(|(_, item)| item.answered + item.failed > 0 || !item.pending.is_empty())
            .map(|(id, item)| (id, item.outcome()))
            .collect())
    }
}
