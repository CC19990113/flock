use crate::{WorktreeCowBackend as Backend, WorktreeError as Error, *};
use std::{
    borrow::{Borrow, Cow},
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{ErrorKind, Write},
    path::Path,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

fn checked(dir: &Path, op: &str, out: Output) -> Result<Vec<u8>> {
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(Error::Git {
            command: op.into(),
            path: dir.into(),
            message: format!("{} {} ({})", stderr.trim(), stdout.trim(), out.status),
        });
    }
    Ok(out.stdout)
}

fn bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    checked(dir, args[0], command(dir).args(args).output()?)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = bytes(dir, args)?;
    Ok(String::from_utf8_lossy(&output)
        .trim_end_matches('\n')
        .to_owned())
}

fn path_from_bytes(raw: &[u8]) -> Result<&Path> {
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        Ok(Path::new(OsStr::from_bytes(raw)))
    }
    #[cfg(not(unix))]
    {
        Ok(Path::new(std::str::from_utf8(raw).map_err(|_| {
            Error::InvalidPath(String::from_utf8_lossy(raw).as_ref().into())
        })?))
    }
}

fn text_path(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error::InvalidPath(path.into()))
}

fn repo_root(dir: &Path) -> Result<PathBuf> {
    let root = dir.canonicalize()?;
    let actual = git(&root, &["rev-parse", "--show-toplevel"])?;
    if Path::new(&actual).canonicalize()? != root {
        return Err(Error::InvalidPath(root));
    }
    Ok(root)
}

fn destination(root: &Path, req: &CreateWorktreeRequest) -> Result<PathBuf> {
    let path = match &req.path {
        Some(path) => std::path::absolute(path)?,
        None => root
            .parent()
            .ok_or_else(|| Error::InvalidPath(root.into()))?
            .join(".flock-worktrees")
            .join(root.file_name().unwrap_or_default())
            .join(&req.name),
    };
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
        || path.symlink_metadata().is_ok()
    {
        return Err(Error::InvalidPath(path));
    }
    let parent = path
        .parent()
        .ok_or_else(|| Error::InvalidPath(path.clone()))?;
    let existing = parent
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| Error::InvalidPath(path.clone()))?;
    if existing.canonicalize()?.starts_with(root) {
        return Err(Error::InvalidPath(path));
    }
    fs::create_dir_all(parent)?;
    Ok(parent
        .canonicalize()?
        .join(path.file_name().unwrap_or_default()))
}

fn commit_id(dir: &Path, reference: &str) -> Result<String> {
    if reference.is_empty() || reference.starts_with('-') || reference.contains('\0') {
        return Err(Error::InvalidRef(reference.into()));
    }
    // :/pattern already searches commits. A peel suffix would become part of the regex.
    if reference.starts_with(":/") {
        return git(
            dir,
            &["rev-parse", "--verify", "--end-of-options", reference],
        );
    }
    git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )
}

fn local_target(dir: &Path, base: &str) -> Option<String> {
    let name = base.strip_prefix("refs/heads/").unwrap_or(base);
    let full = format!("refs/heads/{name}");
    let resolved = git(
        dir,
        &[
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--end-of-options",
            base,
        ],
    )
    .ok()?;
    (resolved == full).then(|| name.to_owned())
}

fn relative_base(reference: &str) -> bool {
    reference.contains(['~', '^', '@', ':'])
}

fn branch_name(dir: &Path, name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains('\0')
        || git(dir, &["check-ref-format", "--branch", name])? != name
    {
        return Err(Error::InvalidRef(name.into()));
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn metadata_path(dir: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(dir, &["rev-parse", "--absolute-git-dir"])?).join("flock-worktree.json"))
}

fn records(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|&c| c == 0).filter(|r| !r.is_empty())
}

/// In porcelain v1 -z the destination comes first and the original name
/// follows as a separate NUL-delimited record, without quoting or an arrow.
fn dirty_paths(data: &[u8]) -> HashSet<&[u8]> {
    let mut paths = HashSet::new();
    let mut items = records(data);
    while let Some(item) = items.next() {
        if let Some(path) = item.get(3..) {
            paths.insert(path);
            if item[..2].iter().any(|c| matches!(c, b'R' | b'C'))
                && let Some(old) = items.next()
            {
                paths.insert(old);
            }
        }
    }
    paths
}

