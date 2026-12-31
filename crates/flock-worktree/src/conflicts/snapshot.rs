use super::{ChangeSources, ConflictWorktree, Result, Scan, UnknownReason, plumbing};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path},
    time::UNIX_EPOCH,
};

#[derive(PartialEq, Eq)]
pub(super) struct Blob {
    pub mode: String,
    pub oid: String,
}
pub(super) type Tree = BTreeMap<String, Blob>;

pub(super) fn tree(scan: &Scan, side: &ConflictWorktree, oid: &str) -> Result<Tree> {
    let data = scan.git(&side.path, &["ls-tree", "-r", "-z", oid])?;
    let mut entries = Tree::new();
    for record in data.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        scan.check()?;
        let (meta, name) = plumbing::text(record)?
            .split_once('\t')
            .ok_or(UnknownReason::Unsupported)?;
        let mut fields = meta.split(' ');
        let mode = fields.next().ok_or(UnknownReason::Unsupported)?;
        let oid = plumbing::oid(fields.nth(1).ok_or(UnknownReason::Unsupported)?)?;
        entries.insert(
            name.to_owned(),
            Blob {
                mode: mode.to_owned(),
                oid: oid.to_owned(),
            },
        );
    }
    Ok(entries)
}

pub(super) struct Snapshot<'a> {
    pub root: &'a Path,
    head: Tree,
    index: Tree,
    dirty: BTreeSet<String>,
    missing: BTreeSet<String>,
    untracked: BTreeSet<String>,
}

impl<'a> Snapshot<'a> {
    pub fn read(scan: &Scan, side: &'a ConflictWorktree, head: &str) -> Result<Self> {
        let mut snapshot = Self {
            root: &side.path,
            head: tree(scan, side, head)?,
            index: Tree::new(),
            dirty: BTreeSet::new(),
            missing: BTreeSet::new(),
            untracked: BTreeSet::new(),
        };
        // diff-files/status can invoke configured clean filters when checking
        // racy entries. Read the index's cached stat instead. If Git changes
        // the debug layout, reject it rather than pretending the tree is clean.
        let data = scan.git(&side.path, &["ls-files", "--stage", "-t", "--debug", "-z"])?;
        let mut rest = plumbing::text(&data)?;
        while !rest.is_empty() {
            scan.check()?;
            let (entry, tail) = rest.split_once('\0').ok_or(UnknownReason::Unsupported)?;
            let (meta, path) = entry.split_once('\t').ok_or(UnknownReason::Unsupported)?;
            let mut fields = meta.split(' ');
            let tag = fields.next();
            let mode = fields.next().ok_or(UnknownReason::Unsupported)?;
            let oid = plumbing::oid(fields.next().ok_or(UnknownReason::Unsupported)?)?;
            if fields.next() != Some("0") {
                return Err(UnknownReason::Unsupported);
            }
            let mut stats = tail.splitn(6, '\n');
            let ctime = stats.next().ok_or(UnknownReason::Unsupported)?;
            let mtime = stats.next().ok_or(UnknownReason::Unsupported)?;
            let size = stats.nth(2).ok_or(UnknownReason::Unsupported)?;
            rest = stats.next().ok_or(UnknownReason::Unsupported)?;
            if tag != Some("S") {
                match metadata(&side.path, path)? {
                    Some(info) if matches_stat(&info, ctime, mtime, size)? => {}
                    info => {
                        snapshot.dirty.insert(path.to_owned());
                        if info.is_none() {
                            snapshot.missing.insert(path.to_owned());
                        }
                    }
                }
            }
            snapshot.index.insert(
                path.to_owned(),
                Blob {
                    mode: mode.to_owned(),
                    oid: oid.to_owned(),
                },
            );
        }
        let others = scan.git(
            &side.path,
            &["ls-files", "-z", "--others", "--exclude-standard"],
        )?;
        for path in plumbing::text(&others)?.split_terminator('\0') {
            scan.check()?;
            if snapshot.untracked.len() >= 50_000 {
                return Err(UnknownReason::OutputLimit);
            }
            snapshot.untracked.insert(path.to_owned());
        }
        Ok(snapshot)
    }

