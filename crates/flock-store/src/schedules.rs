use crate::FlockStore;
use flock_core::{
    CreateScheduleRequest, FlockError, Result, ScheduleRunRecord, ScheduleRunStatus, ScheduledTask,
    UpdateScheduleRequest,
};
use rusqlite::params;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior};
use serde::de::DeserializeOwned;
use uuid::Uuid;

const SCHEDULE_COLUMNS: &str = "id, name, enabled, trigger_json, prompt, targets_json, room_mode, room_id, default_cwd, next_run_at, last_run_at, last_run_status, last_room_id, last_message_id, last_error, run_count, created_at, updated_at";

pub(crate) fn init_schedules_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_tasks (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            trigger_json TEXT NOT NULL,
            prompt TEXT NOT NULL,
            targets_json TEXT NOT NULL,
            room_mode TEXT NOT NULL,
            room_id TEXT,
            default_cwd TEXT,
            next_run_at INTEGER,
            last_run_at INTEGER,
            last_run_status TEXT,
            last_room_id TEXT,
            last_message_id TEXT,
            last_error TEXT,
            run_count INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_enabled_next
            ON scheduled_tasks (enabled, next_run_at);
        CREATE TABLE IF NOT EXISTS schedule_runs (
            id TEXT PRIMARY KEY,
            schedule_id TEXT NOT NULL,
            triggered_at INTEGER NOT NULL,
            manual INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL,
            room_id TEXT,
            message_id TEXT,
            target_count INTEGER NOT NULL,
            dispatched_count INTEGER NOT NULL,
            delivery_ids_json TEXT NOT NULL DEFAULT '[]',
            error TEXT,
            FOREIGN KEY (schedule_id) REFERENCES scheduled_tasks(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_schedule_runs_schedule_triggered
            ON schedule_runs (schedule_id, triggered_at DESC);",
    )
    .map_err(storage_error)
}

fn storage_error(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

fn decode_error(index: usize, error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(error))
}

fn json_column<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    serde_json::from_str(&row.get::<_, String>(index)?).map_err(|e| decode_error(index, e))
}

// Keep room modes and statuses as plain snake_case text using the wire enum names.
fn enum_text(value: impl serde::Serialize) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(text) => Ok(text),
        _ => Err(FlockError::Internal(
            "expected a schedule enum string".into(),
        )),
    }
}

fn enum_column<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let text: Option<String> = row.get(index)?;
    serde_json::from_value(text.into()).map_err(|e| decode_error(index, e))
}