// Cone mode always adds sibling files above the selected directory. Anchored
// non-cone patterns make both file and directory requests literal and exact.
fn sparse_checkout(dir: &Path, paths: &[String]) -> Result<()> {
    let patterns: Vec<_> = paths
        .iter()
        .map(|path| {
            let mut pattern = String::from("/");
            for (index, c) in path.trim_end_matches('/').chars().enumerate() {
                // Escape every space, including each space in a trailing run.
                if matches!(c, '\\' | '*' | '?' | '[' | ']' | ' ')
                    || (index == 0 && matches!(c, '!' | '#'))
                {
                    pattern.push('\\');
                }
                pattern.push(c);
            }
            pattern
        })
        .collect();
    git(dir, &["sparse-checkout", "init", "--no-cone"])?;
    let mut args = vec!["sparse-checkout", "set", "--no-cone", "--"];
    args.extend(patterns.iter().map(String::as_str));
    git(dir, &args)?;
    git(dir, &["checkout", "--force"])?;
    Ok(())
}

fn checkout_index(dir: &Path, paths: &[u8]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut child = command(dir)
        .args(["checkout-index", "-f", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().expect("piped stdin");
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(paths));
        checked(dir, "checkout-index", child.wait_with_output()?)?;
        writer.join().expect("checkout input writer")?;
        Ok(())
    })
}

/// Match both mode and object ID against the destination's own index. A
/// clean file on the source branch may differ from the requested base.
fn checkout(root: &Path, dir: &Path) -> Result<Option<Backend>> {
    git(dir, &["read-tree", "--no-sparse-checkout", "HEAD"])?;
    let status = bytes(
        root,
        &["status", "--porcelain=v1", "-z", "--untracked-files=no"],
    )?;
    let dirty = dirty_paths(&status);
    let source = bytes(root, &["ls-files", "--stage", "-v", "-z"])?;
    let clean: HashMap<_, _> = records(&source)
        .filter_map(|line| {
            // Lowercase entries are assume-unchanged. S marks skip-worktree.
            let entry = line.strip_prefix(b"H ")?;
            let tab = entry.iter().position(|&c| c == b'\t')?;
            let path = &entry[tab + 1..];
            (!dirty.contains(path)).then_some((path, &entry[..tab]))
        })
        .collect();

    let mut fallback = Vec::new();
    let mut backend = None;
    for entry in records(&bytes(dir, &["ls-files", "--stage", "-z"])?) {
        let tab = entry
            .iter()
            .position(|&c| c == b'\t')
            .expect("git stage delimiter");
        let (stage, raw) = (&entry[..tab], &entry[tab + 1..]);
        let rel = path_from_bytes(raw)?;
        let dest = dir.join(rel);
        if stage.starts_with(b"160000 ") {
            fs::create_dir_all(dest)?;
            continue;
        }
        let src = root.join(rel);
        if clean.get(raw) == Some(&stage)
            && config::real_dir(root, rel.parent().unwrap_or(Path::new("")))?
            && let Ok(meta) = src.symlink_metadata()
            && ((stage.starts_with(b"120000 ") && meta.is_symlink())
                || (stage.starts_with(b"100") && meta.is_file()))
            && let Ok(used) = cow::clone_path(&src, &dest)
        {
            if !meta.is_symlink() {
                backend = cow::combine(backend, Some(used));
            }
        } else {
            fallback.extend_from_slice(raw);
            fallback.push(0);
        }
    }
    checkout_index(dir, &fallback)?;
    git(dir, &["update-index", "-q", "--refresh"])?;
    // Catch a source edit between status and clone before exposing the tree.
    let changed = bytes(dir, &["diff-files", "--name-only", "-z"])?;
    if !changed.is_empty() {
        checkout_index(dir, &changed)?;
        git(dir, &["update-index", "-q", "--refresh"])?;
    }
    Ok(backend)
}

