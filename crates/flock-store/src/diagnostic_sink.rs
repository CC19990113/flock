use crate::{CommandLogStore, Diagnostic, LogLevel, LogSource};
use flock_core::truncate_utf8_bytes;
use std::{
    path::PathBuf,
    process::ExitStatus,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

enum Work {
    Write(Diagnostic),
    Flush(mpsc::Sender<bool>),
}

pub struct DiagnosticSink {
    sender: SyncSender<Work>,
    window: Mutex<(Instant, usize)>,
    dropped: Arc<AtomicU64>,
}

impl DiagnosticSink {
    pub fn start(store: CommandLogStore) -> std::io::Result<Self> {
        Self::with_mirror(store, |_| {})
    }

    fn with_mirror(
        store: CommandLogStore,
        mirror: impl Fn(&Diagnostic) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(512);
        let dropped = Arc::new(AtomicU64::new(0));
        let counter = dropped.clone();
        std::thread::Builder::new()
            .name("flock-diagnostics".into())
            .spawn(move || write_loop(store, receiver, counter, mirror))?;
        Ok(Self {
            sender,
            window: Mutex::new((Instant::now(), 0)),
            dropped,
        })
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Relaxed)
    }

    pub fn record(&self, mut event: Diagnostic) {
        let Ok(mut window) = self.window.try_lock() else {
            self.dropped.fetch_add(1, Relaxed);
            return;
        };
        if window.0.elapsed() >= Duration::from_secs(1) {
            *window = (Instant::now(), 0);
        }
        if window.1 >= 200 {
            self.dropped.fetch_add(1, Relaxed);
            return;
        }
        window.1 += 1;
        drop(window);
        event.message = truncate_utf8_bytes(&event.message, 2048);
        event.component = truncate_utf8_bytes(&event.component, 128);
        event.error = event.error.map(|s| truncate_utf8_bytes(&s, 4096));
        if self.sender.try_send(Work::Write(event)).is_err() {
            self.dropped.fetch_add(1, Relaxed);
        }
    }

    /// Only for shutdown, panic and tests. A slow disk cannot delay normal calls.
    pub fn flush(&self, timeout: Duration) -> bool {
        let (sender, receiver) = mpsc::channel();
        self.sender.try_send(Work::Flush(sender)).is_ok()
            && receiver.recv_timeout(timeout).unwrap_or(false)
    }
}

fn write_loop(
    store: CommandLogStore,
    receiver: Receiver<Work>,
    dropped: Arc<AtomicU64>,
    mirror: impl Fn(&Diagnostic),
) {
    let mut reported = 0;
    while let Ok(first) = receiver.recv() {
        let mut batch = Vec::with_capacity(65);
        let mut flush = None;
        let mut next = first;
        loop {
            match next {
                Work::Write(event) => batch.push(event),
                Work::Flush(reply) => {
                    flush = Some(reply);
                    break;
                }
            }
            if batch.len() >= 64 {
                break;
            }
            // Coalesce bursts, with a bounded delay even under continuous load.
            let Ok(work) = receiver.recv_timeout(Duration::from_millis(2)) else {
                break;
            };
            next = work;
        }
        let pending = batch.len();
        let count = dropped.load(Relaxed);
        if count > reported {
            batch.push(Diagnostic::new(
                LogSource::Native,
                LogLevel::Warn,
                "diagnostics",
                &format!(
                    "{} events dropped (rate, queue or storage)",
                    count - reported
                ),
            ));
        }
        for event in &mut batch {
            event.sanitize();
            mirror(event);
        }
        let ok = batch.is_empty() || store.append_clean_diagnostics(&batch).is_ok();
        if ok {
            reported = count;
        } else {
            dropped.fetch_add(pending as u64, Relaxed);
        }
        if let Some(reply) = flush {
            let _ = reply.send(ok);
        }
    }
}

static SINK: OnceLock<DiagnosticSink> = OnceLock::new();

pub fn install_diagnostics(
    path: PathBuf,
    source: LogSource,
    mirror: impl Fn(&Diagnostic) + Send + 'static,
) {
    let Ok(sink) = DiagnosticSink::with_mirror(CommandLogStore::open_at_lazy(path), mirror) else {
        return;
    };
    if SINK.set(sink).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Panic payloads can contain arbitrary application data.
        let location = info
            .location()
            .map(|loc| format!("panic at {}:{}", loc.file(), loc.line()))
            .unwrap_or_else(|| "panic".to_string());
        record_diagnostic(Diagnostic::new(source, LogLevel::Error, "panic", &location));
        flush_diagnostics();
        previous(info);
    }));
}

pub fn record_diagnostic(event: Diagnostic) {
    if let Some(sink) = SINK.get() {
        sink.record(event);
    }
}

pub fn flush_diagnostics() {
    if let Some(sink) = SINK.get() {
        sink.flush(Duration::from_millis(150));
    }
}

impl Diagnostic {
    pub fn process(component: &str, pid: u32, level: LogLevel, message: &str) -> Self {
        let mut event = Self::new(LogSource::Process, level, component, message);
        event.pid = pid;
        event
    }

    pub fn exited(component: &str, pid: u32, status: ExitStatus) -> Self {
        let level = if status.success() {
            LogLevel::Info
        } else {
            LogLevel::Error
        };
        let mut event = Self::process(component, pid, level, &format!("exited ({status})"));
        event.exit_code = status.code();
        event
    }
}
