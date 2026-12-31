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
