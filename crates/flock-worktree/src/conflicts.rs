//! Read-only, pairwise analysis of two registered worktrees. Call off the UI thread.
//! Only relative paths and evidence leave the scanner. No snippets or Git diagnostics.
//!
//! The final working copy takes precedence over the index and HEAD. A change
//! restored to its merge-base bytes clears the warning. Evidence is per path,
//! not a prediction of a full branch merge with rename detection. A scan is a
//! point-in-time observation; debounced rescans belong to the registry owner.
mod plumbing;
mod snapshot;
use plumbing::Scan;
use serde::{Deserialize, Serialize};
use snapshot::{Blob, Snapshot, Tree};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Supply the registry id (managed_id when available), never a branch-derived id.
/// The expected local branch is checked against the checkout before scanning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictWorktree {
    pub worktree_id: String,
    pub room_id: Option<String>,
    pub branch: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy)]
pub struct ConflictLimits {
    /// Shared deadline for Git and processing, capped at 30 seconds.
    pub timeout: Duration,
    /// Per input, hard ceiling of 2 MiB.
    pub max_file_bytes: usize,
    /// Maximum candidate paths to inspect, hard ceiling of 256.
    pub max_files: usize,
}

impl Default for ConflictLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            max_file_bytes: 512 * 1024,
            max_files: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictSide {
    pub worktree_id: String,
    pub room_id: Option<String>,
    pub branch: String,
    pub head_oid: Option<String>,
}