fn artifact_key(name: &str, fold_case: bool) -> Cow<'_, str> {
    if fold_case {
        Cow::Owned(name.to_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

// A tracked directory is part of the checkout, never a source of build
// artifacts. Include staged deletions and paths omitted by sparse checkout.
fn apply_artifacts(
    root: &Path,
    dir: &Path,
    modes: BTreeMap<String, WorktreeArtifactMode>,
    backend: &mut Option<Backend>,
) -> Result<Vec<WorktreeArtifactRecord>> {
    use WorktreeArtifactMode::*;
    if modes.is_empty() {
        return Ok(Vec::new());
    }
    // Both checkouts have a .git entry. Probe the volumes, not the OS or
    // core.ignorecase, since the destination may be on another filesystem.
    let fold_case = root.join(".GIT").try_exists()? || dir.join(".GIT").try_exists()?;
    let mut untracked: HashSet<_> = modes
        .keys()
        .map(|rel| artifact_key(rel, fold_case))
        .collect();
    for repo in [root, dir] {
        for raw in records(&bytes(repo, &["ls-files", "-z", "--with-tree=HEAD"])?) {
            for ancestor in path_from_bytes(raw)?.ancestors() {
                if let Some(name) = ancestor.to_str() {
                    untracked.remove(artifact_key(name, fold_case).as_ref());
                }
            }
        }
    }
    let mut artifacts = Vec::new();
    for (rel, &requested) in &modes {
        let src = root.join(rel);
        let dest = dir.join(rel);
        let mode = if untracked.contains(&artifact_key(rel, fold_case)) {
            requested
        } else {
            Skip
        };
        if matches!(mode, Cow | Symlink) {
            // Never traverse a symlink installed by Git on a different base.
            let mut parent = dir.to_owned();
            for part in Path::new(rel).parent().unwrap_or(Path::new("")) {
                parent.push(part);
                match fs::create_dir(&parent) {
                    Ok(()) => {}
                    Err(e)
                        if e.kind() == ErrorKind::AlreadyExists
                            && parent.symlink_metadata()?.is_dir() => {}
                    Err(_) => return Err(Error::InvalidPath(parent)),
                }
            }
        }
        let usage = match mode {
            Cow => {
                *backend = cow::combine(*backend, Some(cow::clone_path(&src, &dest)?));
                cow::disk_usage(&dest)?
            }
            Symlink => {
                cow::link(&src, &dest, true)?;
                cow::disk_usage(&src)?
            }
            Shared => cow::disk_usage(&src)?,
            Skip => WorktreeDiskUsage::default(),
        };
        artifacts.push(WorktreeArtifactRecord {
            rel_path: rel.clone(),
            mode,
            logical_bytes: usage.logical_bytes,
            physical_bytes: usage.physical_bytes,
        });
    }
    Ok(artifacts)
}

fn discard(root: &Path, dir: &Path, branch: &str, oid: &str) -> Result<()> {
    git(
        root,
        &["worktree", "remove", "--force", "--", text_path(dir)?],
    )?;
    git(
        root,
        &["update-ref", "-d", &format!("refs/heads/{branch}"), oid],
    )?;
    Ok(())
}

/// Create a linked checkout at the requested base. By default the branch is
/// flock/<name>. Explicit per-directory modes take priority over the request's
/// default mode, which in turn overrides the repository default.
pub fn create_worktree(
    request: impl Borrow<CreateWorktreeRequest>,
) -> Result<CreateWorktreeResult> {
    create_managed(request.borrow(), None)
}

pub fn create_managed(
    req: &CreateWorktreeRequest,
    managed_id: Option<String>,
) -> Result<WorktreeInfo> {
    validate_name(&req.name)?;
    for path in &req.sparse_paths {
        config::validate_sparse_path(path.trim_end_matches('/'))?;
    }
    let root = repo_root(&req.repo_root)?;
    let mut config = WorktreeConfig::load(&root)?;
    if let Some(mode) = req.artifact_mode {
        config.artifact_mode = mode;
    }
    let modes = if req.no_artifacts {
        BTreeMap::new()
    } else {
        config.discover(&root)?
    };
    let branch = req
        .branch
        .clone()
        .unwrap_or_else(|| format!("flock/{}", req.name));
    branch_name(&root, &branch)?;
    let mut base = req
        .base_ref
        .clone()
        .or(config.base_ref)
        .unwrap_or_else(|| "HEAD".into());
    let oid = commit_id(&root, &base)?;
    if base == "HEAD" {
        base = git(&root, &["branch", "--show-current"])?;
    }
    if base.is_empty() || relative_base(&base) {
        base = oid.clone();
    }
    let merge_target = local_target(&root, &base);
    let path = destination(&root, req)?;
    git(
        &root,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "-b",
            &branch,
            "--",
            text_path(&path)?,
            &oid,
        ],
    )?;
    let setup = || -> Result<WorktreeInfo> {
        let mut backend = if req.sparse_paths.is_empty() {
            checkout(&root, &path)?
        } else {
            sparse_checkout(&path, &req.sparse_paths)?;
            None
        };
        let artifacts = apply_artifacts(&root, &path, modes, &mut backend)?;
        let info = WorktreeInfo {
            repo_root: root.clone(),
            name: req.name.clone(),
            path: path.clone(),
            branch: branch.clone(),
            base_ref: base,
            base_oid: Some(oid.clone()),
            merge_target,
            managed_id,
            cow_backend: backend.unwrap_or(Backend::FallbackCopy),
            sparse_paths: req.sparse_paths.clone(),
            artifacts,
            disk: cow::disk_usage(&path)?,
            created_at: now(),
            ttl_secs: req.ttl_secs,
            room_id: req.room_id.clone(),
            goal_id: req.goal_id.clone(),
            session_id: req.session_id.clone(),
        };
        // Per-worktree Git administration data survives process restarts
        // without adding an untracked file or modifying the main checkout.
        fs::write(metadata_path(&path)?, serde_json::to_vec(&info)?)?;
        Ok(info)
    };
    setup().map_err(|cause| match discard(&root, &path, &branch, &oid) {
        Ok(()) => cause,
        Err(cleanup) => Error::Cleanup {
            cause: Box::new(cause),
            cleanup: Box::new(cleanup),
        },
    })
}

#[derive(Default)]
struct Entry {
    path: PathBuf,
    branch: Option<String>,
    locked: bool,
}

// The main checkout is first. -z keeps names with spaces and newlines intact.
fn worktrees(dir: &Path) -> Result<Vec<Entry>> {
    let data = bytes(dir, &["worktree", "list", "--porcelain", "-z"])?;
    let mut entries = Vec::new();
    for field in records(&data) {
        if let Some(raw) = field.strip_prefix(b"worktree ") {
            entries.push(Entry {
                path: path_from_bytes(raw)?.to_owned(),
                ..Entry::default()
            });
        } else if let Some(entry) = entries.last_mut() {
            if let Some(raw) = field.strip_prefix(b"branch refs/heads/") {
                entry.branch = Some(String::from_utf8_lossy(raw).into_owned());
            } else if field == b"locked" || field.starts_with(b"locked ") {
                entry.locked = true;
            }
        }
    }
    if entries.is_empty() {
        return Err(Error::InvalidPath(dir.into()));
    }
    Ok(entries)
}

fn metadata(dir: &Path) -> Result<Option<WorktreeInfo>> {
    match fs::read(metadata_path(dir)?) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn dirty(dir: &Path) -> Result<bool> {
    let admin = PathBuf::from(git(dir, &["rev-parse", "--absolute-git-dir"])?);
    for operation in [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_START",
        "index.lock",
    ] {
        if admin.join(operation).try_exists()? {
            return Ok(true);
        }
    }
    Ok(!bytes(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty())
}

fn is_ancestor(dir: &Path, oid: &str, base: &str) -> Result<bool> {
    let result = command(dir)
        .args(["merge-base", "--is-ancestor", oid, base])
        .output()?;
    if result.status.code() == Some(1) {
        return Ok(false);
    }
    checked(dir, "merge-base", result)?;
    Ok(true)
}

fn merged(dir: &Path, oid: &str, base: Option<&str>) -> Result<bool> {
    let recorded = metadata(dir)?;
    let name = match (&recorded, base) {
        (Some(info), requested)
            if requested.is_none()
                || requested == Some("HEAD")
                || requested == Some(info.base_ref.as_str()) =>
        {
            if let Some(target) = &info.merge_target {
                let tip = commit_id(dir, &format!("refs/heads/{target}"))?;
                return is_ancestor(dir, oid, &tip);
            }
            info.base_ref.as_str()
        }
        (_, name) => name.unwrap_or("HEAD"),
    };
    // Legacy metadata and explicit overrides can still contain e.g. @ or HEAD~0.
    // Never resolve those against the linked checkout being considered for removal.
    let target = if name == "HEAD" || relative_base(name) {
        let primary = &worktrees(dir)?[0].path;
        let target = commit_id(primary, name)?;
        // :/ searches every ref, including the branch being removed. Without a
        // pinned OID, only trust matches reachable from the primary checkout.
        if name.starts_with(":/") && !is_ancestor(dir, &target, &commit_id(primary, "HEAD")?)? {
            return Ok(false);
        }
        target
    } else {
        commit_id(dir, name)?
    };
    is_ancestor(dir, oid, &target)
}

/// A missing path is a successful inspection with exists=false. None or
/// "HEAD" compares to the recorded base, falling back to the primary HEAD.
pub fn inspect_worktree<'a>(
    worktree_path: impl AsRef<Path>,
    base_ref: impl Into<Option<&'a str>>,
) -> Result<WorktreeInspect> {
    inspect_impl(worktree_path.as_ref(), base_ref.into(), false)
}

/// Listing refreshes Git state but uses the persisted creation-time byte counts.
pub fn inspect_summary(path: &Path, base_ref: &str) -> Result<WorktreeInspect> {
    inspect_impl(path, Some(base_ref), true)
}

fn inspect_impl(path: &Path, base_ref: Option<&str>, snapshot: bool) -> Result<WorktreeInspect> {
    if !path.try_exists()? {
        return Ok(WorktreeInspect::default());
    }
    let dir = repo_root(path)?;
    let branch = git(&dir, &["branch", "--show-current"])?;
    let oid = commit_id(&dir, "HEAD")?;
    Ok(WorktreeInspect {
        exists: true,
        dirty: dirty(&dir)?,
        current_branch: (!branch.is_empty()).then_some(branch),
        is_merged: merged(&dir, &oid, base_ref)?,
        head_oid: Some(oid),
        disk: if snapshot {
            metadata(&dir)?.map(|info| info.disk).unwrap_or_default()
        } else {
            cow::disk_usage(&dir)?
        },
    })
}

fn merge_at(target: &Path, source: &str, into: &str, ff_only: bool) -> Result<WorktreeMergeResult> {
    let pending =
        PathBuf::from(git(target, &["rev-parse", "--absolute-git-dir"])?).join("MERGE_HEAD");
    if dirty(target)? || pending.try_exists()? {
        return Err(Error::Dirty(target.into()));
    }
    if git(target, &["branch", "--show-current"])? != into {
        return Err(Error::InvalidRef(into.into()));
    }
    let strategy = if ff_only { "--ff-only" } else { "--ff" };
    let message = git(
        target,
        &["merge", strategy, "--commit", "--no-edit", "--", source],
    );
    if pending.try_exists()? {
        let cause = message.err().unwrap_or_else(|| Error::Git {
            command: "merge".into(),
            path: target.into(),
            message: "merge left an uncommitted MERGE_HEAD".into(),
        });
        return match git(target, &["merge", "--abort"]) {
            Ok(_) => Err(cause),
            Err(cleanup) => Err(Error::Cleanup {
                cause: Box::new(cause),
                cleanup: Box::new(cleanup),
            }),
        };
    }
    let message = message?;
    Ok(WorktreeMergeResult {
        merged: true,
        into_branch: into.into(),
        head_oid: commit_id(target, "HEAD")?,
        message,
    })
}

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

fn cleanup_scratch(dir: &Path, scratch: &Path, added: bool) -> Result<()> {
    // A failed post-checkout hook can leave a registered worktree even
    // though add returned an error. Only delete the directory we reserved.
    if added
        || worktrees(dir)?
            .iter()
            .skip(1)
            .any(|e| same_checkout(&e.path, scratch))
    {
        git(
            dir,
            &["worktree", "remove", "--force", "--", text_path(scratch)?],
        )?;
    } else if scratch.try_exists()? {
        fs::remove_dir_all(scratch)?;
    }
    Ok(())
}

// Re-read Git state on each mutation. A path alone is not an identity.
fn managed_checkout(path: &Path) -> Result<(PathBuf, Entry, WorktreeInfo)> {
    let dir = repo_root(path)?;
    if !same_checkout(path, &dir) {
        return Err(Error::InvalidPath(path.into()));
    }
    let mut entries = worktrees(&dir)?.into_iter();
    let primary = entries.next().expect("nonempty git worktree list").path;
    let entry = entries
        .find(|e| same_checkout(&e.path, &dir))
        .ok_or_else(|| Error::NotLinked(dir.clone()))?;
    let info = metadata(&dir)?.ok_or_else(|| Error::NotLinked(dir.clone()))?;
    if !same_checkout(&info.path, &dir) || entry.branch.as_ref() != Some(&info.branch) {
        return Err(Error::InvalidPath(dir));
    }
    Ok((primary, entry, info))
}

fn writable_checkout(path: &Path) -> Result<(PathBuf, Entry, WorktreeInfo)> {
    let (primary, entry, info) = managed_checkout(path)?;
    if entry.locked {
        return Err(Error::Git {
            command: "worktree".into(),
            path: entry.path,
            message: "locked".into(),
        });
    }
    Ok((primary, entry, info))
}

/// Cross-check persistent Hub ownership against Git's per-checkout record.
/// Old metadata has no Hub id. Its repository, path and branch must still match.
pub fn verify_record(path: &Path, repo: &Path, branch: &str, id: &str) -> Result<WorktreeInfo> {
    let (_, _, info) = managed_checkout(path)?;
    let common = |dir: &Path| -> Result<PathBuf> {
        Ok(PathBuf::from(git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?)
        .canonicalize()?)
    };
    if info.branch != branch
        || info.repo_root != repo
        || info
            .managed_id
            .as_deref()
            .is_some_and(|current| current != id)
        || common(repo)? != common(path)?
    {
        return Err(Error::InvalidPath(path.into()));
    }
    Ok(info)
}

pub fn default_merge_target(info: &WorktreeInfo) -> Result<String> {
    info.merge_target
        .clone()
        .or_else(|| {
            if info.base_oid.is_none() {
                local_target(&info.path, &info.base_ref)
            } else {
                None
            }
        })
        .ok_or_else(|| Error::InvalidRef("a local into_branch is required for this base".into()))
}

fn record_merge(info: &WorktreeInfo, result: WorktreeMergeResult) -> Result<WorktreeMergeResult> {
    if info.merge_target.is_none() && default_merge_target(info).is_err() {
        let mut updated = info.clone();
        updated.merge_target = Some(result.into_branch.clone());
        let path = metadata_path(&info.path)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(&updated)?)?;
        fs::rename(tmp, path)?;
    }
    Ok(result)
}

/// Merge committed changes in the branch's existing checkout, or create a
/// temporary linked checkout for an inactive target. Never switch the primary.
pub fn merge_worktree(
    worktree_path: impl AsRef<Path>,
    into_branch: &str,
    ff_only: bool,
) -> Result<WorktreeMergeResult> {
    let (_, entry, info) = writable_checkout(worktree_path.as_ref())?;
    let dir = entry.path;
    branch_name(&dir, into_branch)?;
    let branch = info.branch.clone();
    if branch.is_empty() || branch == into_branch {
        return Err(Error::InvalidRef(branch));
    }
    let source = format!("refs/heads/{branch}");
    commit_id(&dir, &format!("refs/heads/{into_branch}"))?;
    if let Some(target) = worktrees(&dir)?
        .into_iter()
        .find(|e| e.branch.as_deref() == Some(into_branch))
    {
        return record_merge(
            &info,
            merge_at(&target.path, &source, into_branch, ff_only)?,
        );
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let scratch = std::env::temp_dir()
        .canonicalize()?
        .join(format!("flock-merge-{}-{stamp}-{seq}", std::process::id()));
    let path = text_path(&scratch)?;
    fs::create_dir(&scratch)?;
    let add = git(&dir, &["worktree", "add", "--", path, into_branch]);
    let added = add.is_ok();
    let result = add.and_then(|_| merge_at(&scratch, &source, into_branch, ff_only));
    let cleanup = cleanup_scratch(&dir, &scratch, added);
    match (result, cleanup) {
        (Err(cause), Err(cleanup)) => Err(Error::Cleanup {
            cause: Box::new(cause),
            cleanup: Box::new(cleanup),
        }),
        (Ok(_), Err(e)) => Err(e),
        (result, Ok(_)) => record_merge(&info, result?),
    }
}

fn remove_linked(
    primary: &Path,
    entry: &Entry,
    oid: &str,
    force: bool,
    keep_branch: bool,
) -> Result<WorktreeRemoveResult> {
    if git(&entry.path, &["branch", "--show-current"])?
        != entry.branch.as_deref().unwrap_or_default()
        || commit_id(&entry.path, "HEAD")? != oid
    {
        return Err(Error::InvalidPath(entry.path.clone()));
    }
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.extend(["--", text_path(&entry.path)?]);
    git(primary, &args)?;
    let mut branch_deleted = false;
    if !keep_branch && let Some(branch) = &entry.branch {
        // Never delete a ref that moved since checking its ancestry, or one
        // still in use by a second linked checkout.
        if !worktrees(primary)?
            .iter()
            .any(|other| other.branch.as_ref() == Some(branch))
        {
            git(
                primary,
                &["update-ref", "-d", &format!("refs/heads/{branch}"), oid],
            )?;
            branch_deleted = true;
        }
    }
    Ok(WorktreeRemoveResult {
        removed: true,
        path: entry.path.clone(),
        branch: entry.branch.clone(),
        branch_deleted,
    })
}

// Accept equivalent parent aliases (e.g. /var and /private/var), never a
// replacement symlink at the checkout itself or two failed resolutions.
fn same_checkout(path: &Path, canonical: &Path) -> bool {
    path == canonical
        || (path.symlink_metadata().is_ok_and(|m| m.is_dir())
            && path.canonicalize().is_ok_and(|p| p == canonical))
}

/// Remove a registered linked checkout. Force bypasses dirty and ancestry
/// checks, but never removes the primary checkout or overrides a Git lock.
pub fn remove_worktree(
    worktree_path: impl AsRef<Path>,
    force: bool,
    keep_branch: bool,
) -> Result<WorktreeRemoveResult> {
    let (primary, entry, _) = writable_checkout(worktree_path.as_ref())?;
    let dir = entry.path.clone();
    if !force && dirty(&dir)? {
        return Err(Error::Dirty(dir));
    }
    let oid = commit_id(&dir, "HEAD")?;
    if !force && !merged(&dir, &oid, None)? {
        return Err(Error::Unmerged(dir));
    }
    remove_linked(&primary, &entry, &oid, force, keep_branch)
}

enum GcAction {
    Skip(&'static str),
    Remove { oid: String, keep_branch: bool },
}

fn gc_action(
    entry: &Entry,
    primary: &Path,
    ttl_secs: Option<u64>,
    merged_only: bool,
) -> Result<GcAction> {
    let dir = &entry.path;
    if entry.locked {
        return Ok(GcAction::Skip("locked"));
    }
    if !dir.try_exists()? {
        return Ok(GcAction::Skip("missing"));
    }
    let canonical = repo_root(dir)?;
    if !same_checkout(dir, &canonical) || same_checkout(primary, &canonical) {
        return Ok(GcAction::Skip("path changed"));
    }
    let Some(info) = metadata(dir)? else {
        return Ok(GcAction::Skip("unmanaged"));
    };
    if !same_checkout(&info.path, &canonical) || Some(&info.branch) != entry.branch.as_ref() {
        return Ok(GcAction::Skip("path or branch changed"));
    }
    if dirty(dir)? {
        return Ok(GcAction::Skip("dirty"));
    }
    let oid = commit_id(dir, "HEAD")?;
    let is_merged = merged(dir, &oid, Some(&info.base_ref))?;
    let ttl = ttl_secs.or(info.ttl_secs);
    if !is_merged && (merged_only || ttl.is_none()) {
        return Ok(GcAction::Skip("unmerged"));
    }
    if now().saturating_sub(info.created_at) < ttl.unwrap_or(24 * 3600) {
        return Ok(GcAction::Skip(if is_merged {
            "ttl not expired"
        } else {
            "unmerged and not expired"
        }));
    }
    Ok(GcAction::Remove {
        oid,
        keep_branch: !is_merged,
    })
}

/// Use the same decision for previews, Hub/MCP and repository collection.
/// A successful None means selected. Expiry never deletes an unmerged branch.
fn collect_entry(
    entry: &Entry,
    primary: &Path,
    dry_run: bool,
    ttl: Option<u64>,
    merged_only: bool,
) -> Result<Option<&'static str>> {
    match gc_action(entry, primary, ttl, merged_only)? {
        GcAction::Skip(reason) => Ok(Some(reason)),
        GcAction::Remove { oid, keep_branch } => {
            if !dry_run {
                remove_linked(primary, entry, &oid, false, keep_branch)?;
            }
            Ok(None)
        }
    }
}

/// Only collect the specified checkout, never other trees owned by another Hub.
pub fn collect_managed(
    path: &Path,
    dry_run: bool,
    ttl: Option<u64>,
    merged_only: bool,
) -> Result<Option<&'static str>> {
    let (primary, entry, _) = managed_checkout(path)?;
    collect_entry(&entry, &primary, dry_run, ttl, merged_only)
}

/// Without an explicit TTL, keep unmerged work and give merged work 24 hours.
pub fn gc_worktrees(
    repo_root: Option<&Path>,
    dry_run: bool,
    ttl_secs: Option<u64>,
    merged_only: bool,
) -> Result<WorktreeGcResult> {
    let dir = repo_root.unwrap_or(Path::new("."));
    let entries = worktrees(dir)?;
    let primary = &entries[0].path;
    let mut result = WorktreeGcResult {
        dry_run,
        ..Default::default()
    };
    for entry in &entries[1..] {
        let path = entry.path.clone();
        let reason = match collect_entry(entry, primary, dry_run, ttl_secs, merged_only) {
            Ok(Some(reason)) => reason.to_owned(),
            Err(e) => e.to_string(),
            Ok(None) => {
                if dry_run {
                    result.would_remove.push(path);
                } else {
                    result.removed.push(path);
                }
                continue;
            }
        };
        result.skipped.push(WorktreeGcSkipped { path, reason });
    }
    if !dry_run {
        git(primary, &["worktree", "prune"])?;
        result.pruned = true;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "main"]).unwrap();
        for (key, value) in [
            ("user.name", "Worktree Test"),
            ("user.email", "test@example.org"),
            ("commit.gpgSign", "false"),
            ("core.hooksPath", ".git/no-hooks"),
        ] {
            git(&root, &["config", key, value]).unwrap();
        }
        git(&root, &["commit", "--allow-empty", "-m", "initial"]).unwrap();
        (tmp, root)
    }

    #[test]
    fn relative_bases_are_persisted_as_the_starting_commit() {
        let (_tmp, root) = repo();
        let oid = commit_id(&root, "HEAD").unwrap();
        for (i, base) in ["HEAD~0", "HEAD^0", "@{0}", ":/initial"].iter().enumerate() {
            let info = create_worktree(CreateWorktreeRequest {
                repo_root: root.clone(),
                name: format!("pinned-{i}"),
                base_ref: Some((*base).into()),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(info.base_ref, oid, "{base}");
            assert_eq!(
                metadata(&info.path).unwrap().unwrap().base_ref,
                oid,
                "{base}"
            );
        }
    }

    #[test]
    fn relative_bases_never_follow_the_linked_head() {
        let (_tmp, root) = repo();
        let oid = commit_id(&root, "HEAD").unwrap();
        let mut info = create_worktree(CreateWorktreeRequest {
            repo_root: root.clone(),
            name: "relative".into(),
            base_ref: Some("@".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(info.base_ref, oid);
        let dir = info.path.clone();
        git(&dir, &["commit", "--allow-empty", "-m", "unmerged"]).unwrap();
        assert!(!inspect_worktree(&dir, None).unwrap().is_merged);
        // A global message search can find this worktree even from the primary.
        assert!(!inspect_worktree(&dir, ":/unmerged").unwrap().is_merged);
        // Older metadata and Hub records may still contain a relative revision.
        info.base_ref = "HEAD~0".into();
        fs::write(
            metadata_path(&dir).unwrap(),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
        assert!(!inspect_worktree(&dir, "@").unwrap().is_merged);
        assert!(matches!(
            remove_worktree(&dir, false, false),
            Err(Error::Unmerged(_))
        ));
        assert!(
            gc_worktrees(Some(&root), true, None, true)
                .unwrap()
                .would_remove
                .is_empty()
        );
    }

    #[test]
    fn tracked_artifact_case_aliases_respect_the_filesystem() {
        let (_tmp, root) = repo();
        fs::create_dir(root.join("Dist")).unwrap();
        let aliases = root.join("dist").is_dir();
        fs::write(root.join("Dist/tracked"), "tracked").unwrap();
        git(&root, &["add", "-f", "Dist/tracked"]).unwrap();
        git(&root, &["commit", "-m", "output"]).unwrap();
        git(&root, &["rm", "-r", "Dist"]).unwrap();
        fs::create_dir(root.join("dist")).unwrap();
        fs::write(root.join("dist/local"), "local").unwrap();

        let info = create_worktree(CreateWorktreeRequest {
            repo_root: root,
            name: "case".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            info.artifacts[0].mode == WorktreeArtifactMode::Skip,
            aliases
        );
        assert_eq!(info.path.join("dist/local").exists(), !aliases);
        assert_eq!(
            fs::read(info.path.join("Dist/tracked")).unwrap(),
            b"tracked"
        );
    }

    #[test]
    fn non_fast_forward_merge_commits_despite_local_options() {
        let (_tmp, root) = repo();
        let info = create_worktree(CreateWorktreeRequest {
            repo_root: root.clone(),
            name: "topic".into(),
            ..Default::default()
        })
        .unwrap();
        git(&info.path, &["commit", "--allow-empty", "-m", "topic"]).unwrap();
        git(&root, &["commit", "--allow-empty", "-m", "main"]).unwrap();
        git(&root, &["config", "merge.commit", "false"]).unwrap();
        git(
            &root,
            &["config", "branch.main.mergeOptions", "--no-commit"],
        )
        .unwrap();
        let result = merge_worktree(&info.path, "main", false).unwrap();
        assert!(result.merged);
        assert!(!root.join(".git/MERGE_HEAD").exists());
        assert_eq!(
            commit_id(&root, "HEAD^2").unwrap(),
            commit_id(&info.path, "HEAD").unwrap()
        );
    }

    #[test]
    fn porcelain_z_preserves_both_names_and_following_records() {
        let paths = dirty_paths(b"R  new name\0old\nname\0 C copy\0source\0 D missing\0");
        assert_eq!(paths.len(), 5);
        for name in ["new name", "old\nname", "copy", "source", "missing"] {
            assert!(paths.contains(name.as_bytes()));
        }
    }
}
