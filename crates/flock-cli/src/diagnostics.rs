#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::prelude::*;

    #[test]
    fn daemon_tracing_captures_one_structured_event_per_occurrence() {
        let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = output.clone();
        let layer = DaemonLayer(move |event| capture.lock().unwrap().push(event));
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            for _ in 0..2 {
                tracing::error!(target: "flock_hub", body="private paragraph", error="offline", "connect failed");
            }
        });
        let events = output.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_ne!(events[0].id, events[1].id);
        assert_eq!(events[0].message, "connect failed");
        assert_eq!(events[0].error.as_deref(), Some("offline"));
        assert_eq!(events[0].component, "flock_hub");
        assert!(!format!("{events:?}").contains("private paragraph"));
    }
}

use crate::{LOG_MAX_BACKUPS, LOG_MAX_BYTES, RotatingFileWriter, command_log_db_path, logs_dir};
use flock_store::{Diagnostic, LogLevel, LogSource, install_diagnostics, record_diagnostic};
use std::io::Write;
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{Layer, layer::Context, prelude::*};

pub(super) fn init(filter: String) {
    let log = RotatingFileWriter::new(
        logs_dir().join("flockd.log"),
        LOG_MAX_BYTES,
        LOG_MAX_BACKUPS,
    )
    .ok();
    // Fan out a single sanitized occurrence. Never tail the desktop/launchd
    // stderr mirrors back into SQLite or compete with protocol readers.
    install_diagnostics(command_log_db_path(), LogSource::Daemon, move |event| {
        if !matches!(event.source, LogSource::Daemon) {
            return;
        }
        let line = render(event);
        if let Some(log) = &log {
            let _ = log.write_bytes(line.as_bytes());
            let _ = log.flush_inner();
        }
        let _ = std::io::stderr().write_all(line.as_bytes());
    });
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::new(filter))
        .with(DaemonLayer(record_diagnostic))
        .try_init();
}

fn render(event: &Diagnostic) -> String {
    let when = chrono::DateTime::from_timestamp_millis(event.timestamp_ms)
        .unwrap_or_default()
        .with_timezone(&chrono::Local);
    let level = format!("{:?}", event.level).to_uppercase();
    let error = event
        .error
        .as_deref()
        .map(|e| format!(" error={e}"))
        .unwrap_or_default();
    format!(
        "{} {level} {} component={}{}\n",
        when.format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
        event.message,
        event.component,
        error
    )
}

struct DaemonLayer<F>(F);

impl<S: Subscriber, F: Fn(Diagnostic) + 'static> Layer<S> for DaemonLayer<F> {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let meta = event.metadata();
        let level = match *meta.level() {
            Level::ERROR => LogLevel::Error,
            Level::WARN => LogLevel::Warn,
            Level::INFO => LogLevel::Info,
            Level::DEBUG => LogLevel::Debug,
            Level::TRACE => LogLevel::Trace,
        };
        let mut fields = Fields(Diagnostic::new(
            LogSource::Daemon,
            level,
            meta.target(),
            meta.name(),
        ));
        event.record(&mut fields);
        (self.0)(fields.0);
    }
}

struct Fields(Diagnostic);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.0.message = flock_core::truncate_utf8_bytes(value, 2048),
            "error" | "err" => self.0.error = Some(flock_core::truncate_utf8_bytes(value, 4096)),
            "request_id" | "session_id" | "message_id" => self.0.correlation = value.parse().ok(),
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if matches!(
            field.name(),
            "message" | "error" | "err" | "request_id" | "session_id" | "message_id"
        ) {
            self.record_str(field, &format!("{value:?}"));
        }
    }
}

#[test]
fn rotation_keeps_a_bounded_tail_without_reingesting_backups() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flockd.log");
    let writer = RotatingFileWriter::new(path.clone(), 1024, 3).unwrap();
    for i in 0..6 {
        let event = Diagnostic::new(
            LogSource::Daemon,
            LogLevel::Warn,
            "hub",
            &format!("row {i} {}", "x".repeat(800)),
        );
        writer.write_bytes(render(&event).as_bytes()).unwrap();
    }
    assert!(std::fs::read_to_string(&path).unwrap().contains("row 5"));
    assert!(
        std::fs::read_to_string(crate::backup_log_path(&path, 3))
            .unwrap()
            .contains("row 2")
    );
    assert!(!crate::backup_log_path(&path, 4).exists());
}