impl From<&ConflictWorktree> for ConflictSide {
    fn from(w: &ConflictWorktree) -> Self {
        Self {
            worktree_id: w.worktree_id.clone(),
            room_id: w.room_id.clone(),
            branch: w.branch.clone(),
            head_oid: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictReport {
    pub left: ConflictSide,
    pub right: ConflictSide,
    pub merge_base: Option<String>,
    /// Some means pair-level unknown. Never clear previous warnings on an incomplete scan.
    pub incomplete: Option<UnknownReason>,
    pub files: Vec<FileRisk>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRisk {
    pub path: String,
    pub left: ChangeSources,
    pub right: ChangeSources,
    pub risk: ConflictRisk,
    pub evidence: Evidence,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSources {
    pub committed: bool,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
    pub deleted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictRisk {
    /// Same path, no reproduced content conflict.
    Overlap,
    /// Built-in three-way text conflict or a modification against a deletion.
    Confirmed,
    /// No reliable content or structural verdict. See the evidence.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    CleanMerge,
    BothDeleted,
    Identical,
    ContentConflict,
    ModifyDelete,
    AddAdd,
    Unknown(UnknownReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    InvalidCheckout,
    NoUniqueBase,
    PossibleRename,
    Unsupported,
    Git,
    Io,
    Timeout,
    OutputLimit,
    FileLimit,
    TooLarge,
    Binary,
}

impl Evidence {
    fn risk(self) -> ConflictRisk {
        match self {
            Self::CleanMerge | Self::BothDeleted | Self::Identical => ConflictRisk::Overlap,
            Self::ContentConflict | Self::ModifyDelete | Self::AddAdd => ConflictRisk::Confirmed,
            Self::Unknown(_) => ConflictRisk::Unknown,
        }
    }
}

type Result<T> = std::result::Result<T, UnknownReason>;

impl From<std::io::Error> for UnknownReason {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

/// Compares changes since the unique merge base. Order is stable by relative path.
pub fn analyze_conflicts(
    left: &ConflictWorktree,
    right: &ConflictWorktree,
    limits: ConflictLimits,
) -> ConflictReport {
    let mut report = ConflictReport {
        left: left.into(),
        right: right.into(),
        merge_base: None,
        incomplete: None,
        files: vec![],
    };
    let scan = Scan::new(limits);
    report.incomplete = compare(&scan, left, right, &mut report).err();
    if !matches!(
        report.incomplete,
        None | Some(UnknownReason::FileLimit | UnknownReason::Timeout)
    ) {
        report.files.clear();
    }
    report
}

fn compare(
    scan: &Scan,
    left: &ConflictWorktree,
    right: &ConflictWorktree,
    report: &mut ConflictReport,
) -> Result<()> {
    let (a, common) = scan.checkout(left)?;
    let (b, other) = scan.checkout(right)?;
    if common != other
        || left.worktree_id == right.worktree_id
        || left.path.canonicalize()? == right.path.canonicalize()?
    {
        return Err(UnknownReason::InvalidCheckout);
    }
    report.left.head_oid = Some(a.clone());
    report.right.head_oid = Some(b.clone());
    let base = scan.base(&left.path, &a, &b)?;
    report.merge_base = Some(base.clone());
    let ancestor = snapshot::tree(scan, left, &base)?;
    let pair = Comparison {
        scan,
        ancestor: &ancestor,
        common: &common,
        left: Snapshot::read(scan, left, &a)?,
        right: Snapshot::read(scan, right, &b)?,
    };
    for (n, path) in pair
        .left
        .candidates(&ancestor)
        .into_iter()
        .filter(|path| pair.right.changed(path, ancestor.get(*path)))
        .enumerate()
    {
        scan.check()?;
        if n >= scan.limits.max_files {
            return Err(UnknownReason::FileLimit);
        }
        if let Some(file) = pair.inspect(path)? {
            report.files.push(file);
        }
    }
    // A ref can move while we read the index and working files. Do not
    // attribute evidence to the old branch/commit in that case.
    for (side, head) in [(left, a), (right, b)] {
        let (current, repo) = scan.checkout(side)?;
        if current != head || repo != common {
            return Err(UnknownReason::InvalidCheckout);
        }
    }
    scan.check()
}

struct Comparison<'a> {
    scan: &'a Scan,
    ancestor: &'a Tree,
    common: &'a Path,
    left: Snapshot<'a>,
    right: Snapshot<'a>,
}

impl Comparison<'_> {
    fn inspect(&self, path: &str) -> Result<Option<FileRisk>> {
        let old = self.ancestor.get(path);
        let mut left = self.left.sources(path, old);
        let mut right = self.right.sources(path, old);
        let evidence = match self.evidence(path, old, &mut left, &mut right) {
            Ok(Some(evidence)) => evidence,
            Ok(None) => return Ok(None),
            Err(UnknownReason::Timeout) => return Err(UnknownReason::Timeout),
            Err(reason) => Evidence::Unknown(reason),
        };
        Ok(Some(FileRisk {
            path: path.to_owned(),
            left,
            right,
            risk: evidence.risk(),
            evidence,
        }))
    }

    fn evidence(
        &self,
        path: &str,
        old: Option<&Blob>,
        left: &mut ChangeSources,
        right: &mut ChangeSources,
    ) -> Result<Option<Evidence>> {
        for side in [&self.left, &self.right] {
            side.check_mode(path, old)?;
            self.scan.check_attributes(side.root, path)?;
        }
        let base = old
            .map(|blob| self.scan.blob(self.left.root, &blob.oid))
            .transpose()?;
        let first = self.left.contents(self.scan, path, old, left)?;
        if first == base {
            return Ok(None);
        }
        let second = self.right.contents(self.scan, path, old, right)?;
        if second == base {
            return Ok(None);
        }
        if [&first, &second, &base]
            .into_iter()
            .flatten()
            .any(|bytes| bytes.contains(&0) || std::str::from_utf8(bytes).is_err())
        {
            return Err(UnknownReason::Binary);
        }
        // A checkout can translate LF to CRLF. Running a clean filter to
        // normalize a dirty worktree would violate the read-only contract.
        if left.unstaged || right.unstaged || left.untracked || right.untracked {
            let mut endings = [&first, &second, &base]
                .into_iter()
                .flatten()
                .filter(|bytes| bytes.contains(&b'\n'))
                .map(|bytes| bytes.windows(2).any(|pair| pair == b"\r\n"));
            if let Some(style) = endings.next() {
                if endings.any(|other| other != style) {
                    return Err(UnknownReason::Unsupported);
                }
            }
        }
        let evidence = match (first, second) {
            (None, None) => Evidence::BothDeleted,
            (None, Some(_)) | (Some(_), None) => {
                let deleted = if left.deleted {
                    &self.left
                } else {
                    &self.right
                };
                if old.is_some_and(|original| deleted.has_new_copy(self.ancestor, original)) {
                    return Err(UnknownReason::PossibleRename);
                }
                Evidence::ModifyDelete
            }
            (Some(a), Some(b)) if a == b => Evidence::Identical,
            (Some(a), Some(b)) => {
                let roots = [self.left.root, self.right.root, self.common];
                match self.scan.merge([a, base.unwrap_or_default(), b], roots)? {
                    Evidence::ContentConflict if old.is_none() => Evidence::AddAdd,
                    other => other,
                }
            }
        };
        Ok(Some(evidence))
    }
}