fn row_to_schedule(row: &Row<'_>) -> rusqlite::Result<ScheduledTask> {
    Ok(ScheduledTask {
        id: row.get(0)?,
        name: row.get(1)?,
        enabled: row.get(2)?,
        trigger: json_column(row, 3)?,
        prompt: row.get(4)?,
        targets: json_column(row, 5)?,
        room_mode: enum_column(row, 6)?,
        room_id: row.get(7)?,
        default_cwd: row.get(8)?,
        next_run_at: row.get(9)?,
        last_run_at: row.get(10)?,
        last_run_status: enum_column(row, 11)?,
        last_room_id: row.get(12)?,
        last_message_id: row.get(13)?,
        last_error: row.get(14)?,
        run_count: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
}

fn normalized(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

// A caller may request all rows with usize::MAX, which exceeds SQLite INTEGER on 64-bit.
fn sqlite_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn get_schedule_conn(conn: &Connection, id: &str) -> Result<Option<ScheduledTask>> {
    let sql = format!("SELECT {SCHEDULE_COLUMNS} FROM scheduled_tasks WHERE id = ?1");
    conn.query_row(&sql, params![id], row_to_schedule)
        .optional()
        .map_err(storage_error)
}

fn require_schedule(conn: &Connection, id: &str) -> Result<ScheduledTask> {
    get_schedule_conn(conn, id)?.ok_or_else(|| FlockError::NotFound(format!("schedule {id}")))
}

fn updated_value<'a>(
    clear: bool,
    value: Option<&'a str>,
    current: Option<&'a str>,
) -> Option<&'a str> {
    if clear {
        None
    } else if value.is_some() {
        normalized(value)
    } else {
        current
    }
}

impl FlockStore {
    pub fn create_schedule(
        &self,
        req: &CreateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduledTask> {
        req.validate()?;
        let next_run_at = if req.enabled {
            req.trigger.initial_next_run_at(now_ms)?
        } else {
            None
        };
        let sql = format!(
            "INSERT INTO scheduled_tasks
             (id, name, enabled, trigger_json, prompt, targets_json, room_mode, room_id,
              default_cwd, next_run_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
             RETURNING {SCHEDULE_COLUMNS}"
        );
        self.lock_conn()?
            .query_row(
                &sql,
                params![
                    format!("sched-{}", Uuid::new_v4()),
                    req.name.trim(),
                    req.enabled,
                    serde_json::to_string(&req.trigger)?,
                    req.prompt.trim(),
                    serde_json::to_string(&req.targets)?,
                    enum_text(req.room_mode)?,
                    normalized(req.room_id.as_deref()),
                    normalized(req.default_cwd.as_deref()),
                    next_run_at,
                    now_ms,
                ],
                row_to_schedule,
            )
            .map_err(storage_error)
    }

    pub fn get_schedule(&self, id: &str) -> Result<Option<ScheduledTask>> {
        let conn = self.lock_conn()?;
        get_schedule_conn(&conn, id)
    }

    pub fn list_schedules(&self) -> Result<Vec<ScheduledTask>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {SCHEDULE_COLUMNS} FROM scheduled_tasks ORDER BY created_at DESC, id ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(storage_error)?;
        stmt.query_map([], row_to_schedule)
            .map_err(storage_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage_error)
    }

    pub fn update_schedule(
        &self,
        id: &str,
        req: &UpdateScheduleRequest,
        now_ms: i64,
    ) -> Result<ScheduledTask> {
        req.validate()?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let current = require_schedule(&tx, id)?;
        let enabled = req.enabled.unwrap_or(current.enabled);
        let trigger = req.trigger.as_ref().unwrap_or(&current.trigger);
        let next_run_at = if !enabled {
            None
        } else if *trigger != current.trigger || !current.enabled || current.next_run_at.is_none() {
            trigger.initial_next_run_at(now_ms)?
        } else {
            current.next_run_at
        };

        // Switching modes preserves the binding for a later switch back unless explicitly edited.
        let room_id = updated_value(
            req.clear_room_id,
            req.room_id.as_deref(),
            current.room_id.as_deref(),
        );
        let default_cwd = updated_value(
            req.clear_default_cwd,
            req.default_cwd.as_deref(),
            current.default_cwd.as_deref(),
        );
        let sql = format!(
            "UPDATE scheduled_tasks SET name = ?2, enabled = ?3, trigger_json = ?4,
                prompt = ?5, targets_json = ?6, room_mode = ?7, room_id = ?8,
                default_cwd = ?9, next_run_at = ?10, updated_at = ?11
             WHERE id = ?1 RETURNING {SCHEDULE_COLUMNS}"
        );
        let updated = tx
            .query_row(
                &sql,
                params![
                    id,
                    req.name.as_deref().unwrap_or(&current.name).trim(),
                    enabled,
                    serde_json::to_string(trigger)?,
                    req.prompt.as_deref().unwrap_or(&current.prompt).trim(),
                    serde_json::to_string(req.targets.as_ref().unwrap_or(&current.targets))?,
                    enum_text(req.room_mode.unwrap_or(current.room_mode))?,
                    room_id,
                    default_cwd,
                    next_run_at,
                    now_ms,
                ],
                row_to_schedule,
            )
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    pub fn list_due_schedules(&self, now_ms: i64, limit: usize) -> Result<Vec<ScheduledTask>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {SCHEDULE_COLUMNS} FROM scheduled_tasks
             WHERE enabled = 1 AND next_run_at IS NOT NULL AND next_run_at <= ?1
             ORDER BY next_run_at ASC, id ASC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(storage_error)?;
        stmt.query_map(params![now_ms, sqlite_limit(limit)], row_to_schedule)
            .map_err(storage_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage_error)
    }

    /// Records history and advances the task atomically. For a manual run of a disabled
    /// task, pass its existing next_run_at (None) and disable = false to keep it disabled.
    /// A blank run ID requests a new srun UUID; a supplied ID is preserved.
    pub fn record_schedule_run(
        &self,
        record: &ScheduleRunRecord,
        next_run_at: Option<i64>,
        room_id_update: Option<Option<&str>>,
        disable: bool,
        now_ms: i64,
    ) -> Result<(ScheduledTask, ScheduleRunRecord)> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let current = require_schedule(&tx, &record.schedule_id)?;
        let mut record = record.clone();
        if record.id.trim().is_empty() {
            record.id = format!("srun-{}", Uuid::new_v4());
        } else if !record.id.starts_with("srun-")
            || record.id == "srun-"
            || record.id.contains(char::is_whitespace)
        {
            return Err(FlockError::InvalidRequest("invalid schedule run id".into()));
        }
        let status = enum_text(record.status)?;
        tx.execute(
            "INSERT INTO schedule_runs
             (id, schedule_id, triggered_at, manual, status, room_id, message_id,
              target_count, dispatched_count, delivery_ids_json, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                record.id,
                record.schedule_id,
                record.triggered_at,
                record.manual,
                status,
                record.room_id,
                record.message_id,
                record.target_count,
                record.dispatched_count,
                serde_json::to_string(&record.delivery_ids)?,
                record.error,
            ],
        )
        .map_err(storage_error)?;

        let sql = format!(
            "UPDATE scheduled_tasks SET last_run_at = ?2, last_run_status = ?3,
                last_room_id = COALESCE(?4, last_room_id),
                last_message_id = COALESCE(?5, last_message_id), last_error = ?6,
                run_count = run_count + ?7, next_run_at = ?8, enabled = ?9,
                room_id = ?10, updated_at = ?11
             WHERE id = ?1 RETURNING {SCHEDULE_COLUMNS}"
        );
        let updated = tx
            .query_row(
                &sql,
                params![
                    record.schedule_id,
                    record.triggered_at,
                    status,
                    record.room_id,
                    record.message_id,
                    record.error,
                    i64::from(record.status != ScheduleRunStatus::SkippedPaused),
                    if disable { None } else { next_run_at },
                    current.enabled && !disable,
                    room_id_update
                        .map(normalized)
                        .unwrap_or(current.room_id.as_deref()),
                    now_ms,
                ],
                row_to_schedule,
            )
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok((updated, record))
    }

    pub fn list_schedule_runs(
        &self,
        schedule_id: &str,
        limit: usize,
    ) -> Result<Vec<ScheduleRunRecord>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, schedule_id, triggered_at, manual, status, room_id, message_id,
                    target_count, dispatched_count, delivery_ids_json, error
             FROM schedule_runs WHERE schedule_id = ?1
             ORDER BY triggered_at DESC, rowid DESC LIMIT ?2",
            )
            .map_err(storage_error)?;
        stmt.query_map(params![schedule_id, sqlite_limit(limit)], |row| {
            Ok(ScheduleRunRecord {
                id: row.get(0)?,
                schedule_id: row.get(1)?,
                triggered_at: row.get(2)?,
                manual: row.get(3)?,
                status: enum_column(row, 4)?,
                room_id: row.get(5)?,
                message_id: row.get(6)?,
                target_count: row.get(7)?,
                dispatched_count: row.get(8)?,
                delivery_ids: json_column(row, 9)?,
                error: row.get(10)?,
            })
        })
        .map_err(storage_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage_error)
    }

    pub fn delete_schedule(&self, id: &str) -> Result<bool> {
        let deleted = self
            .lock_conn()?
            .execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![id])
            .map_err(storage_error)?;
        Ok(deleted > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_core::{ScheduleRoomMode, ScheduleTrigger, SessionStrategy, TargetRoute};

    fn request() -> CreateScheduleRequest {
        CreateScheduleRequest {
            name: "  Review  ".into(),
            enabled: true,
            trigger: ScheduleTrigger::Interval { every_secs: 10 },
            prompt: "  Summarize changes\n".into(),
            targets: vec![TargetRoute {
                peer_id: "peer".into(),
                session_strategy: SessionStrategy::New {
                    title: Some("Review".into()),
                    cwd: None,
                },
                model: None,
            }],
            room_mode: ScheduleRoomMode::ReuseBoundRoom,
            room_id: Some("  room-1  ".into()),
            default_cwd: Some(" /project ".into()),
        }
    }

    fn run(
        task: &ScheduledTask,
        triggered_at: i64,
        status: ScheduleRunStatus,
    ) -> ScheduleRunRecord {
        ScheduleRunRecord {
            id: format!("srun-{}", Uuid::new_v4()),
            schedule_id: task.id.clone(),
            triggered_at,
            manual: false,
            status,
            room_id: None,
            message_id: None,
            target_count: 1,
            dispatched_count: 0,
            delivery_ids: vec![],
            error: None,
        }
    }

    #[test]
    fn recording_a_run_preserves_last_delivery_across_failures_and_pauses() {
        let store = FlockStore::open_in_memory().unwrap();
        let task = store.create_schedule(&request(), 0).unwrap();
        let mut sent = run(&task, 100, ScheduleRunStatus::Succeeded);
        sent.room_id = Some("room-2".into());
        sent.message_id = Some("message-1".into());
        sent.dispatched_count = 1;
        sent.delivery_ids = vec!["delivery-1".into()];
        let (updated, recorded) = store
            .record_schedule_run(&sent, Some(10_100), Some(Some("room-2")), false, 102)
            .unwrap();
        assert_eq!(recorded, sent);
        assert_eq!(updated.room_id, sent.room_id);
        assert_eq!(updated.last_room_id, sent.room_id);
        assert_eq!(updated.last_message_id, sent.message_id);
        assert_eq!(updated.last_run_at, Some(100));
        assert_eq!(updated.last_run_status, Some(sent.status));
        assert_eq!(updated.updated_at, 102);
        assert_eq!(updated.next_run_at, Some(10_100));
        assert_eq!(updated.run_count, 1);

        let mut failed = run(&task, 200, ScheduleRunStatus::Failed);
        failed.error = Some("offline".into());
        let (updated, _) = store
            .record_schedule_run(&failed, Some(10_200), None, false, 201)
            .unwrap();
        assert_eq!(updated.run_count, 2);
        assert_eq!(updated.room_id, sent.room_id);
        assert_eq!(updated.last_room_id, sent.room_id);
        assert_eq!(updated.last_message_id, sent.message_id);
        assert_eq!(updated.last_error, failed.error);
        assert_eq!(updated.last_run_status, Some(failed.status));

        let paused = run(&task, 200, ScheduleRunStatus::SkippedPaused);
        let (updated, _) = store
            .record_schedule_run(&paused, Some(10_201), Some(None), false, 202)
            .unwrap();
        assert_eq!(updated.room_id, None);
        assert_eq!(updated.last_room_id, sent.room_id);
        assert_eq!(updated.last_message_id, sent.message_id);
        assert_eq!(updated.last_error, None);
        assert_eq!(updated.last_run_status, Some(paused.status));
        assert_eq!(updated.last_run_at, Some(200));
        assert_eq!(updated.run_count, 2);
        assert_eq!(store.get_schedule(&task.id).unwrap(), Some(updated));
        assert_eq!(
            store.list_schedule_runs(&task.id, 2).unwrap(),
            vec![paused.clone(), failed.clone()]
        );
        assert_eq!(
            store.list_schedule_runs(&task.id, usize::MAX).unwrap(),
            vec![paused, failed, sent]
        );
        assert!(store.list_schedule_runs(&task.id, 0).unwrap().is_empty());
    }

    #[test]
    fn recording_a_run_normalizes_the_updated_room_binding() {
        let store = FlockStore::open_in_memory().unwrap();
        let task = store.create_schedule(&request(), 0).unwrap();
        for (at, room, expected) in [(1, "  room-3  ", Some("room-3")), (2, "   ", None)] {
            let record = run(&task, at, ScheduleRunStatus::Succeeded);
            let (updated, _) = store
                .record_schedule_run(&record, task.next_run_at, Some(Some(room)), false, at)
                .unwrap();
            assert_eq!(updated.room_id.as_deref(), expected);
        }
    }

    #[test]
    fn once_disables_and_manual_run_keeps_disabled_schedule_inactive() {
        let store = FlockStore::open_in_memory().unwrap();
        let mut req = request();
        req.trigger = ScheduleTrigger::Once { run_at_ms: 100 };
        let task = store.create_schedule(&req, 0).unwrap();
        let first = run(&task, 100, ScheduleRunStatus::Failed);
        let (disabled, _) = store
            .record_schedule_run(&first, Some(200), None, true, 101)
            .unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.next_run_at, None);
        let mut manual = run(&task, 150, ScheduleRunStatus::Partial);
        manual.manual = true;
        manual.id.clear();
        let (updated, recorded) = store
            .record_schedule_run(&manual, disabled.next_run_at, None, false, 151)
            .unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.next_run_at, None);
        assert_eq!(updated.run_count, 2);
        assert!(Uuid::parse_str(recorded.id.strip_prefix("srun-").unwrap()).is_ok());
        assert!(recorded.manual);
        assert_eq!(
            store.list_schedule_runs(&task.id, 1).unwrap(),
            vec![recorded]
        );
        assert!(store.list_due_schedules(500, 1).unwrap().is_empty());
    }

    #[test]
    fn history_sorts_by_trigger_time_before_insertion_order() {
        let store = FlockStore::open_in_memory().unwrap();
        let task = store.create_schedule(&request(), 0).unwrap();
        let later = run(&task, 100, ScheduleRunStatus::Succeeded);
        let earlier = run(&task, 50, ScheduleRunStatus::Partial);
        for record in [&later, &earlier] {
            store
                .record_schedule_run(record, None, None, false, 110)
                .unwrap();
        }
        assert_eq!(store.list_schedule_runs(&task.id, 1).unwrap(), vec![later]);
        let mut malformed = earlier;
        malformed.id = "srun-".into();
        assert!(matches!(
            store.record_schedule_run(&malformed, None, None, false, 120),
            Err(FlockError::InvalidRequest(_))
        ));
        assert_eq!(store.list_schedule_runs(&task.id, 10).unwrap().len(), 2);
    }

    #[test]
    fn recording_is_atomic_when_either_write_fails() {
        let store = FlockStore::open_in_memory().unwrap();
        let task = store.create_schedule(&request(), 0).unwrap();
        let record = run(&task, 1, ScheduleRunStatus::Succeeded);
        let (updated, _) = store
            .record_schedule_run(&record, Some(10_001), None, false, 1)
            .unwrap();
        assert!(matches!(
            store.record_schedule_run(&record, None, Some(None), true, 2),
            Err(FlockError::Storage(_))
        ));
        assert_eq!(store.get_schedule(&task.id).unwrap(), Some(updated.clone()));

        // Force the second write to fail after the history insert has succeeded.
        store
            .lock_conn()
            .unwrap()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_schedule_update BEFORE UPDATE ON scheduled_tasks
             BEGIN SELECT RAISE(ABORT, 'forced schedule update failure'); END;",
            )
            .unwrap();
        let next = run(&task, 2, ScheduleRunStatus::Failed);
        assert!(matches!(
            store.record_schedule_run(&next, None, None, true, 2),
            Err(FlockError::Storage(_))
        ));
        assert_eq!(store.get_schedule(&task.id).unwrap(), Some(updated));
        assert_eq!(store.list_schedule_runs(&task.id, 5).unwrap(), vec![record]);
    }

    #[test]
    fn history_persists_and_deleting_a_schedule_cascades_only_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        let a = store.create_schedule(&request(), 0).unwrap();
        let b = store.create_schedule(&request(), 1).unwrap();
        let first = run(&a, 20, ScheduleRunStatus::Succeeded);
        let second = run(&b, 30, ScheduleRunStatus::Failed);
        let (updated, _) = store
            .record_schedule_run(&first, None, None, false, 21)
            .unwrap();
        store
            .record_schedule_run(&second, Some(10_030), None, false, 31)
            .unwrap();
        drop(store);
        let store = FlockStore::open(dir.path()).unwrap();
        assert_eq!(store.get_schedule(&a.id).unwrap(), Some(updated));
        assert_eq!(
            store.list_schedule_runs(&a.id, 5).unwrap(),
            vec![first.clone()]
        );
        let refreshed = store
            .update_schedule(&a.id, &UpdateScheduleRequest::default(), 40)
            .unwrap();
        assert_eq!(refreshed.next_run_at, Some(10_040));
        assert_eq!(refreshed.run_count, 1);
        assert!(store.delete_schedule(&a.id).unwrap());
        assert!(store.list_schedule_runs(&a.id, 5).unwrap().is_empty());
        assert_eq!(store.list_schedule_runs(&b.id, 5).unwrap(), vec![second]);
        assert!(matches!(
            store.record_schedule_run(&first, None, None, true, 41),
            Err(FlockError::NotFound(_))
        ));
    }

    #[test]
    fn update_preserves_binding_until_explicitly_replaced_or_cleared() {
        let store = FlockStore::open_in_memory().unwrap();
        let task = store.create_schedule(&request(), 10).unwrap();
        let edit = UpdateScheduleRequest {
            name: Some("  Morning ".into()),
            prompt: Some(" Summarize ".into()),
            room_mode: Some(ScheduleRoomMode::NewRoomPerRun),
            targets: Some(vec![TargetRoute {
                peer_id: "other".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }]),
            trigger: Some(task.trigger.clone()),
            enabled: Some(true),
            ..Default::default()
        };
        assert!(matches!(
            store.update_schedule("missing", &edit, 20),
            Err(FlockError::NotFound(_))
        ));
        let changed = store.update_schedule(&task.id, &edit, 20).unwrap();
        assert_eq!(changed.name, "Morning");
        assert_eq!(changed.prompt, "Summarize");
        assert_eq!(changed.targets, edit.targets.unwrap());
        assert_eq!(changed.room_mode, ScheduleRoomMode::NewRoomPerRun);
        assert_eq!(changed.room_id, task.room_id);
        assert_eq!(changed.default_cwd, task.default_cwd);
        assert_eq!(changed.next_run_at, task.next_run_at);
        assert_eq!((changed.created_at, changed.updated_at), (10, 20));

        let binding = UpdateScheduleRequest {
            room_id: Some(" room-2 ".into()),
            default_cwd: Some(" /new ".into()),
            ..Default::default()
        };
        let bound = store.update_schedule(&task.id, &binding, 30).unwrap();
        assert_eq!(bound.room_id.as_deref(), Some("room-2"));
        assert_eq!(bound.default_cwd.as_deref(), Some("/new"));
        for conflict in [
            UpdateScheduleRequest {
                clear_room_id: true,
                room_id: Some("room-3".into()),
                ..Default::default()
            },
            UpdateScheduleRequest {
                clear_default_cwd: true,
                default_cwd: Some("/other".into()),
                ..Default::default()
            },
        ] {
            assert!(matches!(
                store.update_schedule(&task.id, &conflict, 35),
                Err(FlockError::InvalidRequest(_))
            ));
            assert_eq!(store.get_schedule(&task.id).unwrap().as_ref(), Some(&bound));
        }
        let clear = UpdateScheduleRequest {
            clear_room_id: true,
            room_id: None,
            clear_default_cwd: true,
            default_cwd: None,
            ..Default::default()
        };
        let cleared = store.update_schedule(&task.id, &clear, 40).unwrap();
        assert!(cleared.room_id.is_none() && cleared.default_cwd.is_none());
        let blank = UpdateScheduleRequest {
            room_id: Some(" ".into()),
            default_cwd: Some("".into()),
            ..Default::default()
        };
        let reset = store
            .update_schedule(
                &task.id,
                &UpdateScheduleRequest {
                    room_id: task.room_id,
                    default_cwd: task.default_cwd,
                    ..Default::default()
                },
                50,
            )
            .unwrap();
        assert!(reset.room_id.is_some() && reset.default_cwd.is_some());
        let cleared = store.update_schedule(&task.id, &blank, 60).unwrap();
        assert!(cleared.room_id.is_none() && cleared.default_cwd.is_none());
        let invalid = UpdateScheduleRequest {
            name: Some(" ".into()),
            ..Default::default()
        };
        assert!(matches!(
            store.update_schedule(&task.id, &invalid, 70),
            Err(FlockError::InvalidRequest(_))
        ));
        assert_eq!(store.get_schedule(&task.id).unwrap(), Some(cleared));
    }

    #[test]
    fn update_recalculates_due_time_for_trigger_change_and_reenable() {
        let store = FlockStore::open_in_memory().unwrap();
        let id = store.create_schedule(&request(), 0).unwrap().id;
        let change = UpdateScheduleRequest {
            trigger: Some(ScheduleTrigger::Interval { every_secs: 30 }),
            ..Default::default()
        };
        let changed = store.update_schedule(&id, &change, 100).unwrap();
        assert_eq!(changed.next_run_at, Some(30_100));
        let mut toggle = UpdateScheduleRequest {
            enabled: Some(false),
            ..Default::default()
        };
        let disabled = store.update_schedule(&id, &toggle, 200).unwrap();
        assert!(!disabled.enabled && disabled.next_run_at.is_none());
        toggle.enabled = Some(true);
        let enabled = store.update_schedule(&id, &toggle, 300).unwrap();
        assert!(enabled.enabled);
        assert_eq!(enabled.next_run_at, Some(30_300));
        let once = UpdateScheduleRequest {
            trigger: Some(ScheduleTrigger::Once { run_at_ms: 500 }),
            ..Default::default()
        };
        assert_eq!(
            store.update_schedule(&id, &once, 400).unwrap().next_run_at,
            Some(500)
        );
    }

    #[test]
    fn due_list_filters_and_breaks_ties_by_id_before_limiting() {
        let store = FlockStore::open_in_memory().unwrap();
        let mut req = request();
        let a = store.create_schedule(&req, 100).unwrap();
        let b = store.create_schedule(&req, 100).unwrap();
        let early = store.create_schedule(&req, 0).unwrap();
        let future = store.create_schedule(&req, 200).unwrap();
        req.enabled = false;
        let disabled = store.create_schedule(&req, 0).unwrap();
        let mut tie = [a, b];
        tie.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(&store.list_schedules().unwrap()[1..3], &tie);
        assert!(store.list_due_schedules(9_999, 10).unwrap().is_empty());
        assert!(store.list_due_schedules(10_100, 0).unwrap().is_empty());
        assert_eq!(
            store.list_due_schedules(10_100, 2).unwrap(),
            vec![early.clone(), tie[0].clone()]
        );
        let due = store.list_due_schedules(10_100, usize::MAX).unwrap();
        assert_eq!(due, vec![early, tie[0].clone(), tie[1].clone()]);
        assert!(!due.contains(&future) && !due.contains(&disabled));
    }

    #[test]
    fn create_normalizes_validates_and_persists_schedules() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        let mut req = request();
        let first = store.create_schedule(&req, 100).unwrap();
        let uuid = Uuid::parse_str(first.id.strip_prefix("sched-").unwrap()).unwrap();
        assert_eq!(uuid.get_version_num(), 4);
        assert_eq!(first.name, "Review");
        assert_eq!(first.prompt, "Summarize changes");
        assert_eq!(first.targets, req.targets);
        assert_eq!(first.room_id.as_deref(), Some("room-1"));
        assert_eq!(first.default_cwd.as_deref(), Some("/project"));
        assert_eq!(first.next_run_at, Some(10_100));
        assert_eq!(
            (first.created_at, first.updated_at, first.run_count),
            (100, 100, 0)
        );
        assert_eq!(
            store.get_schedule(&first.id).unwrap().as_ref(),
            Some(&first)
        );

        req.room_id = Some(" ".into());
        req.default_cwd = Some("".into());
        req.enabled = false;
        let second = store.create_schedule(&req, 200).unwrap();
        assert!(!second.enabled);
        assert_eq!(second.next_run_at, None);
        assert_eq!((&second.room_id, &second.default_cwd), (&None, &None));
        req.trigger = ScheduleTrigger::Interval { every_secs: 9 };
        assert!(matches!(
            store.create_schedule(&req, 300),
            Err(FlockError::InvalidRequest(_))
        ));
        drop(store);

        let reopened = FlockStore::open(dir.path()).unwrap();
        assert_eq!(
            reopened.list_schedules().unwrap(),
            vec![second, first.clone()]
        );
        assert!(reopened.delete_schedule(&first.id).unwrap());
        assert!(!reopened.delete_schedule(&first.id).unwrap());
        assert_eq!(reopened.get_schedule(&first.id).unwrap(), None);
    }
}
