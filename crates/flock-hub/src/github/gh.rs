//! Fixed GitHub.com operations. No shell, caller-supplied endpoint, arbitrary
//! GraphQL, redirects to client-selected hosts, prompts or raw CLI errors.
use super::{Query, ReadResult, Reader};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

#[derive(Default)]
pub(super) struct Gh;

pub(super) fn valid_repo(repo: &str) -> ReadResult<(&str, &str)> {
    let (owner, name) = repo.split_once('/').ok_or("invalid")?;
    if owner.is_empty()
        || owner.len() > 39
        || owner.starts_with('-')
        || owner.ends_with('-')
        || !owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || name.is_empty()
        || name.len() > 100
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("invalid");
    }
    Ok((owner, name))
}

const LIST: &str = r#"query($owner:String!,$name:String!,$state:PullRequestState!,$after:String) {
    repository(owner:$owner,name:$name) {
        databaseId nameWithOwner
        pullRequests(first:50,after:$after,states:[$state],orderBy:{field:UPDATED_AT,direction:DESC}) {
            totalCount pageInfo{hasNextPage endCursor}
            nodes {number title author{login} headRefName baseRefName isDraft updatedAt
                headRefOid mergeable reviewDecision commits(last:1){nodes{commit{oid statusCheckRollup{state}}}}
            }
        }
    }
}"#;
const REVIEWS: &str = r#"query($owner:String!,$name:String!,$number:Int!) {
    viewer{login}
    repository(owner:$owner,name:$name){
        databaseId nameWithOwner viewerPermission
        pullRequest(number:$number) {
            number headRefOid baseRefOid state reviewDecision changedFiles
            reviews(last:20) {totalCount nodes {author{login} state body submittedAt commit{oid}}}
            comments(last:20) {totalCount nodes {author{login} body createdAt}}
            reviewThreads(last:20) {totalCount nodes {path line isResolved isOutdated
                comments(last:5) {totalCount nodes {author{login} body createdAt}}
            }}
        }
    }
}"#;
const VERSION: &str = r#"query($owner:String!,$name:String!,$number:Int!) {
    viewer{login}
    repository(owner:$owner,name:$name){
        databaseId nameWithOwner viewerPermission
        pullRequest(number:$number) {number headRefOid baseRefOid state reviewDecision changedFiles}
    }
}"#;
const DETAIL: &str = r#"query($owner:String!,$name:String!,$number:Int!) {
    viewer{login}
    repository(owner:$owner,name:$name){
        databaseId nameWithOwner viewerPermission
        pullRequest(number:$number) {
            number title author{login} additions deletions state isDraft headRefName headRefOid baseRefName baseRefOid
            headRef{target{oid}} baseRef{target{oid}}
            headRepository{nameWithOwner} mergeable mergeStateStatus changedFiles reviewDecision
            mergeCommit{oid parents(first:3){totalCount nodes{oid}}}
            commits(last:1){nodes{commit{oid statusCheckRollup{state contexts(first:100){
                totalCount nodes {
                    __typename
                    ... on CheckRun {
                        id name status conclusion isRequired(pullRequestNumber:$number)
                        checkSuite{app{slug} workflowRun{databaseId}}
                    }
                    ... on StatusContext {
                        id context state creator{login} isRequired(pullRequestNumber:$number)
                    }
                }
            }}}}}
        }
    }
}"#;

