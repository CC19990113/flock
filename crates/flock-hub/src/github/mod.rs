//! GitHub.com PR management. No command, URL or query comes from the client.
mod checks;
mod gh;
mod inspect;
mod queue;
mod service;
use checks::checks;
use flock_store::FlockStore;
use serde_json::Value;
#[cfg(test)]
use service::{recover, refresh, reminders};
pub(super) use service::{router, start};
type ReadResult<T> = Result<T, &'static str>;

fn field<'a>(v: &'a Value, key: &str) -> ReadResult<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .ok_or("incomplete")
}

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

enum Query<'a> {
    List {
        state: &'a str,
        after: Option<&'a str>,
    },
    Commit(&'a str),
    Detail(u32),
    Version(u32),
    Reviews(u32),
    Files(u32, u32),
    Actions(&'a str),
    Jobs(u64, u64),
    Annotations(u64),
}

trait Reader: Send {
    fn read(
        &mut self,
        repo: &str,
        query: Query<'_>,
    ) -> impl Future<Output = ReadResult<Value>> + Send;
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Snapshot {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    additions: Option<u64>,
    #[serde(default)]
    deletions: Option<u64>,
    account: String,
    permission: String,
    source: Option<String>,
    head_ref: String,
    head: String,
    base_ref: String,
    base: String,
    state: String,
    draft: bool,
    mergeable: String,
    merge_state: String,
    files: u64,
    review: Option<String>,
    #[serde(default)]
    rollup: Option<String>,
    checks: Vec<checks::Check>,
    #[serde(default)]
    failure: Option<checks::Failure>,
    blockers: Vec<String>,
    outcome: Option<String>,
    merge: Option<String>,
}

fn oid<'a>(value: &'a Value, key: &str) -> ReadResult<&'a str> {
    field(value, key).and_then(|s| {
        if s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(s)
        } else {
            Err("incomplete")
        }
    })
}

fn repository<'a>(data: &'a Value, repo: &str) -> ReadResult<&'a Value> {
    let r = &data["data"]["repository"];
    if !data["errors"].is_null() || r.is_null() {
        return Err("denied");
    }
    if !field(r, "nameWithOwner")?.eq_ignore_ascii_case(repo) {
        return Err("changed");
    }
    Ok(r)
}

fn pull<'a>(data: &'a Value, repo: &str, id: i64, number: u32) -> ReadResult<&'a Value> {
    let r = repository(data, repo)?;
    if r["databaseId"] != id {
        return Err("changed");
    }
    let p = &r["pullRequest"];
    if p.is_null() {
        return Err("missing");
    }
    if p["number"] != number {
        return Err("changed");
    }
    Ok(p)
}

impl Snapshot {
    fn reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.state != "OPEN" {
            return vec![];
        }
        if self.draft {
            reasons.push("draft")
        }
        if self.source.is_none() {
            reasons.push("missing_source")
        }
        if self.mergeable == "CONFLICTING" || self.merge_state == "DIRTY" {
            reasons.push("conflict")
        }
        if self.mergeable == "UNKNOWN" || self.merge_state == "UNKNOWN" {
            reasons.push("computing")
        }
        if self.merge_state == "BEHIND" {
            reasons.push("behind")
        }
        if self.merge_state == "BLOCKED" {
            reasons.push("rules")
        }
        match self.review.as_deref() {
            Some("CHANGES_REQUESTED") => reasons.push("changes"),
            Some("REVIEW_REQUIRED") => reasons.push("review"),
            _ => {}
        }
        if self.checks.is_empty() {
            reasons.push("no_checks")
        }
        for state in ["approval", "failed", "running", "unknown"] {
            if self.checks.iter().any(|c| c.state == state) {
                reasons.push(state)
            }
        }
        if self.rollup.is_some()
            && self.rollup.as_deref() != Some("SUCCESS")
            && !self.checks.is_empty()
            && self
                .checks
                .iter()
                .all(|c| matches!(c.state.as_str(), "passed" | "skipped"))
        {
            reasons.push(if self.rollup.as_deref() == Some("PENDING") {
                "running"
            } else {
                "unknown"
            });
        }
        reasons.into_iter().map(String::from).collect()
    }
}

