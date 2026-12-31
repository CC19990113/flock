//! On-demand PR content stays out of the persistent observation and reminders.
use super::{
    FlockStore, Query, ReadResult, Reader, Snapshot, pull,
    service::{invalid, roots},
};
use crate::{routes::ApiResult, state::HubState};
use axum::{Json, extract::State};
use flock_core::{Result, now_unix_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) const PER_PAGE: u32 = 20;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum View {
    Files,
    Reviews,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inspection {
    root: String,
    repo: String,
    number: u32,
    head: String,
    base: String,
    revision: i64,
    view: View,
    page: u32,
}

impl Inspection {
    fn current(&self, store: &FlockStore) -> Result<Option<(i64, Snapshot)>> {
        let Some(row) = store
            .github_rows(Some(&self.root))?
            .into_iter()
            .find(|r| r.number == self.number)
        else {
            return Ok(None);
        };
        if !row.repo.eq_ignore_ascii_case(&self.repo)
            || row.pending
            || row.fault.is_some()
            || row.revision != self.revision
            || !(0..=300_000).contains(&(now_unix_ms() as i64).saturating_sub(row.checked_at))
        {
            return Ok(None);
        }
        let Some(snapshot) = row.snapshot else {
            return Ok(None);
        };
        let fact: Snapshot = serde_json::from_str(&snapshot).map_err(|_| invalid())?;
        Ok((fact.head == self.head && fact.base == self.base).then_some((row.repo_id, fact)))
    }

    fn verify<'a>(&self, value: &'a Value, id: i64, fact: &Snapshot) -> ReadResult<&'a Value> {
        let p = pull(value, &self.repo, id, self.number)?;
        if p["headRefOid"] != self.head
            || p["baseRefOid"] != self.base
            || p["state"] != fact.state
            || p["changedFiles"] != fact.files
            || p["reviewDecision"].as_str() != fact.review.as_deref()
            || value["data"]["viewer"]["login"] != fact.account
            || value["data"]["repository"]["viewerPermission"] != fact.permission
        {
            return Err("changed");
        }
        Ok(p)
    }

    async fn files(&self, client: &mut impl Reader, id: i64, fact: &Snapshot) -> ReadResult<Value> {
        let offset = u64::from((self.page - 1) * PER_PAGE);
        if offset > 0 && offset >= fact.files {
            return Err("invalid");
        }
        let before = client.read(&self.repo, Query::Version(self.number)).await?;
        self.verify(&before, id, fact)?;
        let response = client
            .read(&self.repo, Query::Files(self.number, self.page))
            .await?;
        let files = response.as_array().ok_or("incomplete")?;
        if files.len() as u64 != (fact.files - offset).min(u64::from(PER_PAGE)) {
            return Err("partial");
        }
        let items = files.iter().map(|file| {
            let path = file["filename"].as_str().ok_or("incomplete")?;
            let status = file["status"].as_str().ok_or("incomplete")?;
            let additions = file["additions"].as_u64().ok_or("incomplete")?;
            let deletions = file["deletions"].as_u64().ok_or("incomplete")?;
            let patch = file["patch"].as_str();
            Ok(json!({"path":path,"status":status,"previous":file["previous_filename"].as_str(),"additions":additions,"deletions":deletions,
                "patch":patch.filter(|s|s.len()<=131072)}))
        }).collect::<ReadResult<Vec<_>>>()?;
        let after = client.read(&self.repo, Query::Version(self.number)).await?;
        self.verify(&after, id, fact)?;
        let end = offset + files.len() as u64;
        Ok(json!({"files":items,"more":end<fact.files.min(3000),"partial":fact.files>3000}))
    }
}

pub(super) async fn inspect(
    store: &FlockStore,
    client: &mut impl Reader,
    q: Inspection,
) -> Result<Value> {
    if !(1..=3000 / PER_PAGE).contains(&q.page) {
        return Err(invalid());
    }
    let Some((id, fact)) = q.current(store)? else {
        return Ok(json!({"error":"changed"}));
    };
    let content = match q.view {
        View::Files => q.files(client, id, &fact).await,
        View::Reviews if q.page == 1 => client
            .read(&q.repo, Query::Reviews(q.number))
            .await
            .and_then(|response| reviews(q.verify(&response, id, &fact)?)),
        View::Reviews => return Err(invalid()),
    };
    if q.current(store)? != Some((id, fact)) {
        return Ok(json!({"error":"changed"}));
    }
    Ok(content.unwrap_or_else(|error| json!({"error":error})))
}

pub(super) async fn route<C: Reader + Default>(
    State(state): State<Arc<HubState>>,
    Json(q): Json<Inspection>,
) -> ApiResult<Value> {
    if !roots(&state.store)?.contains(&q.root) {
        return Err(invalid().into());
    }
    Ok(Json(inspect(&state.store, &mut C::default(), q).await?))
}

fn nodes<'a>(connection: &'a Value, partial: &mut bool) -> ReadResult<&'a [Value]> {
    let items = connection["nodes"].as_array().ok_or("incomplete")?;
    *partial |= connection["totalCount"].as_u64() != Some(items.len() as u64);
    Ok(items)
}

fn comments(connection: &Value, partial: &mut bool) -> ReadResult<Vec<Value>> {
    let mut result = Vec::new();
    for item in nodes(connection, partial)? {
        // Pending drafts belong to the viewer, not the submitted review history.
        if item["state"] == "PENDING" {
            continue;
        }
        let text = item["body"].as_str().ok_or("incomplete")?;
        let body: String = text.chars().take(8192).collect();
        *partial |= body.len() < text.len();
        result.push(json!({"author":item["author"]["login"],"body":body,"state":item["state"],
            "at":item["submittedAt"].as_str().or_else(||item["createdAt"].as_str()),"commit":item["commit"]["oid"]}));
    }
    Ok(result)
}

fn reviews(p: &Value) -> ReadResult<Value> {
    let mut partial = false;
    let mut threads = Vec::new();
    for thread in nodes(&p["reviewThreads"], &mut partial)? {
        let replies = comments(&thread["comments"], &mut partial)?;
        threads.push(json!({"path":thread["path"],"line":thread["line"],"resolved":thread["isResolved"],"outdated":thread["isOutdated"],"comments":replies}));
    }
    let reviews = comments(&p["reviews"], &mut partial)?;
    let discussion = comments(&p["comments"], &mut partial)?;
    Ok(json!({"reviews":reviews,"comments":discussion,"threads":threads,"partial":partial}))
}