impl Reader for Gh {
    async fn read(&mut self, repo: &str, query: Query<'_>) -> ReadResult<Value> {
        let (owner, name) = valid_repo(repo)?;
        let mut cmd = Command::new("gh");
        cmd.args(["api", "--hostname", "github.com"]);
        match query {
            Query::Jobs(run, attempt) => {
                cmd.args([
                    "--method",
                    "GET",
                    &format!(
                        "repos/{repo}/actions/runs/{run}/attempts/{attempt}/jobs?per_page=100"
                    ),
                ]);
            }
            Query::Annotations(id) => {
                cmd.args([
                    "--method",
                    "GET",
                    &format!("repos/{repo}/check-runs/{id}/annotations?per_page=20"),
                ]);
            }
            Query::Files(number, page) => {
                let path = format!(
                    "repos/{repo}/pulls/{number}/files?per_page={}&page={page}",
                    super::inspect::PER_PAGE
                );
                cmd.args(["--method", "GET", &path]);
            }
            Query::List { .. } | Query::Detail(_) | Query::Version(_) | Query::Reviews(_) => {
                let text = match query {
                    Query::List { state, after } => {
                        cmd.args(["-f", &format!("state={state}")]);
                        if let Some(cursor) = after {
                            cmd.args(["-f", &format!("after={cursor}")]);
                        }
                        LIST
                    }
                    Query::Detail(number) | Query::Version(number) | Query::Reviews(number) => {
                        cmd.args(["-F", &format!("number={number}")]);
                        match query {
                            Query::Version(_) => VERSION,
                            Query::Reviews(_) => REVIEWS,
                            _ => DETAIL,
                        }
                    }
                    _ => unreachable!(),
                };
                cmd.args([
                    "graphql",
                    "-f",
                    &format!("query={text}"),
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("name={name}"),
                ]);
            }
            Query::Actions(sha) | Query::Commit(sha) => {
                if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("invalid");
                }
                let path = match query {
                    Query::Actions(_) => {
                        format!("actions/runs?event=pull_request&head_sha={sha}&per_page=100")
                    }
                    _ => format!("commits/{sha}"),
                };
                cmd.args(["--method", "GET", &format!("repos/{repo}/{path}")]);
            }
        }
        cmd.env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GH_DEBUG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        timeout(Duration::from_secs(15), run(cmd))
            .await
            .map_err(|_| "timeout")?
    }
}

async fn run(mut cmd: Command) -> ReadResult<Value> {
    let mut child = cmd.spawn().map_err(|_| "offline")?;
    let mut stdout = child.stdout.take().ok_or("offline")?.take(4_194_305);
    let mut stderr = child.stderr.take().ok_or("offline")?.take(8193);
    let (mut data, mut err) = (vec![], vec![]);
    tokio::try_join!(stdout.read_to_end(&mut data), stderr.read_to_end(&mut err))
        .map_err(|_| "offline")?;
    if data.len() > 4_194_304 || err.len() > 8192 {
        return Err("partial");
    }
    if !child.wait().await.map_err(|_| "offline")?.success() {
        let text = String::from_utf8_lossy(&err);
        return Err(
            if text.contains("rate limit") || text.contains("HTTP 429") {
                "limited"
            } else if text.contains("HTTP 404") || text.contains("Could not resolve") {
                "missing"
            } else if [
                "HTTP 401",
                "HTTP 403",
                "auth login",
                "not accessible",
                "permission",
            ]
            .iter()
            .any(|s| text.contains(s))
            {
                "denied"
            } else if text.contains("GraphQL") {
                "incomplete"
            } else {
                "offline"
            },
        );
    }
    serde_json::from_slice(&data).map_err(|_| "incomplete")
}

impl super::queue::Writer for Gh {
    async fn merge(&mut self, repo: &str, number: u32, head: &str) -> ReadResult<String> {
        valid_repo(repo)?;
        if !(1..=i32::MAX as u32).contains(&number)
            || head.len() != 40
            || !head.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid");
        }
        let mut cmd = Command::new("gh");
        cmd.args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            "PUT",
            &format!("repos/{repo}/pulls/{number}/merge"),
            "-f",
            &format!("sha={head}"),
            "-f",
            "merge_method=merge",
        ]);
        cmd.env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GH_DEBUG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let data = timeout(Duration::from_secs(20), run(cmd))
            .await
            .map_err(|_| "timeout")??;
        if data["merged"] != true {
            return Err("manual");
        }
        super::oid(&data, "sha").map(String::from)
    }
}
