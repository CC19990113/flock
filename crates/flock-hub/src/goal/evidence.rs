//! Bounded evidence of work. Failure to observe a complete cycle breaks the comparison window.
use super::*;
use flock_core::GoalLoopState;
use std::path::Path;
use tokio::io::AsyncReadExt;

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NEW: usize = 128;
const IGNORED: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    ".cache",
    ".next",
    "__pycache__",
];

async fn git(root: &Path, args: &[&str], stop: Option<&str>) -> Option<Vec<u8>> {
    let mut cmd = Command::from(flock_core::subprocess::background_command("git"));
    cmd.current_dir(root)
        .args(args)
        .args(["--", "."])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for dir in IGNORED {
        cmd.arg(format!(":(exclude,glob)**/{dir}/**"));
    }
    if let Some(name) = stop {
        cmd.arg(format!(":(exclude,literal){name}"));
    }
    let mut child = cmd.spawn().ok()?;
    let mut data = Vec::new();
    child
        .stdout
        .take()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .await
        .ok()?;
    if data.len() as u64 > MAX_BYTES || !child.wait().await.ok()?.success() {
        return None;
    }
    Some(data)
}

fn field(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

async fn workspace(hash: &mut blake3::Hasher, root: &Path, stop: Option<&str>) -> Option<()> {
    for args in [
        // Two clean checkouts may contain different committed work. Include
        // the index's blob IDs without depending on commit messages or dates.
        &["ls-files", "--stage", "-z"][..],
        &["diff", "--binary", "--no-ext-diff", "--no-textconv"][..],
        &[
            "diff",
            "--cached",
            "--binary",
            "--no-ext-diff",
            "--no-textconv",
        ][..],
    ] {
        field(hash, &git(root, args, stop).await?);
    }
    let names = git(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        stop,
    )
    .await?;
    let mut remaining = MAX_BYTES;
    for (idx, bytes) in names
        .split(|c| *c == 0)
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        if idx >= MAX_NEW {
            return None;
        }
        let name = std::str::from_utf8(bytes).ok()?;
        if name.contains('\\')
            || !Path::new(name)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return None;
        }
        flock_sync::ensure_no_symlink_ancestors(root, name).ok()?;
        let path = root.join(name);
        let meta = tokio::fs::symlink_metadata(&path).await.ok()?;
        if !meta.is_file() || meta.len() > remaining || meta.len() > 1024 * 1024 {
            return None;
        }
        let mut contents = Vec::new();
        tokio::fs::File::open(&path)
            .await
            .ok()?
            .take(meta.len() + 1)
            .read_to_end(&mut contents)
            .await
            .ok()?;
        if contents.len() as u64 != meta.len() {
            return None;
        }
        remaining -= meta.len();
        field(hash, bytes);
        field(hash, &contents);
    }
    Some(())
}

fn normalized(text: &str) -> String {
    let mut clean = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.next_if_eq(&'[').is_some() {
            for b in chars.by_ref() {
                if ('@'..='~').contains(&b) {
                    break;
                }
            }
        } else {
            clean.push(c);
        }
    }
    const UNITS: &[&str] = &["ms", "us", "µs", "ns", "s", "sec", "second", "seconds", "m"];
    let punctuation = ['[', ']', '(', ')', ',', ';'];
    let mut words = clean.split_whitespace().peekable();
    let mut result = Vec::new();
    while let Some(word) = words.next() {
        let part = word.trim_matches(punctuation);
        if let Some((_, suffix)) = ["/tmp/", "/var/folders/", "\\Temp\\"]
            .iter()
            .find_map(|root| part.split_once(root))
        {
            result.push("<tmp>");
            if let Some((_, file)) = suffix.rsplit_once(['/', '\\']) {
                result.push(file);
            }
            continue;
        }
        let bytes = part.as_bytes();
        let time = bytes.first().is_some_and(u8::is_ascii_digit)
            && ((bytes.get(2) == Some(&b':') && bytes.get(5) == Some(&b':'))
                || (bytes.get(4) == Some(&b'-') && bytes.get(7) == Some(&b'-'))
                || UNITS.iter().any(|unit| {
                    part.strip_suffix(unit)
                        .is_some_and(|n| n.parse::<f64>().is_ok())
                })
                || (part.parse::<f64>().is_ok()
                    && words
                        .next_if(|unit| UNITS.contains(&unit.trim_matches(punctuation)))
                        .is_some()));
        result.push(if time { "<time>" } else { word });
    }
    result.join(" ")
}

pub(crate) async fn fingerprint(
    ws: &str,
    stop: Option<&str>,
    verification: Option<(i32, &str)>,
) -> Option<String> {
    let root = Path::new(ws);
    let mut hash = blake3::Hasher::new();
    if root
        .ancestors()
        .any(|p| p.join(".git").try_exists().unwrap_or(true))
    {
        tokio::time::timeout(Duration::from_secs(3), workspace(&mut hash, root, stop))
            .await
            .ok()??;
    } else if verification.is_none() {
        return None;
    }
    if let Some((code, stderr)) = verification {
        field(&mut hash, &code.to_le_bytes());
        field(&mut hash, normalized(stderr).as_bytes());
    }
    Some(hash.finalize().to_hex().to_string())
}

