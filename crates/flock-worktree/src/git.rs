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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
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

fn io_context(error: std::io::Error, action: &str, path: &Path) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("{action} at {}: {error}", path.display()))
}

fn bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = command(dir).args(args).output()
        .map_err(|e| io_context(e, "launch git", dir))?;
    checked(dir, args[0], output)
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

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    Ok(strip_windows_verbatim(path.canonicalize().map_err(|e| io_context(e, "resolve path", path))?))
}

fn text_path(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| Error::InvalidPath(path.into()))
}

fn repo_root(dir: &Path) -> Result<PathBuf> {
    let root = canonical_path(dir)?;
    let actual = git(&root, &["rev-parse", "--show-toplevel"])?;
    if canonical_path(Path::new(&actual))? != root {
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
    if canonical_path(existing)?.starts_with(root) {
        return Err(Error::InvalidPath(path));
    }
    fs::create_dir_all(parent).map_err(|e| io_context(e, "create worktree parent", parent))?;
    Ok(canonical_path(parent)?.join(path.file_name().unwrap_or_default()))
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

    let plan = cow::CopyPlan::between(root, dir);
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
        {
            match cow::clone_with_plan(&src, &dest, Some(plan)) {
                Ok(used) => {
                    if !meta.is_symlink() {
                        backend = cow::combine(backend, Some(used));
                    }
                    continue;
                }
                // A second copy through checkout-index would bypass the space check.
                Err(e) if e.kind() == ErrorKind::StorageFull => return Err(e.into()),
                Err(_) => {}
            }
        }
        fallback.extend_from_slice(raw);
        fallback.push(0);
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
    modes: BTreeMap<String, config::ArtifactPlan>,
    backend: &mut Option<Backend>,
    disk: &mut WorktreeDiskUsage,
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
    for (rel, plan) in &modes {
        let src = root.join(rel);
        let dest = dir.join(rel);
        let mode = if untracked.contains(&artifact_key(rel, fold_case)) {
            plan.mode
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
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                        let meta = parent.symlink_metadata()?;
                        if !meta.is_dir() || cow::is_link_or_junction(&meta) {
                            return Err(Error::InvalidPath(parent));
                        }
                    }
                    Err(_) => return Err(Error::InvalidPath(parent)),
                }
            }
        }
        let usage = match mode {
            Cow => {
                *backend = cow::combine(*backend, Some(cow::clone_path(&src, &dest)?));
                let usage = cow::disk_usage(&dest)?;
                disk.include(usage);
                usage
            }
            #[cfg(windows)]
            Symlink if plan.junction => {
                cow::windows::junction(&src, &dest)?;
                // Do not walk a shared dependency tree just to size the link.
                disk.include(cow::disk_usage(&dest)?);
                WorktreeDiskUsage::default()
            }
            Symlink => {
                cow::link(&src, &dest, true)?;
                disk.include(cow::disk_usage(&dest)?);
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
    let entry = Entry {
        path: dir.into(),
        branch: Some(branch.into()),
        head_oid: oid.into(),
        locked: false,
    };
    remove_linked(root, &entry, oid, true, false)?;
    Ok(())
}

/// Create a linked checkout at the requested base. By default the branch is
/// flock/<name>. Explicit per-directory modes take priority over the request's
/// default mode, which in turn overrides the repository default.
pub fn create_worktree(
    request: impl Borrow<CreateWorktreeRequest>,
) -> Result<CreateWorktreeResult> {
    create_with_head(request.borrow()).map(|(info, _)| info)
}

/// Keep the original commit for conditional rollback if registration fails.
pub fn create_with_head(req: &CreateWorktreeRequest) -> Result<(WorktreeInfo, String)> {
    create_managed(req, None)
}

pub fn create_managed(
    req: &CreateWorktreeRequest,
    managed_id: Option<String>,
) -> Result<(WorktreeInfo, String)> {
    validate_name(&req.name)?;
    for path in &req.sparse_paths {
        config::validate_sparse_path(path.trim_end_matches('/'))?;
    }
    let root = repo_root(&req.repo_root)?;
    let (config, explicit) = WorktreeConfig::load_with_mode(&root)?;
    let branch = req
        .branch
        .clone()
        .unwrap_or_else(|| format!("flock/{}", req.name));
    branch_name(&root, &branch)?;
    let mut base = req
        .base_ref
        .clone()
        .or_else(|| config.base_ref.clone())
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
    let modes = if req.no_artifacts {
        BTreeMap::new()
    } else {
        let default: fn(&str) -> WorktreeArtifactMode = |_| WorktreeArtifactMode::Cow;
        #[cfg(windows)]
        let default = if !explicit
            && req.artifact_mode.is_none()
            && cow::windows::prefer_junctions(&root, &path)
        {
            config::windows_default
        } else {
            default
        };
        config.discover_for_create(&root, req.artifact_mode, explicit, default)?
    };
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
        // Artifacts create new, disjoint entries. Count the checkout first,
        // then add only the copies and links installed in it. Parent directory
        // metadata is excluded from disk_usage.
        let mut disk = cow::disk_usage(&path).map_err(|e| io_context(e, "measure checkout", &path))?;
        let artifacts = apply_artifacts(&root, &path, modes, &mut backend, &mut disk)?;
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
            disk,
            created_at: now(),
            ttl_secs: req.ttl_secs,
            room_id: req.room_id.clone(),
            goal_id: req.goal_id.clone(),
            session_id: req.session_id.clone(),
        };
        // Per-worktree Git administration data survives process restarts
        // without adding an untracked file or modifying the main checkout.
        let metadata = metadata_path(&path)?;
        fs::write(&metadata, serde_json::to_vec(&info)?)
            .map_err(|e| io_context(e, "write worktree metadata", &metadata))?;
        Ok(info)
    };
    let info = setup().map_err(|cause| match discard(&root, &path, &branch, &oid) {
        Ok(()) => cause,
        Err(cleanup) => Error::Cleanup {
            cause: Box::new(cause),
            cleanup: Box::new(cleanup),
        },
    })?;
    Ok((info, oid))
}

