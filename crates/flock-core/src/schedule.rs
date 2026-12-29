use crate::{FlockError, Result, SessionStrategy, TargetRoute};
use chrono::{
    Datelike, FixedOffset, Local, LocalResult, NaiveDate, Offset, TimeZone, Timelike, Utc,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MIN_SCHEDULE_INTERVAL_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    Once {
        run_at_ms: i64,
    },
    Interval {
        every_secs: u64,
    },
    Cron {
        expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRoomMode {
    #[default]
    ReuseBoundRoom,
    NewRoomPerRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    Succeeded,
    Partial,
    Failed,
    SkippedPaused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub trigger: ScheduleTrigger,
    pub prompt: String,
    pub targets: Vec<TargetRoute>,
    #[serde(default)]
    pub room_mode: ScheduleRoomMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<ScheduleRunStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub run_count: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRunRecord {
    pub id: String,
    pub schedule_id: String,
    pub triggered_at: i64,
    #[serde(default)]
    pub manual: bool,
    pub status: ScheduleRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub target_count: usize,
    pub dispatched_count: usize,
    #[serde(default)]
    pub delivery_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleDeletedPayload {
    pub id: String,
}

fn default_schedule_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateScheduleRequest {
    pub name: String,
    #[serde(default = "default_schedule_enabled")]
    pub enabled: bool,
    pub trigger: ScheduleTrigger,
    pub prompt: String,
    pub targets: Vec<TargetRoute>,
    #[serde(default)]
    pub room_mode: ScheduleRoomMode,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub default_cwd: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateScheduleRequest {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub trigger: Option<ScheduleTrigger>,
    pub prompt: Option<String>,
    pub targets: Option<Vec<TargetRoute>>,
    pub room_mode: Option<ScheduleRoomMode>,
    pub room_id: Option<String>,
    #[serde(default)]
    pub clear_room_id: bool,
    pub default_cwd: Option<String>,
    #[serde(default)]
    pub clear_default_cwd: bool,
}

impl CreateScheduleRequest {
    pub fn validate(&self) -> Result<()> {
        validate_fields(
            Some(&self.name),
            Some(&self.prompt),
            Some(&self.targets),
            Some(&self.trigger),
        )
    }
}

impl UpdateScheduleRequest {
    pub fn validate(&self) -> Result<()> {
        if self.clear_room_id && self.room_id.is_some() {
            return Err(FlockError::InvalidRequest(
                "cannot set both room_id and clear_room_id".into(),
            ));
        }
        if self.clear_default_cwd && self.default_cwd.is_some() {
            return Err(FlockError::InvalidRequest(
                "cannot set both default_cwd and clear_default_cwd".into(),
            ));
        }
        validate_fields(
            self.name.as_deref(),
            self.prompt.as_deref(),
            self.targets.as_deref(),
            self.trigger.as_ref(),
        )
    }
}

fn validate_fields(
    name: Option<&str>,
    prompt: Option<&str>,
    targets: Option<&[TargetRoute]>,
    trigger: Option<&ScheduleTrigger>,
) -> Result<()> {
    for (field, value) in [("name", name), ("prompt", prompt)] {
        if value.is_some_and(|s| s.trim().is_empty()) {
            return Err(FlockError::InvalidRequest(format!(
                "schedule {field} cannot be empty"
            )));
        }
    }
    if let Some(targets) = targets {
        if targets.is_empty() {
            return Err(FlockError::InvalidRequest(
                "schedule requires at least one target".into(),
            ));
        }
        for target in targets {
            if target.peer_id.trim().is_empty() {
                return Err(FlockError::InvalidRequest(
                    "schedule target peer_id cannot be empty".into(),
                ));
            }
            if matches!(
                &target.session_strategy,
                SessionStrategy::Existing { session_id, .. } if session_id.trim().is_empty()
            ) {
                return Err(FlockError::InvalidRequest(
                    "schedule target session_id cannot be empty".into(),
                ));
            }
        }
    }
    if let Some(trigger) = trigger {
        trigger.validate()?;
    }
    Ok(())
}

fn interval_ms(every_secs: u64) -> Result<i64> {
    if every_secs < MIN_SCHEDULE_INTERVAL_SECS {
        return Err(FlockError::InvalidRequest(format!(
            "schedule interval must be at least {MIN_SCHEDULE_INTERVAL_SECS} seconds"
        )));
    }
    i64::try_from(every_secs)
        .ok()
        .and_then(|secs| secs.checked_mul(1000))
        .ok_or_else(|| {
            FlockError::InvalidRequest("schedule interval overflows milliseconds".into())
        })
}

impl ScheduleTrigger {
    pub fn initial_next_run_at(&self, now_ms: i64) -> Result<Option<i64>> {
        match self {
            Self::Once { run_at_ms } => Ok(Some(*run_at_ms)),
            _ => self.next_run_after(now_ms),
        }
    }

    pub fn next_run_after(&self, after_ms: i64) -> Result<Option<i64>> {
        match self {
            Self::Once { .. } => Ok(None),
            Self::Interval { every_secs } => Ok(after_ms.checked_add(interval_ms(*every_secs)?)),
            Self::Cron { expr, timezone } => {
                let schedule = parse_cron(expr)?;
                Ok(match parse_schedule_timezone(timezone.as_deref())? {
                    CronTimezone::Local => schedule.next_after(&Local, after_ms),
                    CronTimezone::Utc => schedule.next_after(&Utc, after_ms),
                    CronTimezone::Fixed(offset) => schedule.next_after(&offset, after_ms),
                })
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Once { .. } => (),
            Self::Interval { every_secs } => {
                interval_ms(*every_secs)?;
            }
            Self::Cron { expr, timezone } => {
                parse_cron(expr)?;
                parse_schedule_timezone(timezone.as_deref())?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronTimezone {
    Local,
    Utc,
    Fixed(FixedOffset),
}

pub fn parse_schedule_timezone(tz: Option<&str>) -> Result<CronTimezone> {
    let tz = tz.unwrap_or("local");
    if tz.eq_ignore_ascii_case("local") {
        return Ok(CronTimezone::Local);
    }
    if matches!(tz, "UTC" | "utc" | "Z") {
        return Ok(CronTimezone::Utc);
    }

    let invalid =
        || FlockError::InvalidRequest("expected local, UTC, Z or a ±HH:MM timezone".into());
    let [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] = *tz.as_bytes() else {
        return Err(invalid());
    };
    if ![h1, h2, m1, m2].iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    let hours = i32::from((h1 - b'0') * 10 + (h2 - b'0'));
    let minutes = i32::from((m1 - b'0') * 10 + (m2 - b'0'));
    if hours > 23 || minutes > 59 {
        return Err(invalid());
    }
    let seconds = (hours * 3600 + minutes * 60) * if sign == b'-' { -1 } else { 1 };
    FixedOffset::east_opt(seconds)
        .map(CronTimezone::Fixed)
        .ok_or_else(invalid)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days_of_month: Option<BTreeSet<u32>>,
    months: BTreeSet<u32>,
    days_of_week: Option<BTreeSet<u32>>,
}

pub fn parse_cron(expr: &str) -> Result<CronSchedule> {
    let fields: Vec<_> = expr.split_whitespace().collect();
    let [minute, hour, dom, month, dow] = fields[..] else {
        return Err(FlockError::InvalidRequest(
            "cron requires five fields".into(),
        ));
    };
    // Keep literal wildcards distinct from ranges that enumerate every day.
    let days_of_month = (dom != "*").then(|| parse_field(dom, 1, 31)).transpose()?;
    let mut days_of_week = (dow != "*").then(|| parse_field(dow, 0, 7)).transpose()?;
    if let Some(days) = &mut days_of_week {
        if days.remove(&7) {
            days.insert(0);
        }
    }
    Ok(CronSchedule {
        minutes: parse_field(minute, 0, 59)?,
        hours: parse_field(hour, 0, 23)?,
        days_of_month,
        months: parse_field(month, 1, 12)?,
        days_of_week,
    })
}

fn parse_field(field: &str, min: u32, max: u32) -> Result<BTreeSet<u32>> {
    let invalid = || {
        FlockError::InvalidRequest(format!(
            "invalid cron field '{field}' (expected {min}..={max})"
        ))
    };
    let number = |s: &str| {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        s.parse::<u32>().map_err(|_| invalid())
    };
    let mut values = BTreeSet::new();
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, number(step)?),
            None => (part, 1),
        };
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((start, end)) = range.split_once('-') {
            (number(start)?, number(end)?)
        } else if range == part {
            let value = number(range)?;
            (value, value)
        } else {
            return Err(invalid());
        };
        if start < min || end > max || start > end || step == 0 {
            return Err(invalid());
        }
        values.extend((start..=end).step_by(step as usize));
    }
    Ok(values)
}

impl CronSchedule {
    fn matches_date(&self, date: NaiveDate) -> bool {
        if !self.months.contains(&date.month()) {
            return false;
        }
        match (&self.days_of_month, &self.days_of_week) {
            (None, None) => true,
            (dom, dow) => {
                dom.as_ref().is_some_and(|days| days.contains(&date.day()))
                    || dow
                        .as_ref()
                        .is_some_and(|days| days.contains(&date.weekday().num_days_from_sunday()))
            }
        }
    }

    fn next_after<T: TimeZone>(&self, tz: &T, after_ms: i64) -> Option<i64> {
        let after = tz.timestamp_millis_opt(after_ms).single()?;
        let start = after.naive_utc().checked_add_offset(after.offset().fix())?;
        let mut date = start.date();

        // A complete Gregorian cycle bounds the search, including impossible dates.
        for _ in 0..=146_097 {
            if self.matches_date(date) {
                let first_hour = if date == start.date() {
                    start.hour()
                } else {
                    0
                };
                for &hour in self.hours.range(first_hour..) {
                    let first_minute = if date == start.date() && hour == start.hour() {
                        start.minute() + 1
                    } else {
                        0
                    };
                    for &minute in self.minutes.range(first_minute..) {
                        let wall_time = date.and_hms_opt(hour, minute, 0)?;
                        // Local offsets can arrive in either order during a DST fold.
                        let time = match tz.from_local_datetime(&wall_time) {
                            LocalResult::Single(time) => time,
                            LocalResult::Ambiguous(a, b) => a.min(b),
                            LocalResult::None => continue,
                        };
                        if time.timestamp_millis() > after_ms {
                            return Some(time.timestamp_millis());
                        }
                    }
                }
            }
            date = date.succ_opt()?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{UiSnapshotPayload, WsUiEvent};
    use serde_json::json;

    fn round_trip<T>(value: &T) -> serde_json::Value
    where
        T: Serialize + serde::de::DeserializeOwned + std::fmt::Debug + PartialEq,
    {
        let json = serde_json::to_value(value).unwrap();
        assert_eq!(&serde_json::from_value::<T>(json.clone()).unwrap(), value);
        json
    }

    fn cron(expr: &str, tz: Option<&str>) -> ScheduleTrigger {
        ScheduleTrigger::Cron {
            expr: expr.to_owned(),
            timezone: tz.map(str::to_owned),
        }
    }

    fn ms(timestamp: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(timestamp)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn once_and_interval_have_distinct_first_and_subsequent_runs() {
        let once = ScheduleTrigger::Once { run_at_ms: 100 };
        assert_eq!(once.initial_next_run_at(200).unwrap(), Some(100));
        assert_eq!(once.next_run_after(0).unwrap(), None);
        let interval = ScheduleTrigger::Interval { every_secs: 10 };
        assert_eq!(interval.initial_next_run_at(123).unwrap(), Some(10123));
        assert_eq!(interval.next_run_after(10123).unwrap(), Some(20123));
        assert_eq!(interval.next_run_after(i64::MAX).unwrap(), None);
        let max = ScheduleTrigger::Interval {
            every_secs: i64::MAX as u64 / 1000,
        };
        assert_eq!(max.next_run_after(0).unwrap(), Some(i64::MAX / 1000 * 1000));
        for every_secs in [0, 9, u64::MAX] {
            let invalid = ScheduleTrigger::Interval { every_secs };
            assert!(invalid.initial_next_run_at(0).is_err());
            assert!(invalid.next_run_after(0).is_err());
        }
    }

    #[test]
    fn cron_matches_strictly_later_minutes_lists_ranges_and_steps() {
        let start = ms("2024-01-01T12:00:00Z");
        for (expr, expected) in [
            ("* * * * *", "2024-01-01T12:01:00Z"),
            ("*/15 * * * *", "2024-01-01T12:15:00Z"),
            ("0 10-13 * * *", "2024-01-01T13:00:00Z"),
            ("0,35 12,18 * * *", "2024-01-01T12:35:00Z"),
            ("0-59/7 9-15/3 * * 1-5", "2024-01-01T12:07:00Z"),
            ("30 9 * 3,6 *", "2024-03-01T09:30:00Z"),
        ] {
            let trigger = cron(expr, Some("UTC"));
            assert_eq!(
                trigger.initial_next_run_at(start).unwrap(),
                Some(ms(expected)),
                "{expr}"
            );
            assert_eq!(
                trigger.next_run_after(start + 59_999).unwrap(),
                Some(ms(expected)),
                "{expr}"
            );
        }
        let any = cron("* * * * *", Some("Z"));
        assert_eq!(any.next_run_after(-1).unwrap(), Some(0));
        assert_eq!(any.next_run_after(0).unwrap(), Some(60_000));
        assert_eq!(any.next_run_after(i64::MAX).unwrap(), None);
    }

    #[test]
    fn cron_matches_either_restricted_day_and_handles_leap_centuries() {
        for (expr, after, expected) in [
            ("0 0 * * 0", "2024-01-01", "2024-01-07"),
            ("0 0 * * 7", "2024-01-07", "2024-01-14"),
            ("0 0 * * 5-7", "2024-01-06", "2024-01-07"),
            ("0 0 10 * *", "2024-01-01", "2024-01-10"),
            ("0 0 10 * 1", "2024-01-01", "2024-01-08"),
            ("0 0 10 * 1", "2024-01-08", "2024-01-10"),
            ("0 0 1-31 * 5", "2024-01-01", "2024-01-02"),
            ("0 0 29 2 *", "2024-02-29", "2028-02-29"),
            ("0 0 29 2 *", "2096-02-29", "2104-02-29"),
        ] {
            let midnight = |day: &str| ms(&format!("{day}T00:00:00Z"));
            assert_eq!(
                cron(expr, Some("utc"))
                    .next_run_after(midnight(after))
                    .unwrap(),
                Some(midnight(expected)),
                "{expr} after {after}"
            );
        }
        assert_eq!(
            cron("0 0 31 2 *", Some("UTC")).next_run_after(0).unwrap(),
            None
        );
    }

    #[test]
    fn local_cron_skips_missing_minutes_and_runs_a_repeated_minute_once() {
        // These wall times exercise the spring gap and autumn fold with TZ=America/New_York.
        // Use the host zone's actual mapping so the same test runs everywhere.
        for (month, day, hour) in [(3, 10, 2), (11, 3, 1)] {
            let local =
                |day, hour, minute| Local.with_ymd_and_hms(2024, month, day, hour, minute, 0);
            let before = local(day - 1, 12, 0).earliest().unwrap().timestamp_millis();
            let following = local(day + 1, hour, 30)
                .earliest()
                .unwrap()
                .timestamp_millis();
            let trigger = cron(&format!("30 {hour} * * *"), None);
            let first = match local(day, hour, 30) {
                LocalResult::Single(time) => time.timestamp_millis(),
                LocalResult::Ambiguous(a, b) => a.timestamp_millis().min(b.timestamp_millis()),
                LocalResult::None => following,
            };
            assert_eq!(trigger.next_run_after(before).unwrap(), Some(first));
            if first < following {
                assert_eq!(trigger.next_run_after(first).unwrap(), Some(following));
            }
        }
    }

    #[test]
    fn cron_uses_wall_time_in_the_requested_zone() {
        let start = ms("2024-01-01T00:00:00Z");
        for (zone, expected) in [
            ("+08:00", "2024-01-01T16:00:00Z"),
            ("-05:00", "2024-01-01T05:00:00Z"),
            ("+05:45", "2024-01-01T18:15:00Z"),
        ] {
            assert_eq!(
                cron("0 0 * * *", Some(zone)).next_run_after(start).unwrap(),
                Some(ms(expected))
            );
        }
        let local = Local
            .with_ymd_and_hms(2024, 1, 15, 12, 0, 0)
            .earliest()
            .unwrap();
        for zone in [None, Some("LOCAL")] {
            assert_eq!(
                cron("0 12 * * *", zone)
                    .next_run_after(local.timestamp_millis() - 1)
                    .unwrap(),
                Some(local.timestamp_millis())
            );
        }
    }

    #[test]
    fn cron_rejects_malformed_fields_steps_and_offsets() {
        for expr in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 0 *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "2-4/0 * * * *",
            "*/-1 * * * *",
            "*/ * * * *",
            "5/2 * * * *",
            "1-3/2/3 * * * *",
            "5-3 * * * *",
            "0-60 * * * *",
            "0- * * * *",
            "-1 * * * *",
            "1-2-3 * * * *",
            "1, * * * *",
            ",1 * * * *",
            "1,,3 * * * *",
            "+1 * * * *",
            "x1 * * * *",
            "1x * * * *",
            "* * * * *x",
        ] {
            assert!(
                matches!(parse_cron(expr), Err(FlockError::InvalidRequest(_))),
                "{expr}"
            );
        }
        for tz in [
            "",
            " GMT",
            "UTC ",
            "UTC+08:00",
            "08:00",
            "+8:00",
            "+24:00",
            "-00:60",
            "+08:0",
            "+08:00x",
            "+08-00",
            "+0x:00",
            "-05:+0",
            "界界",
        ] {
            assert!(
                matches!(
                    parse_schedule_timezone(Some(tz)),
                    Err(FlockError::InvalidRequest(_))
                ),
                "{tz}"
            );
        }
        for tz in [None, Some("local"), Some("LOCAL"), Some("LoCaL")] {
            assert_eq!(parse_schedule_timezone(tz).unwrap(), CronTimezone::Local);
        }
        for tz in ["Z", "UTC", "utc"] {
            assert_eq!(
                parse_schedule_timezone(Some(tz)).unwrap(),
                CronTimezone::Utc
            );
        }
        for tz in ["+23:59", "-23:59", "+00:00"] {
            assert!(matches!(
                parse_schedule_timezone(Some(tz)),
                Ok(CronTimezone::Fixed(_))
            ));
        }
    }

    #[test]
    fn create_and_update_validate_only_supplied_fields() {
        let valid = json!({
            "name":"Daily", "trigger":{"kind":"interval","every_secs":10},
            "prompt":"Review", "targets":[{"peer_id":"peer"}]
        });
        let create: CreateScheduleRequest = serde_json::from_value(valid.clone()).unwrap();
        create.validate().unwrap();
        UpdateScheduleRequest::default().validate().unwrap();
        for (key, invalid) in [
            ("name", json!("  ")),
            ("prompt", json!("\t")),
            ("targets", json!([])),
            ("targets", json!([{"peer_id":"valid"}, {"peer_id":"\n"}])),
            (
                "targets",
                json!([{"peer_id":"valid"}, {"peer_id":"other", "session_strategy":{
                    "kind":"existing", "session_id":" \t", "fallback_to_new":true
                }}]),
            ),
            ("trigger", json!({"kind":"interval","every_secs":9})),
            (
                "trigger",
                json!({"kind":"interval","every_secs":i64::MAX as u64 / 1000 + 1}),
            ),
            ("trigger", json!({"kind":"interval","every_secs":u64::MAX})),
            ("trigger", json!({"kind":"cron","expr":"60 * * * *"})),
            (
                "trigger",
                json!({"kind":"cron","expr":"* * * * *","timezone":"+24:00"}),
            ),
        ] {
            let mut json = valid.clone();
            json[key] = invalid.clone();
            let create: CreateScheduleRequest = serde_json::from_value(json).unwrap();
            let update: UpdateScheduleRequest =
                serde_json::from_value(json!({(key):invalid})).unwrap();
            assert!(
                matches!(create.validate(), Err(FlockError::InvalidRequest(_))),
                "{create:?}"
            );
            assert!(
                matches!(update.validate(), Err(FlockError::InvalidRequest(_))),
                "{update:?}"
            );
        }
    }

    #[test]
    fn schedule_wire_types_and_events_round_trip() {
        for (trigger, expected) in [
            (
                ScheduleTrigger::Once { run_at_ms: 123 },
                json!({"kind":"once", "run_at_ms":123}),
            ),
            (
                ScheduleTrigger::Interval { every_secs: 60 },
                json!({"kind":"interval", "every_secs":60}),
            ),
            (
                ScheduleTrigger::Cron {
                    expr: "0 * * * *".into(),
                    timezone: Some("UTC".into()),
                },
                json!({"kind":"cron", "expr":"0 * * * *", "timezone":"UTC"}),
            ),
        ] {
            assert_eq!(round_trip(&trigger), expected);
        }
        for (status, expected) in [
            (ScheduleRunStatus::Succeeded, "succeeded"),
            (ScheduleRunStatus::Partial, "partial"),
            (ScheduleRunStatus::Failed, "failed"),
            (ScheduleRunStatus::SkippedPaused, "skipped_paused"),
        ] {
            assert_eq!(round_trip(&status), expected);
        }
        assert_eq!(
            round_trip(&ScheduleRoomMode::NewRoomPerRun),
            "new_room_per_run"
        );
        assert_eq!(round_trip(&ScheduleRoomMode::default()), "reuse_bound_room");
        let update: UpdateScheduleRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(update, UpdateScheduleRequest::default());
        round_trip(&UpdateScheduleRequest {
            enabled: Some(false),
            clear_room_id: true,
            clear_default_cwd: true,
            ..update
        });

        let run: ScheduleRunRecord = serde_json::from_value(json!({
            "id":"srun-1", "schedule_id":"sched-1", "triggered_at":10,
            "status":"partial", "target_count":2, "dispatched_count":1
        }))
        .unwrap();
        assert!(!run.manual && run.delivery_ids.is_empty());
        let deleted = ScheduleDeletedPayload {
            id: run.schedule_id.clone(),
        };
        for (kind, payload, event) in [
            (
                "schedule_deleted",
                round_trip(&deleted),
                WsUiEvent::ScheduleDeleted(deleted),
            ),
            (
                "schedule_run_recorded",
                round_trip(&run),
                WsUiEvent::ScheduleRunRecorded(run),
            ),
        ] {
            assert_event(kind, payload, event);
        }
    }

    fn assert_event(kind: &str, payload: serde_json::Value, event: WsUiEvent) {
        let encoded = serde_json::to_value(event).unwrap();
        assert_eq!(encoded, json!({"type":kind, "payload":payload}));
        let decoded: WsUiEvent = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), encoded);
    }

    #[test]
    fn snapshot_and_updates_preserve_the_route_and_last_run_details() {
        let request = json!({
            "name": "Daily", "enabled": true, "prompt": "Review",
            "trigger": {"kind": "cron", "expr": "0 8 * * *", "timezone": "+08:00"},
            "targets": [{"peer_id": "peer", "session_strategy": {
                "kind": "existing", "session_id": "session-1", "fallback_to_new": true
            }}],
            "room_mode": "reuse_bound_room", "room_id": "room-1", "default_cwd": "/project"
        });
        let create: CreateScheduleRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(round_trip(&create), request);
        let mut edit = request.clone();
        edit["clear_room_id"] = json!(false);
        edit["clear_default_cwd"] = json!(false);
        let update: UpdateScheduleRequest = serde_json::from_value(edit.clone()).unwrap();
        assert_eq!(round_trip(&update), edit);

        let mut task = json!({
            "id": "sched-1", "created_at": 1, "updated_at": 3, "run_count": 1,
            "next_run_at": 86_400_000, "last_run_at": 2, "last_run_status": "partial",
            "last_room_id": "room-1", "last_message_id": "message-1", "last_error": "offline"
        });
        task.as_object_mut()
            .unwrap()
            .extend(request.as_object().unwrap().clone());
        let snapshot: UiSnapshotPayload = serde_json::from_value(json!({
            "paused": false, "peers": [], "sessions": [], "rooms": [], "deliveries": [],
            "schedules": [task]
        }))
        .unwrap();
        assert_eq!(round_trip(&snapshot.schedules[0]), task);
        let event = serde_json::to_value(WsUiEvent::Snapshot(snapshot)).unwrap();
        assert_eq!(event["payload"]["schedules"], json!([task]));
    }

    #[test]
    fn legacy_snapshot_and_minimal_schedule_use_wire_defaults() {
        let snapshot: UiSnapshotPayload = serde_json::from_value(json!({
            "paused": false, "peers": [], "sessions": [], "rooms": [], "deliveries": []
        }))
        .unwrap();
        assert!(snapshot.schedules.is_empty());

        let minimal = json!({
            "name": "Daily", "trigger": {"kind": "cron", "expr": "0 8 * * *"},
            "prompt": "Review", "targets": [{"peer_id": "peer"}]
        });
        let create: CreateScheduleRequest = serde_json::from_value(minimal.clone()).unwrap();
        assert!(create.enabled);
        round_trip(&create);
        assert_eq!(create.room_mode, ScheduleRoomMode::ReuseBoundRoom);
        assert_eq!(create.targets[0].session_strategy, SessionStrategy::Auto);
        let mut task_json = minimal;
        task_json["id"] = json!("sched-1");
        task_json["enabled"] = json!(true);
        task_json["created_at"] = json!(1);
        task_json["updated_at"] = json!(2);
        let task: ScheduledTask = serde_json::from_value(task_json.clone()).unwrap();
        task_json["room_mode"] = json!("reuse_bound_room");
        task_json["run_count"] = json!(0);
        task_json["targets"][0]["session_strategy"] = json!({"kind": "auto"});
        assert_eq!(round_trip(&task), task_json);
        assert_event(
            "schedule_updated",
            task_json,
            WsUiEvent::ScheduleUpdated(task),
        );
    }
}