async fn observe(
    client: &mut impl Reader,
    repo: &str,
    id: i64,
    number: u32,
    expected: Option<&Expectation>,
) -> ReadResult<Snapshot> {
    let start = client.read(repo, Query::Detail(number)).await?;
    let p = pull(&start, repo, id, number)?;
    let head = oid(p, "headRefOid")?;
    let base = oid(p, "baseRefOid")?;
    let commit = &p["commits"]["nodes"][0]["commit"];
    if p["state"] == "OPEN" && p["baseRef"]["target"]["oid"] != base {
        return Err("changed");
    }
    if commit["oid"] != head
        || (p["state"] == "OPEN"
            && !p["headRef"].is_null()
            && p["headRef"]["target"]["oid"] != head)
    {
        return Err("changed");
    }
    let actions = client.read(repo, Query::Actions(head)).await?;
    let contexts = commit["statusCheckRollup"].get("contexts");
    let checks = checks(contexts, &actions, head, number)?;
    let failure = checks::diagnose(client, repo, head, &checks).await?;
    let outcome = reconcile(client, repo, p, expected).await?;
    // A changed branch, review, policy result, account or check invalidates
    // the whole read, even if the head SHA returned to its old value.
    let end = client.read(repo, Query::Detail(number)).await?;
    pull(&end, repo, id, number)?;
    if start["data"] != end["data"] {
        return Err("changed");
    }
    let mut snapshot = Snapshot {
        title: p["title"].as_str().map(str::to_owned),
        author: p["author"]["login"].as_str().map(str::to_owned),
        additions: p["additions"].as_u64(),
        deletions: p["deletions"].as_u64(),
        account: field(&start["data"]["viewer"], "login")?.into(),
        permission: field(&start["data"]["repository"], "viewerPermission")?.into(),
        source: p["headRepository"]["nameWithOwner"]
            .as_str()
            .map(str::to_owned),
        head_ref: field(p, "headRefName")?.into(),
        head: head.into(),
        base_ref: field(p, "baseRefName")?.into(),
        base: base.into(),
        state: field(p, "state")?.into(),
        draft: p["isDraft"].as_bool().ok_or("incomplete")?,
        mergeable: field(p, "mergeable")?.into(),
        merge_state: field(p, "mergeStateStatus")?.into(),
        files: p["changedFiles"].as_u64().ok_or("incomplete")?,
        review: p["reviewDecision"].as_str().map(str::to_owned),
        rollup: commit["statusCheckRollup"]["state"]
            .as_str()
            .map(String::from),
        checks,
        failure,
        blockers: vec![],
        outcome,
        merge: p["mergeCommit"]["oid"].as_str().map(str::to_owned),
    };
    snapshot.blockers = snapshot.reasons();
    if snapshot.state == "OPEN" && snapshot.source.is_some() && p["headRef"].is_null() {
        snapshot.blockers.push("missing_source".into());
    }
    Ok(snapshot)
}

/// A local comparison against a previously recorded operation. There is
/// deliberately no operation executor, approval, or retry path here.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Expectation {
    Branch {
        source: String,
        branch: String,
        commit: String,
        tree: String,
        parents: Vec<String>,
    },
    Merge {
        head: String,
        base: String,
        target: String,
    },
}

async fn reconcile(
    client: &mut impl Reader,
    repo: &str,
    p: &Value,
    expected: Option<&Expectation>,
) -> ReadResult<Option<String>> {
    if let Some(Expectation::Branch {
        source,
        branch,
        commit,
        tree,
        parents,
    }) = expected
    {
        let object = client.read(repo, Query::Commit(commit)).await?;
        let actual = object["parents"].as_array().ok_or("incomplete")?;
        let verified = object["sha"] == *commit
            && object["commit"]["tree"]["sha"] == *tree
            && !parents.is_empty()
            && actual.len() == parents.len()
            && actual
                .iter()
                .zip(parents)
                .all(|(p, expected)| p["sha"] == *expected)
            && p["headRepository"]["nameWithOwner"] == *source
            && p["headRefName"] == *branch
            && p["headRef"]["target"]["oid"] == p["headRefOid"];
        return Ok(Some(
            if !verified {
                "manual"
            } else if p["headRefOid"] == *commit {
                "updated"
            } else if p["headRefOid"] == parents[0] {
                "created"
            } else {
                "manual"
            }
            .into(),
        ));
    }
    if p["state"] != "MERGED" {
        return Ok(expected.map(|_| "manual".into()));
    }
    let merge = &p["mergeCommit"];
    let parents = &merge["parents"];
    let valid = oid(merge, "oid").is_ok()
        && parents["totalCount"] == 2
        && parents["nodes"][1]["oid"] == p["headRefOid"]
        && match expected {
            Some(Expectation::Merge { head, base, target }) => {
                p["headRefOid"] == *head
                    && p["baseRefName"] == *target
                    && parents["nodes"][0]["oid"] == *base
            }
            _ => parents["nodes"][0]["oid"] == p["baseRefOid"],
        };
    Ok(Some(if valid { "merged" } else { "manual" }.into()))
}
