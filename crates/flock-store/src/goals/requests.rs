//! A room DAG may only attach to an explicit, live Human request. Goal events
//! hold the durable association, even once the creation event falls off a page.
use super::*;
use flock_core::ChatMessage;

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

pub(super) fn check_request_on(conn: &Connection, room: &str, id: &str) -> Result<()> {
    let valid: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM room_message_requests r JOIN messages m ON m.id=r.message_id
         WHERE r.room_id=?1 AND m.room_id=?1 AND r.message_id=?2 AND r.request_id=?2
           AND r.return_message_id=?2 AND r.return_peer='human' AND m.from_peer='human'
           AND m.channel_id=r.return_channel_id AND NOT EXISTS (
               SELECT 1 FROM meta WHERE key='stop_request:' || r.message_id))",
        params![room, id], |row| row.get(0),
    ).map_err(storage)?;
    if !valid {
        return Err(FlockError::InvalidRequest(
            "request_id must identify a live Human request in this room".into(),
        ));
    }
    Ok(())
}

pub(super) fn check_replay_on(conn: &Connection, goal_id: &str, hash: &str) -> Result<()> {
    let same: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_events
         WHERE goal_id=?1 AND kind='request_fingerprint' AND detail=?2)",
            params![goal_id, hash],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if !same {
        return Err(FlockError::Conflict(
            "this request already has a different Goal creation payload".into(),
        ));
    }
    Ok(())
}

pub(super) fn ensure_request_active_on(conn: &Connection, goal_id: &str) -> Result<()> {
    let stopped: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM goal_events e JOIN meta m ON m.key='stop_request:' || e.detail
         WHERE e.goal_id=?1 AND e.kind='request_linked')",
        params![goal_id], |row| row.get(0),
    ).map_err(storage)?;
    if stopped {
        return Err(FlockError::InvalidRequest("room request stopped".into()));
    }
    Ok(())
}

fn request_on(conn: &Connection, goal: &Goal) -> Result<Option<String>> {
    // A #71-only database may contain a free-form link without any live
    // request. Keep those announcements unthreaded on the original main.
    conn.query_row(
        "SELECT r.message_id FROM goal_events e JOIN room_message_requests r
           ON r.message_id=e.detail AND r.room_id=?1 AND r.request_id=r.message_id
         WHERE e.goal_id=?2 AND e.kind='request_linked' AND r.return_peer='human'",
        params![goal.room_id, goal.id],
        |row| row.get(0),
    )
    .optional()
    .map_err(storage)
}

fn insert_on(conn: &Connection, msg: &ChatMessage, purpose: &str) -> Result<()> {
    FlockStore::insert_message_on(conn, msg)?;
    if let Some(parent) = msg.reply_to.as_deref() {
        // A formal status is a system event. Do not invent a worker delivery
        // or use an ordinary member's chat as evidence of completion.
        let count = conn
            .execute(
                "INSERT INTO room_message_requests (
              message_id,room_id,request_id,root_request_id,source_message_id,parent_turn_id,
              return_channel_id,return_message_id,return_peer,return_session,depth,
              round_id,round_authority_epoch,purpose
             ) SELECT ?1,room_id,request_id,root_request_id,message_id,turn_id,
              return_channel_id,return_message_id,return_peer,return_session,depth+1,
              round_id,round_authority_epoch,?4
             FROM room_message_requests WHERE message_id=?2 AND room_id=?3",
                params![msg.id, parent, msg.room_id, purpose],
            )
            .map_err(storage)?;
        if count != 1 {
            return Err(FlockError::Storage("Goal request disappeared".into()));
        }
        conn.execute(
            "INSERT OR IGNORE INTO meta(key,value)
             SELECT ?1,value FROM meta WHERE key=?2",
            params![
                crate::stop_request_key(&msg.id),
                crate::stop_request_key(parent)
            ],
        )
        .map_err(storage)?;
    }
    Ok(())
}

/// Persist the accepted summaries together with the transition to completed.
/// A lost HTTP/WS response or process exit cannot leave only a green badge.
pub(super) fn publish_completion_on(
    conn: &Connection,
    goal: &Goal,
    tasks: &[GoalTask],
    now: i64,
) -> Result<()> {
    let Some(request) = request_on(conn, goal)? else {
        return Ok(());
    };
    let mut content = format!("[flock-goal:completed] {} ({})", goal.title, goal.id);
    for task in tasks {
        let summary = task.summary.as_deref().unwrap_or("Done");
        content.push_str(&format!(
            "\n[{}] @{} #{}: {}",
            task.key, task.assignee_peer, task.attempt, summary
        ));
    }
    insert_on(
        conn,
        &ChatMessage {
            id: format!("msg-goal-completed-{}", goal.id),
            room_id: goal.room_id.clone(),
            from_peer: "flock-goal".into(),
            from_session: None,
            content,
            reply_to: Some(request),
            hop_count: 0,
            attachments: vec![],
            created_at: now,
            token_usage: None,
        },
        "final",
    )
}

