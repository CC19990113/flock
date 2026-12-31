use super::{ReadResult, field};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub(super) struct Check {
    pub id: String,
    pub source: String,
    pub name: String,
    pub run: Option<u64>,
    pub attempt: Option<u64>,
    pub required: Option<bool>,
    pub state: String,
    pub conclusion: Option<String>,
}

fn state(status: &str, conclusion: Option<&str>) -> String {
    match conclusion.unwrap_or(status).to_ascii_lowercase().as_str() {
        "action_required" | "waiting" | "pending_approval" => "approval",
        "queued" | "requested" | "pending" | "in_progress" | "waiting_on_dependencies" => "running",
        "success" => "passed",
        "failure" | "error" | "timed_out" | "cancelled" | "startup_failure" => "failed",
        "neutral" | "skipped" => "skipped",
        _ => "unknown",
    }
    .into()
}

pub(super) fn checks(
    contexts: Option<&Value>,
    actions: &Value,
    head: &str,
    number: u32,
) -> ReadResult<Vec<Check>> {
    let runs = actions["workflow_runs"].as_array().ok_or("incomplete")?;
    if actions["total_count"].as_u64() != Some(runs.len() as u64) {
        return Err("partial");
    }
    let mut latest = BTreeMap::new();
    for run in runs {
        if field(run, "head_sha")? != head {
            return Err("changed");
        }
        let id = run["id"].as_u64().ok_or("incomplete")?;
        let attempt = run["run_attempt"]
            .as_u64()
            .filter(|a| *a > 0)
            .ok_or("incomplete")?;
        if latest.get(&id).is_some_and(|(a, _)| *a > attempt) {
            continue;
        }
        latest.insert(id, (attempt, run));
    }
    // The runs endpoint is filtered by SHA, which can belong to several PRs.
    // Fork runs may have no links. Exclude only explicit links to other PRs.
    let mut unrelated = HashSet::new();
    latest.retain(|id, (_, run)| {
        if let Some(pulls) = run["pull_requests"].as_array()
            && !pulls.is_empty()
            && pulls.iter().all(|pr| {
                pr["number"]
                    .as_u64()
                    .is_some_and(|n| n != u64::from(number))
            })
        {
            unrelated.insert(*id);
            return false;
        }
        true
    });
    let mut result = BTreeMap::new();
    if let Some(contexts) = contexts {
        let nodes = contexts["nodes"].as_array().ok_or("incomplete")?;
        if contexts["totalCount"].as_u64() != Some(nodes.len() as u64) {
            return Err("partial");
        }
        for node in nodes {
            let id = field(node, "id")?.to_owned();
            let suite = &node["checkSuite"];
            let run = suite["workflowRun"]["databaseId"].as_u64();
            if run.is_some_and(|id| unrelated.contains(&id)) {
                continue;
            }
            let conclusion = node["conclusion"].as_str().map(str::to_owned);
            let (name, source, status) = if node["__typename"] == "StatusContext" {
                (
                    field(node, "context")?,
                    node["creator"]["login"].as_str(),
                    field(node, "state")?,
                )
            } else {
                (
                    field(node, "name")?,
                    suite["app"]["slug"].as_str(),
                    field(node, "status")?,
                )
            };
            let check = Check {
                id: id.clone(),
                source: source.unwrap_or("unknown").into(),
                name: name.into(),
                run,
                attempt: run.and_then(|id| latest.get(&id).map(|(a, _)| *a)),
                required: node["isRequired"].as_bool(),
                state: state(status, conclusion.as_deref()),
                conclusion,
            };
            result.insert(id, check);
        }
    }
    // An unapproved fork workflow can have no CheckRun yet. Keep the run
    // separate from the jobs so their required flags retain their meaning.
    for (run, (attempt, row)) in latest {
        let id = format!("actions/{run}");
        let conclusion = row["conclusion"].as_str().map(str::to_owned);
        let check = Check {
            id: id.clone(),
            source: "GitHub Actions".into(),
            name: field(row, "name").map(String::from).unwrap_or_else(|_| {
                format!("Workflow {}", row["workflow_id"].as_u64().unwrap_or(run))
            }),
            run: Some(run),
            attempt: Some(attempt),
            required: None,
            state: state(field(row, "status")?, conclusion.as_deref()),
            conclusion,
        };
        result.insert(id, check);
    }
    Ok(result.into_values().collect())
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub(super) struct Failure {
    pub kind: String,
    pub run: u64,
    pub attempt: u64,
    pub job: String,
    pub step: String,
    pub path: Option<String>,
    pub line: Option<u64>,
    pub reason: Option<String>,
}

// Never download logs or follow URLs returned by jobs. A failed workflow by
// itself is insufficient evidence to schedule a repair.
pub(super) async fn diagnose(
    client: &mut impl super::Reader,
    repo: &str,
    head: &str,
    checks: &[Check],
) -> ReadResult<Option<Failure>> {
    use super::Query;
    let Some(check) = checks.iter().find(|c| {
        c.state == "failed"
            && c.source == "github-actions"
            && c.conclusion.as_deref() == Some("FAILURE")
    }) else {
        return Ok(None);
    };
    let (Some(run), Some(attempt)) = (check.run, check.attempt) else {
        return Ok(None);
    };
    if !checks.iter().any(|c| {
        c.id == format!("actions/{run}")
            && c.state == "failed"
            && c.conclusion.as_deref() == Some("failure")
    }) {
        return Ok(None);
    }
    let response = match client.read(repo, Query::Jobs(run, attempt)).await {
        Ok(v) => v,
        Err("missing" | "denied") => return Ok(None),
        Err(e) => return Err(e),
    };
    let jobs = response["jobs"].as_array().ok_or("incomplete")?;
    if response["total_count"] != jobs.len() as u64 {
        return Ok(None);
    }
    let Some(job) = jobs.iter().find(|j| {
        j["name"] == check.name
            && j["conclusion"] == "failure"
            && j["run_id"] == run
            && j["head_sha"] == head
    }) else {
        return Ok(None);
    };
    let Some(step) = job["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["conclusion"] == "failure"))
    else {
        return Ok(None);
    };
    let step = field(step, "name")?;
    let lower = step.to_ascii_lowercase();
    let infra = [
        "setup", "set up", "checkout", "cache", "artifact", "install", "download", "runner",
        "deploy",
    ]
    .iter()
    .any(|w| lower.contains(w));
    let mut result = Failure {
        kind: if infra { "infrastructure" } else { "unknown" }.into(),
        run,
        attempt,
        job: check.name.clone(),
        step: step.into(),
        path: None,
        line: None,
        reason: None,
    };
    if infra {
        return Ok(Some(result));
    }
    let prefix = format!("https://api.github.com/repos/{repo}/check-runs/").to_ascii_lowercase();
    let Some(id) = job["check_run_url"].as_str().and_then(|url| {
        url.to_ascii_lowercase()
            .strip_prefix(&prefix)?
            .parse::<u64>()
            .ok()
    }) else {
        return Ok(Some(result));
    };
    let notes = match client.read(repo, Query::Annotations(id)).await {
        Ok(v) => v,
        Err("missing" | "denied") => return Ok(Some(result)),
        Err(e) => return Err(e),
    };
    if let Some(note) = notes.as_array().and_then(|ns| {
        ns.iter().find(|n| {
            n["annotation_level"] == "failure"
                && n["path"]
                    .as_str()
                    .is_some_and(|p| p != ".github" && !p.starts_with(".github/workflows/"))
        })
    }) {
        result.path = field(note, "path").ok().map(String::from);
        result.line = note["start_line"].as_u64().filter(|n| *n > 0);
        result.reason = note["message"]
            .as_str()
            .and_then(|s| s.lines().next())
            .map(|s| s.chars().filter(|c| !c.is_control()).take(200).collect());
        if result.path.is_some()
            && result.line.is_some()
            && result.reason.as_ref().is_some_and(|s| !s.trim().is_empty())
            && [
                "test",
                "lint",
                "typecheck",
                "type check",
                "compile",
                "clippy",
                "build",
                "check",
                "fmt",
            ]
            .iter()
            .any(|w| lower.contains(w))
        {
            result.kind = "code".into();
        }
    }
    Ok(Some(result))
}
