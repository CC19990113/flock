use super::{Queue, invalid};
use crate::github::{Query, ReadResult, Reader, Snapshot, oid, pull, service::refresh};
use flock_core::{Result, now_unix_ms};
use flock_store::FlockStore;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// Only this port can write. Observation, inspection and recovery have no writer.
pub(in crate::github) trait Writer: Send {
    fn merge(
        &mut self,
        repo: &str,
        number: u32,
        head: &str,
    ) -> impl Future<Output = ReadResult<String>> + Send;
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::github) struct Approval {
    pub number: u32,
    revision: i64,
    account: String,
    target: String,
    head: String,
    base: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Operation {
    id: String,
    root: String,
    at: u64,
    pub approval: Approval,
    response: Option<String>,
    merge: Option<String>,
    verified_at: Option<u64>,
    observed: Option<String>,
    handed_off_at: Option<u64>,
}

impl Approval {
    fn check(&self, store: &FlockStore, root: &str, id: i64) -> Result<()> {
        let row = store
            .github_rows(Some(root))?
            .into_iter()
            .find(|r| r.repo_id == id && r.number == self.number)
            .ok_or_else(invalid)?;
        if row.pending
            || row.fault.is_some()
            || row.revision != self.revision
            || !(0..=300_000).contains(&(now_unix_ms() as i64).saturating_sub(row.checked_at))
        {
            return Err(invalid());
        }
        let fact: Snapshot = serde_json::from_str(row.snapshot.as_deref().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        if fact.head != self.head
            || fact.base != self.base
            || fact.account != self.account
            || fact.base_ref != self.target
            || fact.state != "OPEN"
            || fact.draft
            || fact.source.is_none()
            || fact.outcome.is_some()
            || !matches!(fact.permission.as_str(), "ADMIN" | "MAINTAIN" | "WRITE")
            || fact.rollup.as_deref() != Some("SUCCESS")
            || fact.mergeable != "MERGEABLE"
            || fact.merge_state != "CLEAN"
            || !fact.blockers.is_empty()
            || !matches!(fact.review.as_deref(), None | Some("APPROVED"))
            || !fact.checks.iter().any(|c| c.state == "passed")
            || fact.checks.iter().any(|c| {
                c.state != "passed" && !(c.state == "skipped" && c.required == Some(false))
            })
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::github) async fn approve(
    store: &FlockStore,
    reader: &mut impl Reader,
    writer: &mut impl Writer,
    root: &str,
    repo: &str,
    id: i64,
    version: i64,
    approval: Approval,
) -> Result<bool> {
    let mut queue = Queue::load(store, id)?;
    let number = approval.number;
    if version != queue.version
        || queue.pending.is_some()
        || queue.repair_blocks(number)
        || queue.paused
        || store.is_paused()?
        || !queue
            .items
            .first()
            .is_some_and(|entry| entry.number == number && entry.after.is_none())
    {
        return Err(invalid());
    }
    approval.check(store, root, id)?;
    if refresh(store, reader, root, repo, id, number, None)
        .await?
        .is_some()
        || store.is_paused()?
    {
        return Err(invalid());
    }
    approval.check(store, root, id)?;
    let revision = approval.revision;
    let head = approval.head.clone();
    queue.pending = Some(Operation {
        id: Uuid::new_v4().to_string(),
        root: root.to_owned(),
        at: now_unix_ms() as u64,
        approval,
        response: None,
        merge: None,
        verified_at: None,
        observed: None,
        handed_off_at: None,
    });
    // Commit the claim before network I/O. An ambiguous failure can only trigger reads.
    queue.save(store, root, repo, id, Some((number, revision)))?;
    if let Ok(sha) = writer.merge(repo, number, &head).await {
        queue.pending.as_mut().ok_or_else(invalid)?.response = Some(sha);
        queue.save(store, root, repo, id, None)?;
    }
    recheck(store, reader, root, repo, id).await
}

pub(in crate::github) async fn recheck(
    store: &FlockStore,
    reader: &mut impl Reader,
    root: &str,
    repo: &str,
    id: i64,
) -> Result<bool> {
    let mut queue = Queue::load(store, id)?;
    let Some(mut op) = queue.pending.take() else {
        return Ok(false);
    };
    let mut affected = store.github_begin_list(id)?;
    affected.retain_numbers(
        &queue
            .items
            .iter()
            .map(|item| item.number)
            .collect::<Vec<_>>(),
    );
    let approval = &op.approval;
    let n = approval.number;
    let Ok(data) = reader.read(repo, Query::Detail(n)).await else {
        return Ok(false);
    };
    let Ok(pr) = pull(&data, repo, id, n) else {
        return Ok(false);
    };
    let commit = &pr["mergeCommit"];
    let parents = &commit["parents"];
    let Ok(sha) = oid(commit, "oid") else {
        return Ok(false);
    };
    if pr["state"] != "MERGED"
        || pr["headRefOid"] != approval.head
        || pr["baseRefName"] != approval.target
        || parents["totalCount"] != 2
        || parents["nodes"][0]["oid"] != approval.base
        || parents["nodes"][1]["oid"] != approval.head
        || op
            .response
            .as_deref()
            .is_some_and(|expected| expected != sha)
    {
        return Ok(false);
    }
    // Do not display pre-merge conclusions while the next checks run. Only
    // invalidate completed observations that have not changed during this read.
    store.github_stale(&affected, "changed")?;
    op.merge = Some(sha.to_owned());
    op.verified_at = Some(now_unix_ms() as u64);
    queue.items.retain(|entry| entry.number != n);
    for entry in &mut queue.items {
        if entry.after == Some(n) {
            entry.after = None;
        }
    }
    queue.history.push(op);
    queue.save(store, root, repo, id, None)?;
    Ok(true)
}

impl Queue {
    // Allow an administrator to retire an unresolved operation after checking
    // GitHub manually. This neither asserts success nor releases dependencies.
    pub(super) async fn handoff(
        &mut self,
        reader: &mut impl Reader,
        root: &str,
        repo: &str,
        id: i64,
        operation: &str,
    ) -> Result<()> {
        let mut op = self.pending.take().ok_or_else(invalid)?;
        let now = now_unix_ms() as u64;
        if op.root != root || op.id != operation || now.saturating_sub(op.at) < 60_000 {
            return Err(invalid());
        }
        let n = op.approval.number;
        let data = reader
            .read(repo, Query::Detail(n))
            .await
            .map_err(|_| invalid())?;
        let pr = pull(&data, repo, id, n).map_err(|_| invalid())?;
        if data["data"]["viewer"]["login"] != op.approval.account {
            return Err(invalid());
        }
        let state = pr["state"]
            .as_str()
            .filter(|s| matches!(*s, "OPEN" | "CLOSED" | "MERGED"))
            .ok_or_else(invalid)?;
        op.observed = Some(state.to_string());
        op.handed_off_at = Some(now);
        self.paused = true;
        self.history.push(op);
        Ok(())
    }
}