#[derive(Default)]
struct Entry {
    path: PathBuf,
    head_oid: String,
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
            if let Some(raw) = field.strip_prefix(b"HEAD ") {
                entry.head_oid = String::from_utf8_lossy(raw).into_owned();
            } else if let Some(raw) = field.strip_prefix(b"branch refs/heads/") {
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
    // A normal status may take index.lock to refresh cached stat data.
    // Another reader would mistake our own optional lock for an active edit.
    let status = command(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ])
        .output()?;
    Ok(!checked(dir, "status", status)?.is_empty())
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
    merged_with_metadata(dir, oid, base, metadata(dir)?.as_ref())
}

fn merged_with_metadata(
    dir: &Path,
    oid: &str,
    base: Option<&str>,
    recorded: Option<&WorktreeInfo>,
) -> Result<bool> {
    let name = match (recorded, base) {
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
    inspect_impl(worktree_path.as_ref(), base_ref.into(), false, None)
}

/// Listing refreshes Git state but uses the persisted creation-time byte counts.
pub fn inspect_summary(path: &Path, base_ref: &str) -> Result<WorktreeInspect> {
    inspect_impl(path, Some(base_ref), true, None)
}

fn inspect_impl(
    path: &Path,
    base_ref: Option<&str>,
    snapshot: bool,
    registered: Option<WorktreeInfo>,
) -> Result<WorktreeInspect> {
    if !path.try_exists()? {
        return Ok(WorktreeInspect::default());
    }
    let dir = repo_root(path)?;
    let branch = git(&dir, &["branch", "--show-current"])?;
    let oid = commit_id(&dir, "HEAD")?;
    let dirty = dirty(&dir)?;
    // Use one metadata snapshot for the merge target and creation totals.
    // Registered inspections already loaded it while checking identity.
    let recorded = match registered {
        Some(info) => Some(info),
        None => metadata(&dir)?,
    };
    Ok(WorktreeInspect {
        exists: true,
        dirty,
        current_branch: (!branch.is_empty()).then_some(branch),
        is_merged: merged_with_metadata(&dir, &oid, base_ref, recorded.as_ref())?,
        head_oid: Some(oid),
        disk: if snapshot {
            recorded.map(|info| info.disk).unwrap_or_default()
        } else {
            cow::disk_usage(&dir)?
        },
    })
}

#[derive(Clone, Copy)]
pub enum MergeStrategy {
    Merge,
    FastForward,
    Squash,
}

fn squash_at(target: &Path, source: &str, into: &str) -> Result<String> {
    let original = commit_id(target, "HEAD")?;
    let check_target = || {
        if git(target, &["branch", "--show-current"])? != into
            || commit_id(target, "HEAD")? != original
        {
            return Err(Error::InvalidRef(into.into()));
        }
        Ok(())
    };
    let apply = || {
        let message = git(target, &["merge", "--squash", "--", source])?;
        if bytes(target, &["diff", "--cached", "--name-only", "-z"])?.is_empty() {
            return Ok(message);
        }
        check_target()?;
        let branch = source.strip_prefix("refs/heads/").unwrap_or(source);
        let subject = format!("Squash merge branch '{branch}' into {into}");
        git(target, &["commit", "-m", &subject])
    };
    // The target was clean on entry. Never reset a different checkout or
    // rewind a moved HEAD. --merge also refuses to overwrite unstaged edits.
    apply().map_err(|cause| {
        match check_target().and_then(|_| git(target, &["reset", "--merge", &original])) {
            Ok(_) => cause,
            Err(cleanup) => Error::Cleanup {
                cause: Box::new(cause),
                cleanup: Box::new(cleanup),
            },
        }
    })
}

fn merge_at(
    target: &Path,
    source: &str,
    into: &str,
    strategy: MergeStrategy,
) -> Result<WorktreeMergeResult> {
    let pending =
        PathBuf::from(git(target, &["rev-parse", "--absolute-git-dir"])?).join("MERGE_HEAD");
    if dirty(target)? || pending.try_exists()? {
        return Err(Error::Dirty(target.into()));
    }
    if git(target, &["branch", "--show-current"])? != into {
        return Err(Error::InvalidRef(into.into()));
    }
    let strategy = match strategy {
        MergeStrategy::Merge => "--ff",
        MergeStrategy::FastForward => "--ff-only",
        MergeStrategy::Squash => {
            let message = squash_at(target, source, into)?;
            return Ok(WorktreeMergeResult {
                merged: true,
                into_branch: into.into(),
                head_oid: commit_id(target, "HEAD")?,
                message,
            });
        }
    };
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
    let strategy = if ff_only {
        MergeStrategy::FastForward
    } else {
        MergeStrategy::Merge
    };
    merge_checked(
        worktree_path.as_ref(),
        Some(into_branch),
        strategy,
        &CheckoutGuard::default(),
    )
}

pub fn squash_merge_worktree(
    worktree_path: &Path,
    into_branch: &str,
) -> Result<WorktreeMergeResult> {
    merge_checked(
        worktree_path,
        Some(into_branch),
        MergeStrategy::Squash,
        &CheckoutGuard::default(),
    )
}

/// Resolve the target only after the source checkout matches its registration.
pub fn merge_checked(
    worktree_path: &Path,
    target: Option<&str>,
    strategy: MergeStrategy,
    guard: &CheckoutGuard,
) -> Result<WorktreeMergeResult> {
    let (_, entry, info) = linked_checkout(worktree_path, guard)?;
    let default;
    let into_branch = match target {
        Some(target) => target.trim(),
        None => {
            default = default_merge_target(&info)?;
            &default
        }
    };
    let dir = entry.path;
    branch_name(&dir, into_branch)?;
    let branch = info.branch.clone();
    if branch.is_empty() || branch == into_branch {
        return Err(Error::InvalidRef(branch));
    }
    // Merge exactly the commit just checked, even if the branch moves.
    let source = entry.head_oid;
    commit_id(&dir, &format!("refs/heads/{into_branch}"))?;
    if let Some(target) = worktrees(&dir)?
        .into_iter()
        .find(|e| e.branch.as_deref() == Some(into_branch))
    {
        return record_merge(
            &info,
            merge_at(&target.path, &source, into_branch, strategy)?,
        );
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let scratch = canonical_path(&std::env::temp_dir())?
        .join(format!("flock-merge-{}-{stamp}-{seq}", std::process::id()));
    let path = text_path(&scratch)?;
    fs::create_dir(&scratch)?;
    let add = git(&dir, &["worktree", "add", "--", path, into_branch]);
    let added = add.is_ok();
    let result = add.and_then(|_| merge_at(&scratch, &source, into_branch, strategy));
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
    // Status and ancestry checks may have taken time. Re-read Git's
    // registration at the last possible point, even on a forced removal.
    if !entry.path.symlink_metadata()?.is_dir()
        || !worktrees(primary)?.iter().skip(1).any(|live| {
            live.path == entry.path
                && !live.locked
                && live.branch == entry.branch
                && live.head_oid == oid
        })
    {
        return Err(Error::Changed(entry.path.clone()));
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
            && canonical_path(path).is_ok_and(|p| p == canonical))
}

/// Constraints supplied by a registry or by a preceding inspection. The
/// checkout's own Git metadata is checked even for legacy path-only calls.
#[derive(Debug, Default, Deserialize)]
pub struct CheckoutGuard {
    #[serde(alias = "repo_root")]
    pub expected_repo_root: Option<PathBuf>,
    #[serde(alias = "branch")]
    pub expected_branch: Option<String>,
    #[serde(alias = "head_oid")]
    pub expected_head_oid: Option<String>,
    pub expected_managed_id: Option<String>,
}

impl CheckoutGuard {
    pub fn registered(info: &WorktreeInfo, head: Option<String>) -> Self {
        Self {
            expected_repo_root: Some(info.repo_root.clone()),
            expected_branch: Some(info.branch.clone()),
            expected_head_oid: head,
            expected_managed_id: info.managed_id.clone(),
        }
    }
}

fn linked_checkout(path: &Path, guard: &CheckoutGuard) -> Result<(PathBuf, Entry, WorktreeInfo)> {
    let changed = || Error::Changed(path.into());
    if !path.symlink_metadata()?.is_dir() {
        return Err(changed());
    }
    let registered = guard.expected_repo_root.is_some() || guard.expected_branch.is_some();
    let dir = repo_root(path).map_err(|e| if registered { changed() } else { e })?;
    let Some(info) = metadata(&dir)? else {
        return Err(if registered {
            changed()
        } else {
            Error::NotLinked(dir)
        });
    };
    // An older checkout has no managed id. Still require repository and branch.
    if !same_checkout(path, &dir)
        || !same_checkout(&info.path, &dir)
        || guard
            .expected_managed_id
            .as_ref()
            .zip(info.managed_id.as_ref())
            .is_some_and(|(expected, actual)| expected != actual)
        || guard
            .expected_branch
            .as_ref()
            .is_some_and(|branch| branch != &info.branch)
        || guard
            .expected_repo_root
            .as_ref()
            .is_some_and(|root| !same_checkout(root, &info.repo_root))
    {
        return Err(changed());
    }
    // Resolve the linked entry from its recorded repository, not from a
    // replacement checkout at the same location.
    let root = repo_root(&info.repo_root)?;
    let common_dir = |at: &Path| -> Result<PathBuf> {
        let common = git(at, &["rev-parse", "--git-common-dir"])?;
        Ok(canonical_path(&at.join(common))?)
    };
    if common_dir(&root)? != common_dir(&dir)? {
        return Err(changed());
    }
    let mut entries = worktrees(&root)?.into_iter();
    let primary = entries.next().expect("worktrees returns a primary").path;
    if same_checkout(&primary, &dir) {
        return Err(Error::NotLinked(dir));
    }
    let entry = entries
        .find(|e| same_checkout(&e.path, &dir))
        .ok_or_else(changed)?;
    if entry.locked
        || entry.branch.as_ref() != Some(&info.branch)
        || guard
            .expected_head_oid
            .as_ref()
            .is_some_and(|oid| oid != &entry.head_oid)
        || git(&dir, &["branch", "--show-current"])? != info.branch
        || commit_id(&dir, "HEAD")? != entry.head_oid
    {
        return Err(changed());
    }
    Ok((primary, entry, info))
}

pub fn inspect_registered(
    path: &Path,
    base_ref: Option<&str>,
    guard: &CheckoutGuard,
) -> Result<WorktreeInspect> {
    inspect_registered_mode(path, base_ref, guard, false)
}

pub fn inspect_registered_mode(
    path: &Path,
    base_ref: Option<&str>,
    guard: &CheckoutGuard,
    snapshot: bool,
) -> Result<WorktreeInspect> {
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Ok(WorktreeInspect::default());
    }
    let (_, entry, info) = linked_checkout(path, guard)?;
    let inspect = inspect_impl(path, base_ref, snapshot, Some(info))?;
    if inspect.current_branch != entry.branch || inspect.head_oid.as_ref() != Some(&entry.head_oid)
    {
        return Err(Error::Changed(path.into()));
    }
    Ok(inspect)
}

/// Force bypasses dirty and ancestry checks only. Keeping a branch makes
/// ancestry immaterial, but Git still refuses uncommitted changes.
pub fn remove_checked(
    path: &Path,
    guard: &CheckoutGuard,
    force: bool,
    keep_branch: bool,
) -> Result<WorktreeRemoveResult> {
    let (primary, entry, _) = linked_checkout(path, guard)?;
    if !force && dirty(path)? {
        return Err(Error::Dirty(path.into()));
    }
    if !force && !keep_branch && !merged(path, &entry.head_oid, None)? {
        return Err(Error::Unmerged(path.into()));
    }
    remove_linked(&primary, &entry, &entry.head_oid, force, keep_branch)
}

pub fn remove_worktree(
    worktree_path: impl AsRef<Path>,
    force: bool,
    keep_branch: bool,
) -> Result<WorktreeRemoveResult> {
    remove_checked(
        worktree_path.as_ref(),
        &CheckoutGuard::default(),
        force,
        keep_branch,
    )
}

enum GcSource<'a> {
    Registry(&'a WorktreeInfo),
    Git { primary: &'a Path, entry: &'a Entry },
}

fn collect_checkout(
    path: &Path,
    source: GcSource<'_>,
    ttl_secs: Option<u64>,
    merged_only: bool,
    dry_run: bool,
) -> Result<Option<&'static str>> {
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        // Only an explicit registry owns a stale record to forget.
        return Ok(matches!(source, GcSource::Git { .. }).then_some("missing"));
    }
    let guard = match source {
        GcSource::Registry(info) => CheckoutGuard::registered(info, None),
        GcSource::Git { entry, .. } => CheckoutGuard {
            expected_branch: entry.branch.clone(),
            expected_head_oid: Some(entry.head_oid.clone()),
            ..Default::default()
        },
    };
    let (primary, entry, stored) = linked_checkout(path, &guard)?;
    let info = match source {
        GcSource::Registry(info) => info,
        GcSource::Git {
            primary: expected, ..
        } if expected == primary => &stored,
        GcSource::Git { .. } => return Err(Error::Changed(path.into())),
    };
    if dirty(path)? {
        return Ok(Some("dirty"));
    }
    let is_merged = merged(path, &entry.head_oid, Some(&info.base_ref))?;
    let ttl = ttl_secs.or(info.ttl_secs);
    if !is_merged && (merged_only || ttl.is_none()) {
        return Ok(Some("unmerged"));
    }
    let age = now().checked_sub(info.created_at);
    if age.is_none_or(|age| age < ttl.unwrap_or(24 * 3600)) {
        return Ok(Some(if is_merged {
            "ttl not expired"
        } else {
            "unmerged and not expired"
        }));
    }
    if !dry_run {
        remove_linked(&primary, &entry, &entry.head_oid, false, !is_merged)?;
    }
    Ok(None)
}