impl FlockStore {
    /// Bind a discovered CLI session once, within the adapter dispatch that
    /// emitted its first frame. Other turns in the room cannot replace it.
    pub fn bind_inbound_goal_session(
        &self,
        task_id: &str,
        room_id: &str,
        peer_id: &str,
        session_id: &str,
    ) -> Result<()> {
        self.lock_conn()?
            .execute(
                "UPDATE federation_inbound_tasks SET worker_session_id = ?4
             WHERE task_id = ?1 AND local_room_id = ?2 AND remote_peer_id = ?3
               AND (worker_session_id IS NULL OR TRIM(worker_session_id) IN ('', '__new__')
                    OR TRIM(worker_session_id) GLOB '__new__:*')",
                params![task_id, room_id, peer_id, session_id],
            )
            .map_err(storage)?;
        Ok(())
    }

    pub fn inbound_goal_dispatch_output(
        &self,
        inbound: &flock_core::FederationInboundTask,
        message_id: &str,
    ) -> Result<Option<String>> {
        self.lock_conn()?
            .query_row(
                "SELECT m.content FROM messages m
             JOIN messages d ON d.room_id=m.room_id AND d.channel_id=m.channel_id
                AND m.reply_to=d.id
             JOIN federation_inbound_tasks t ON t.local_room_id=m.room_id
             WHERE t.task_id=?1 AND m.room_id=?2 AND d.id=?3 AND d.from_peer='flock-goal'
                AND m.from_peer=t.remote_peer_id AND m.from_session=t.worker_session_id
             ORDER BY m.created_at DESC, m.rowid DESC LIMIT 1",
                params![inbound.task_id, inbound.local_room_id, message_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)
    }

    /// A CLI fallback can be reviewed only against the exact dispatched
    /// message and session. Never copy unrelated recent room chatter.
    pub fn goal_dispatch_output(&self, task: &GoalTask) -> Result<Option<String>> {
        let Some(parent) = task.dispatch_message_id.as_deref() else {
            return Ok(None);
        };
        self.lock_conn()?
            .query_row(
                "SELECT m.content FROM messages m
             JOIN messages d ON d.room_id=m.room_id AND d.channel_id=m.channel_id
                AND m.reply_to=d.id
             JOIN goals g ON g.room_id=m.room_id
             JOIN goal_tasks t ON t.goal_id=g.id AND t.dispatch_message_id=d.id
             WHERE t.id=?1 AND t.attempt=?2 AND d.id=?3 AND m.from_peer=t.assignee_peer
               AND (t.worker_session_id IS NULL OR m.from_session=t.worker_session_id)
             ORDER BY m.created_at DESC, m.rowid DESC LIMIT 1",
                params![task.id, task.attempt, parent],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)
    }

    pub fn is_request_goal(&self, goal_id: &str) -> Result<bool> {
        self.lock_conn()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_events WHERE goal_id=?1 AND kind='request_linked')",
            params![goal_id], |row| row.get(0),
        ).map_err(storage)
    }

    pub fn goal_completion_message(&self, goal: &Goal) -> Result<Option<ChatMessage>> {
        Ok(self
            .get_message(&format!("msg-goal-completed-{}", goal.id))?
            .filter(|m| m.room_id == goal.room_id && m.from_peer == "flock-goal"))
    }

    pub fn insert_goal_message(&self, goal: &Goal, msg: ChatMessage) -> Result<ChatMessage> {
        self.write_goal_message(goal, msg, false)?
            .ok_or_else(|| FlockError::Storage("missing Goal message".into()))
    }

    pub fn insert_goal_cancel_notice(
        &self,
        goal: &Goal,
        msg: ChatMessage,
    ) -> Result<Option<ChatMessage>> {
        self.write_goal_message(goal, msg, true)
    }

    fn write_goal_message(
        &self,
        goal: &Goal,
        mut msg: ChatMessage,
        cancellation: bool,
    ) -> Result<Option<ChatMessage>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if msg.room_id != goal.room_id
            || msg.from_peer != "flock-goal"
            || load_goal_conn(&tx, &goal.id)?.is_none_or(|g| g.room_id != goal.room_id)
        {
            return Err(FlockError::InvalidRequest("Goal room mismatch".into()));
        }
        msg.reply_to = request_on(&tx, goal)?;
        if cancellation {
            if msg.reply_to.is_none() || goal.status != GoalStatus::Cancelled {
                return Err(FlockError::InvalidRequest(
                    "expected a cancelled request Goal".into(),
                ));
            }
            msg.id = format!("msg-goal-cancelled-{}", goal.id);
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id=?1 AND room_id=?2 AND reply_to=?3)",
                params![msg.id, goal.room_id, msg.reply_to], |r| r.get(0),
            ).map_err(storage)?;
            if exists {
                return Ok(None);
            }
        }
        insert_on(&tx, &msg, "system")?;
        tx.commit().map_err(storage)?;
        Ok(Some(msg))
    }

    /// A recovery sweep may release an unconfirmed lock. It cannot turn the
    /// corresponding cancellation into a confirmed exit on repeated requests.
    pub fn cancelled_worker_unconfirmed(&self, task_id: &str) -> Result<bool> {
        self.lock_conn()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM goal_events e
             JOIN goal_tasks t ON t.id=e.task_id AND t.goal_id=e.goal_id
             WHERE t.id=?1 AND t.status='cancelled'
               AND e.kind IN ('shutdown_pending','shutdown_unconfirmed')
               AND e.rowid > (SELECT MAX(c.rowid) FROM goal_events c
                              WHERE c.goal_id=e.goal_id AND c.kind='cancelled'))",
                params![task_id],
                |row| row.get(0),
            )
            .map_err(storage)
    }
}