    pub fn candidates<'b>(&'b self, ancestor: &'b Tree) -> BTreeSet<&'b String> {
        ancestor
            .keys()
            .chain(self.index.keys())
            .chain(self.untracked.iter())
            .filter(|path| self.changed(path, ancestor.get(*path)))
            .collect()
    }

    pub fn check_mode(&self, path: &str, old: Option<&Blob>) -> Result<()> {
        for blob in [old, self.index.get(path)].into_iter().flatten() {
            if !matches!(blob.mode.as_str(), "100644" | "100755")
                || old.is_some_and(|base| base.mode != blob.mode)
            {
                return Err(UnknownReason::Unsupported);
            }
        }
        Ok(())
    }

    pub fn has_new_copy(&self, base: &Tree, old: &Blob) -> bool {
        self.index
            .iter()
            .any(|(path, blob)| blob.oid == old.oid && !base.contains_key(path))
    }

    pub fn changed(&self, path: &str, old: Option<&Blob>) -> bool {
        self.index.get(path) != old || self.dirty.contains(path) || self.untracked.contains(path)
    }

    pub fn sources(&self, path: &str, old: Option<&Blob>) -> ChangeSources {
        ChangeSources {
            committed: self.head.get(path) != old,
            staged: self.head.get(path) != self.index.get(path),
            unstaged: self.dirty.contains(path),
            untracked: self.untracked.contains(path),
            deleted: !self.untracked.contains(path)
                && (self.missing.contains(path) || !self.index.contains_key(path)),
        }
    }

    pub fn contents(
        &self,
        scan: &Scan,
        path: &str,
        old: Option<&Blob>,
        sources: &mut ChangeSources,
    ) -> Result<Option<Vec<u8>>> {
        if sources.deleted {
            return Ok(None);
        }
        if sources.untracked {
            return read_regular(self.root, path, scan.limits.max_file_bytes, None).map(Some);
        }
        let index = self.index.get(path).ok_or(UnknownReason::Unsupported)?;
        if !sources.unstaged {
            return scan.blob(self.root, &index.oid).map(Some);
        }
        let bytes = read_regular(
            self.root,
            path,
            scan.limits.max_file_bytes,
            Some(&index.mode),
        )?;
        // An unchanged index already has the base bytes compared by the caller.
        if Some(index) != old {
            sources.unstaged = bytes != scan.blob(self.root, &index.oid)?;
        }
        Ok(Some(bytes))
    }
}

fn metadata(root: &Path, path: &str) -> Result<Option<fs::Metadata>> {
    let mut at = root.to_owned();
    let mut parts = Path::new(path).components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(UnknownReason::Unsupported);
        };
        at.push(name);
        let meta = match fs::symlink_metadata(&at) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        if parts.peek().is_none() {
            return Ok(Some(meta));
        }
        if !meta.is_dir() || meta.is_symlink() {
            return Err(UnknownReason::Unsupported);
        }
    }
    Err(UnknownReason::Unsupported)
}

fn matches_stat(info: &fs::Metadata, ctime: &str, mtime: &str, size: &str) -> Result<bool> {
    let modified = info
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| UnknownReason::Unsupported)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if ctime != format!("  ctime: {}:{}", info.ctime(), info.ctime_nsec()) {
            return Ok(false);
        }
    }
    #[cfg(not(unix))]
    let _ = ctime;
    Ok(mtime
        == format!(
            "  mtime: {}:{}",
            modified.as_secs(),
            modified.subsec_nanos()
        )
        && size
            .split_once('\t')
            .is_some_and(|(s, _)| s == format!("  size: {}", info.len())))
}

fn read_regular(root: &Path, path: &str, limit: usize, mode: Option<&str>) -> Result<Vec<u8>> {
    let meta = metadata(root, path)?.ok_or(UnknownReason::Io)?;
    if !meta.is_file() {
        return Err(UnknownReason::Unsupported);
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::MetadataExt;
        if (meta.mode() & 0o100 != 0) != (mode == "100755") {
            return Err(UnknownReason::Unsupported);
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
    if meta.len() > limit as u64 {
        return Err(UnknownReason::TooLarge);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    let file = options.open(root.join(path))?;
    if !file.metadata()?.is_file() {
        return Err(UnknownReason::Unsupported);
    }
    let mut bytes = vec![];
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(UnknownReason::TooLarge);
    }
    Ok(bytes)
}