fn alternating(values: &[String]) -> bool {
    matches!(values, [..,a,b,c,d] if a==c && b==d && a!=b)
}

pub(super) fn record(run: &mut GoalLoopState, sample: Option<String>) -> Option<&'static str> {
    let width = run.config.rotation.len().max(1);
    let Some(value) = sample else {
        run.cycle_samples.clear();
        run.fingerprints.clear();
        run.stagnant_cycles = 0;
        return None;
    };
    run.cycle_samples.push(value);
    if run.cycle_samples.len() > width.max(4) {
        run.cycle_samples.remove(0);
    }
    if run.completed_rounds as usize % width != 0 || run.cycle_samples.len() < width {
        return None;
    }
    let cycle = &run.cycle_samples[run.cycle_samples.len() - width..];
    let digest = blake3::hash(cycle.join("|").as_bytes())
        .to_hex()
        .to_string();
    run.stagnant_cycles = if run.fingerprints.last() == Some(&digest) {
        run.stagnant_cycles + 1
    } else {
        0
    };
    run.fingerprints.push(digest);
    if run.fingerprints.len() > 4 {
        run.fingerprints.remove(0);
    }
    if alternating(&run.fingerprints) || (width == 2 && alternating(&run.cycle_samples)) {
        Some("oscillation")
    } else if run.stagnant_cycles >= run.config.max_stagnant_rounds {
        Some("stagnant")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_substeps_are_not_oscillation_within_the_first_cycle() {
        let mut r = GoalLoopState::default();
        r.config.rotation =
            serde_json::from_str(r#"[{"peer":"a"},{"peer":"b"},{"peer":"c"},{"peer":"d"}]"#)
                .unwrap();
        for sample in ["A", "B", "A", "B"] {
            r.completed_rounds += 1;
            assert_eq!(record(&mut r, Some(sample.into())), None);
        }
    }

    #[test]
    fn stderr_ignores_spaced_durations_but_keeps_the_failing_file() {
        let first = normalized("error /tmp/run1/src/a.rs 3.5 seconds");
        assert_eq!(first, normalized("error /tmp/run2/src/a.rs 75ms"));
        assert_ne!(first, normalized("error /tmp/run1/src/b.rs 3.5 seconds"));
    }
    #[tokio::test]
    async fn tracks_staged_untracked_and_ignores_build_noise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = root.to_str().unwrap();
        // TMP may be nested inside a checkout. Stop Git discovery at this
        // uninitialized fixture without changing process-wide environment.
        std::fs::write(root.join(".git"), "gitdir: missing").unwrap();
        assert!(fingerprint(ws, None, None).await.is_none());
        assert_eq!(
            fingerprint(
                ws,
                None,
                Some((
                    1,
                    "2026-01-01T11:23:45Z \x1b[31mbad\x1b[0m /tmp/example 12ms"
                ))
            )
            .await,
            fingerprint(ws, None, Some((1, "2026-02-02T01:23:45Z bad /tmp/test 2s"))).await
        );
        std::fs::remove_file(root.join(".git")).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .await
                .unwrap()
                .success()
        );
        let sample = || fingerprint(ws, Some("STOP"), None);
        let clean = sample().await.unwrap();
        std::fs::write(root.join("STOP"), "halt").unwrap();
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target/object"), "compiled").unwrap();
        assert_eq!(sample().await.unwrap(), clean);
        std::fs::write(root.join("work"), "one").unwrap();
        let first = sample().await.unwrap();
        assert_ne!(first, clean);
        std::fs::write(root.join("work"), "two").unwrap();
        let second = sample().await.unwrap();
        assert_ne!(first, second);
        assert!(
            Command::new("git")
                .args(["add", "work"])
                .current_dir(root)
                .status()
                .await
                .unwrap()
                .success()
        );
        assert_ne!(sample().await.unwrap(), second);
    }

    #[test]
    fn compares_whole_cycles_and_resets_on_incomplete_evidence() {
        let mut r = GoalLoopState::default();
        r.config.rotation = serde_json::from_str(r#"[{"peer":"a"},{"peer":"b"}]"#).unwrap();
        r.config.max_stagnant_rounds = 1;
        for (i, expected) in [None, None, None, Some("stagnant"), None, None, None, None]
            .into_iter()
            .enumerate()
        {
            r.completed_rounds += 1;
            assert_eq!(record(&mut r, (i != 4).then(|| "same".into())), expected);
        }
        let mut r = GoalLoopState::default();
        for (i, s) in ["A", "B", "A", "B"].into_iter().enumerate() {
            r.completed_rounds += 1;
            assert_eq!(
                record(&mut r, Some(s.to_owned())),
                (i == 3).then_some("oscillation")
            );
        }
    }
}
