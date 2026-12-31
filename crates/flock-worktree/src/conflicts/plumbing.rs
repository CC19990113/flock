use super::{ConflictLimits, ConflictWorktree, Evidence, Result, UnknownReason};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

pub(super) fn text(data: &[u8]) -> Result<&str> {
    std::str::from_utf8(data).map_err(|_| UnknownReason::Unsupported)
}

pub(super) fn oid(s: &str) -> Result<&str> {
    if matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(s)
    } else {
        Err(UnknownReason::Unsupported)
    }
}

pub(super) struct Scan {
    pub limits: ConflictLimits,
    deadline: Instant,
}

impl Scan {
    pub fn new(mut limits: ConflictLimits) -> Self {
        limits.max_file_bytes = limits.max_file_bytes.min(2 * 1024 * 1024);
        limits.max_files = limits.max_files.min(256);
        Self {
            deadline: Instant::now() + limits.timeout.min(Duration::from_secs(30)),
            limits,
        }
    }

    fn remaining(&self) -> Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or(UnknownReason::Timeout)
    }

    pub fn check(&self) -> Result<()> {
        self.remaining().map(|_| ())
    }

    // All verbs and options are fixed. Drop inherited Git state, helpers, tracing,
    // network transports, and optional index updates. Never return stderr.
    fn run(&self, at: &Path, args: &[&str], cap: usize) -> Result<(i32, Vec<u8>)> {
        self.check()?;
        let mut cmd = Command::new("git");
        cmd.env_clear();
        for var in ["PATH", "SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(var) {
                cmd.env(var, value);
            }
        }
        if args.first() == Some(&"merge-file") {
            // The scratch directory may itself sit under a different checkout.
            cmd.env(
                "GIT_CEILING_DIRECTORIES",
                at.parent().ok_or(UnknownReason::Io)?,
            );
        }
        let mut child = cmd
            .current_dir(at)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NULL)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "--no-optional-locks",
                "--no-replace-objects",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                &format!("core.hooksPath={NULL}"),
                "-c",
                "gc.auto=0",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        // Drain while waiting. A full pipe must not defeat the pair deadline.
        let result = (|| {
            thread::Builder::new().spawn(move || {
                let mut data = Vec::new();
                let read = stdout.take(cap as u64 + 1).read_to_end(&mut data);
                let _ = tx.send(read.map(|_| data));
            })?;
            let data = rx
                .recv_timeout(self.remaining()?)
                .map_err(|_| UnknownReason::Timeout)??;
            if data.len() > cap {
                return Err(UnknownReason::OutputLimit);
            }
            loop {
                self.check()?;
                if let Some(status) = child.try_wait()? {
                    return Ok((status.code().ok_or(UnknownReason::Git)?, data));
                }
                thread::sleep(Duration::from_millis(1));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }

    pub fn git(&self, at: &Path, args: &[&str]) -> Result<Vec<u8>> {
        match self.run(at, args, OUTPUT_LIMIT)? {
            (0, data) => Ok(data),
            _ => Err(UnknownReason::Git),
        }
    }

    pub fn checkout(&self, side: &ConflictWorktree) -> Result<(String, PathBuf)> {
        let root = &side.path;
        let data = self.git(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
                "HEAD",
                "--symbolic-full-name",
                "HEAD",
            ],
        )?;
        let mut lines = text(&data)?.lines();
        let top = lines.next().ok_or(UnknownReason::InvalidCheckout)?;
        let common = lines.next().ok_or(UnknownReason::InvalidCheckout)?;
        let head = oid(lines.next().ok_or(UnknownReason::InvalidCheckout)?)?;
        let reference = lines.next().ok_or(UnknownReason::InvalidCheckout)?;
        if lines.next().is_some()
            || side.worktree_id.is_empty()
            || root.canonicalize()? != Path::new(top).canonicalize()?
            || reference != format!("refs/heads/{}", side.branch)
        {
            return Err(UnknownReason::InvalidCheckout);
        }
        Ok((head.to_owned(), Path::new(common).canonicalize()?))
    }

    pub fn base(&self, at: &Path, a: &str, b: &str) -> Result<String> {
        let (code, data) = self.run(at, &["merge-base", "--all", a, b], OUTPUT_LIMIT)?;
        let mut bases = text(&data)?.lines();
        if code == 1 {
            return Err(UnknownReason::NoUniqueBase);
        }
        if code != 0 {
            return Err(UnknownReason::Git);
        }
        let base = bases.next().ok_or(UnknownReason::NoUniqueBase)?;
        if bases.next().is_some() {
            return Err(UnknownReason::NoUniqueBase);
        }
        Ok(oid(base)?.to_owned())
    }

    // Never run a project merge driver, filter, or content conversion.
    pub fn check_attributes(&self, at: &Path, path: &str) -> Result<()> {
        let data = self.git(
            at,
            &[
                "check-attr",
                "-z",
                "merge",
                "filter",
                "working-tree-encoding",
                "ident",
                "text",
                "--",
                path,
            ],
        )?;
        let mut fields = text(&data)?.split_terminator('\0');
        while let Some(name) = fields.next() {
            if name != path {
                return Err(UnknownReason::Unsupported);
            }
            match (fields.next(), fields.next()) {
                (_, Some("unspecified"))
                | (Some("merge"), Some("set" | "text"))
                | (Some("text"), Some("auto" | "set")) => {}
                _ => return Err(UnknownReason::Unsupported),
            }
        }
        Ok(())
    }

    pub fn blob(&self, at: &Path, id: &str) -> Result<Vec<u8>> {
        let size = self.git(at, &["cat-file", "-s", id])?;
        if text(&size)?
            .trim()
            .parse::<usize>()
            .map_err(|_| UnknownReason::Git)?
            > self.limits.max_file_bytes
        {
            return Err(UnknownReason::TooLarge);
        }
        match self.run(at, &["cat-file", "blob", id], self.limits.max_file_bytes)? {
            (0, data) => Ok(data),
            _ => Err(UnknownReason::Git),
        }
    }

    pub fn merge(&self, parts: [Vec<u8>; 3], roots: [&Path; 3]) -> Result<Evidence> {
        let scratch = Scratch::create(roots)?;
        for (name, data) in NAMES.into_iter().zip(parts) {
            self.check()?;
            fs::File::create_new(scratch.0.join(name))?.write_all(&data)?;
        }
        let (code, _) = self.run(
            &scratch.0,
            &["merge-file", "-p", "-q", "ours", "base", "theirs"],
            OUTPUT_LIMIT,
        )?;
        match code {
            0 => Ok(Evidence::CleanMerge),
            // Git reports the count of conflict hunks, capped at 127.
            1..=127 => Ok(Evidence::ContentConflict),
            _ => Err(UnknownReason::Git),
        }
    }
}

// merge-file -p uses the built-in three-way algorithm without invoking merge
// drivers, touching a source index, or materializing objects in the repository.
const NAMES: [&str; 3] = ["ours", "base", "theirs"];
struct Scratch(PathBuf);

impl Scratch {
    fn create(roots: [&Path; 3]) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = std::env::temp_dir().canonicalize()?;
        let common = roots[2];
        if common.ends_with(".git") && common.parent().is_some_and(|main| parent.starts_with(main))
        {
            return Err(UnknownReason::Io);
        }
        for root in roots {
            if parent.starts_with(root.canonicalize()?) {
                return Err(UnknownReason::Io);
            }
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        for _ in 0..8 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("flock-merge-{}-{n}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(UnknownReason::Io)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for name in NAMES {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}