fn record_collection(result: &mut WorktreeGcResult, path: PathBuf, outcome: Result<Option<&str>>) {
    let reason = match outcome {
        Ok(None) if result.dry_run => return result.would_remove.push(path),
        Ok(None) => return result.removed.push(path),
        Ok(Some(reason)) => reason.to_owned(),
        Err(err) => err.to_string(),
    };
    result.skipped.push(WorktreeGcSkipped { path, reason });
}

/// Collect only the specified registry entries, potentially across repositories.
pub fn gc_registered<'a>(
    entries: impl IntoIterator<Item = &'a WorktreeInfo>,
    dry_run: bool,
    ttl_secs: Option<u64>,
    merged_only: bool,
) -> WorktreeGcResult {
    let mut result = WorktreeGcResult {
        dry_run,
        ..Default::default()
    };
    let mut prune = HashSet::new();
    for info in entries {
        let outcome = collect_checkout(
            &info.path,
            GcSource::Registry(info),
            ttl_secs,
            merged_only,
            dry_run,
        );
        if !dry_run && matches!(outcome, Ok(None)) {
            prune.insert(&info.repo_root);
        }
        record_collection(&mut result, info.path.clone(), outcome);
    }
    for root in prune {
        if root.join(".git").exists() {
            result.pruned |= git(root, &["worktree", "prune"]).is_ok();
        }
    }
    result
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
        let outcome = collect_checkout(
            &entry.path,
            GcSource::Git { primary, entry },
            ttl_secs,
            merged_only,
            dry_run,
        );
        record_collection(&mut result, entry.path.clone(), outcome);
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
        let root = canonical_path(tmp.path()).unwrap().join("repo");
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
    fn destination_error_identifies_the_parent_directory() {
        let (_tmp, root) = repo();
        let blocked = root.parent().unwrap().join("not-a-directory");
        fs::write(&blocked, b"keep").unwrap();
        let err = destination(&root, &CreateWorktreeRequest {
            path: Some(blocked.join("preview")), ..Default::default()
        }).unwrap_err();
        assert!(err.to_string().contains("not-a-directory"));
        assert_eq!(fs::read(blocked).unwrap(), b"keep");
    }

    #[test]
    fn creation_measures_each_copied_directory_once() {
        let (_tmp, root) = repo();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::write(root.join("target/debug/app"), b"payload").unwrap();
        cow::MEASURED_DIRS.take();
        let info = create_worktree(CreateWorktreeRequest {
            repo_root: root,
            name: "measure".into(),
            artifact_mode: Some(WorktreeArtifactMode::Cow),
            ..Default::default()
        })
        .unwrap();
        let visits = cow::MEASURED_DIRS.take();
        for rel in ["target", "target/debug"] {
            let dest = info.path.join(rel);
            assert_eq!(visits.iter().filter(|p| **p == dest).count(), 1, "{rel}");
        }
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
