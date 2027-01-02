//! Refiner results are response metadata only. The vault computes its own
//! report and validator first, and releases its lock before any network I/O.
use super::*;
use refiner::{Operation, RefineNote, RefineOutcome, SummarizeDraftResponse, SummarizeRefineInput};

pub(super) async fn peers(
    State(state): State<Arc<MemoryState>>,
) -> Result<Json<Vec<refiner::AvailablePeer>>> {
    refiner_for(&state)
        .available_peers()
        .await
        .map(Json)
        .map_err(|err| MemoryError::new(StatusCode::BAD_GATEWAY, err.to_string()))
}

#[derive(Serialize)]
pub(super) struct Summary {
    refiner: RefineOutcome<SummarizeDraftResponse>,
}

fn extract_summary(text: &str) -> SummarizeDraftResponse {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut chars = s.chars();
            let mut excerpt: String = chars.by_ref().take(200).collect();
            if chars.next().is_some() {
                excerpt.push('…');
            }
            excerpt
        });
    SummarizeDraftResponse {
        summary: lines.next().unwrap_or_default(),
        key_points: lines.take(4).collect(),
    }
}

pub(super) async fn summarize(
    State(state): State<Arc<MemoryState>>,
    payload: Payload<SummarizeRefineInput>,
) -> Result<Json<Summary>> {
    let Json(input) = payload.map_err(invalid_json)?;
    // Validate even in Off mode so the extract cannot reflect a secret.
    input
        .check_input()
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    let refiner = refiner_for(&state)
        .refine_summarize(&input, || extract_summary(&input.text))
        .await;
    Ok(Json(Summary { refiner }))
}

#[derive(Serialize)]
struct Preview<'a, R, T> {
    #[serde(flatten)]
    report: &'a R,
    #[serde(skip_serializing_if = "Option::is_none")]
    refiner: Option<RefineOutcome<T>>,
}

pub(super) async fn preview<R: Serialize, I: Operation>(
    state: &MemoryState,
    etag: &str,
    report: &R,
    input: I,
) -> Response {
    let refiner = refiner_for(state).preview(&input).await;
    tagged(etag, &Preview { report, refiner })
}

/// Keep a bounded copy of the exact records reviewed under the vault lock.
/// An oversized selection must never silently submit just its first page.
#[derive(Default, Clone)]
pub(super) struct ConsolidationNotes {
    notes: Vec<RefineNote>,
    bytes: usize,
}

impl std::fmt::Debug for ConsolidationNotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsolidationNotes")
            .field("count", &self.notes.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl ConsolidationNotes {
    pub(super) fn include(&mut self, note: &VaultNote) {
        if self.bytes > refiner::MAX_INPUT {
            return;
        }
        self.bytes += note.content.len() + note.id.len();
        if self.notes.len() == refiner::MAX_NOTES || self.bytes > refiner::MAX_INPUT {
            // An empty input produces InvalidInput for enabled operations.
            self.notes.clear();
            self.bytes = refiner::MAX_INPUT + 1;
            return;
        }
        self.notes.push(RefineNote {
            id: note.id.clone(),
            content: note.content.clone(),
        });
    }
}

pub async fn vault_consolidate(
    State(state): State<Arc<MemoryState>>,
    headers: HeaderMap,
    payload: Payload<ConsolidateRequest>,
) -> Result<Response> {
    let Json(req) = payload.map_err(invalid_json)?;
    let store = VaultStore::from_state(&state);
    let cond = condition(&headers)?;
    let mut report = blocking(move || store.consolidate_if_match(&req, cond.as_deref()))
        .await?
        .for_response();
    if !report.dry_run {
        return Ok(tagged(&report.etag, &report));
    }
    let selected = std::mem::take(&mut report.refinement_notes);
    if selected.notes.len() < 2 && selected.bytes <= refiner::MAX_INPUT {
        return Ok(tagged(&report.etag, &report));
    }
    let input = refiner::ConsolidateRefineInput {
        notes: selected.notes,
    };
    Ok(preview(&state, &report.etag, &report, input).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::Client;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{addr}")
    }

    async fn sidecar(home: &FsPath) -> String {
        let state = Arc::new(MemoryState {
            memory_dir: home.join("memory"),
            sessiongraph_db: Some(home.join("sessiongraph.db")),
            backfill: Default::default(),
            model_manager: ModelManager::new(home),
            home: home.to_path_buf(),
        });
        let base = serve(crate::server::build_app(state, "module-fixture")).await;
        format!("{base}/api/v1")
    }

    async fn send(request: reqwest::RequestBuilder, status: u16) -> Value {
        let response = request.bearer_auth("module-fixture").send().await.unwrap();
        let actual = response.status().as_u16();
        let headers = response.headers().clone();
        let body: Value = response.json().await.unwrap();
        assert_eq!(actual, status, "{body}");
        if let Some(tag) = body["etag"].as_str() {
            assert_eq!(headers[ETAG].to_str().unwrap(), format!("\"{tag}\""));
        }
        body
    }

    #[tokio::test]
    async fn summary_rejects_unsafe_inputs_and_preserves_read_only_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let base = sidecar(dir.path()).await;
        let client = Client::builder().no_proxy().build().unwrap();
        let url = format!("{base}/memory/refiner/summarize");
        let request = |input: Value| client.post(&url).json(&input);
        let text = json!({"text":"  一行🌍\n\nTwo\nThree"});
        assert_eq!(request(text.clone()).send().await.unwrap().status(), 401);
        for invalid in [
            json!({"text":" "}),
            json!({"text":"note", "publish":true}),
            json!({"text":"<private>private data</private>"}),
            json!({"text":"a".repeat(refiner::MAX_INPUT + 1)}),
        ] {
            let result = send(request(invalid), 400).await;
            assert!(!result.to_string().contains("private data"));
        }
        let off = send(request(text.clone()), 200).await;
        assert_eq!(
            off["refiner"],
            json!({
                "advisory_only":true, "source":"deterministic", "fallback_reason":"refiner disabled",
                "value":{"summary":"一行🌍","key_points":["Two","Three"]}
            })
        );
        assert!(!dir.path().join("memory").exists());
        let model = serve(Router::new().route(
            "/v1/chat/completions",
            post(|| async { (StatusCode::UNAUTHORIZED, "unsafe response detail") }),
        ))
        .await;
        let configure = client
            .put(format!("{base}/memory/refiner/config"))
            .json(&json!({
                "mode":"local_model","features":{"summarize":true},
                "local_model":{"endpoint":format!("{model}/v1/chat/completions"),"model":"fixture"}
            }));
        send(configure, 200).await;
        let failure = send(request(text), 200).await;
        assert_eq!(
            failure["refiner"]["fallback_reason"],
            "backend authentication failed"
        );
        assert_eq!(failure["refiner"]["value"], off["refiner"]["value"]);
        assert!(!failure.to_string().contains("unsafe response detail"));
    }

    #[tokio::test]
    async fn sidecar_exposes_all_four_previews_but_never_publishes_advice() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let db_path = home.join("sessiongraph.db");
        flock_sessiongraph::SessionGraphEngine::new(
            flock_sessiongraph::SessionGraphConfig::isolated(&db_path),
        )
        .index(Default::default())
        .unwrap();
        let db = rusqlite::Connection::open(db_path).unwrap();
        db.execute_batch("
            INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
            VALUES ('s', 'codex', '/dev/repo', 1, 2, 's', 2, 10);
            INSERT INTO entry(session_id, seq, time, kind, text)
            VALUES ('s', 7, 2, 'user', '以后使用中文回复'), ('s', 8, 2, 'user', '我偏好短回复');
        ").unwrap();
        drop(db);
        let base = sidecar(home).await;
        let client = Client::builder().no_proxy().build().unwrap();
        let post_to = |path: &str, body: Value| client.post(format!("{base}/{path}")).json(&body);
        let vault = "sessiongraph/vault";
        for (id, title, content, draft) in [
            ("甲", "Tool", "Always use npm", false),
            ("b", "Tool", "Always use yarn", false),
            ("c", "Other", "Always use pnpm", false),
            ("d", "Tool", "unpublished note", true),
        ] {
            send(
                post_to(
                    vault,
                    json!({
                        "id":id,"scope":"workspace","workspace":"repo","type":"project",
                        "title":title,"content":content,"draft":draft
                    }),
                ),
                200,
            )
            .await;
        }
        let learning = "sessiongraph/learning";
        let conflicts = "sessiongraph/conflicts";
        let consolidate = "sessiongraph/vault/consolidate";
        let learn = json!({"action":"preview","source_workspace":"/dev/repo","workspace":"repo"});
        let review = json!({"action":"preview","workspace":"repo"});
        let plan = json!({"dry_run":true,"workspace":"repo"});
        let original = send(post_to(learning, learn.clone()), 200).await;
        assert!(original.get("refiner").is_none());
        assert_eq!(original["candidates"].as_array().unwrap().len(), 2);
        let requests = Arc::new(AtomicUsize::new(0));
        let calls = requests.clone();
        let model = serve(Router::new().route("/v1/chat/completions", post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(headers["authorization"], "Bearer model-fixture");
            let prompt = body["messages"][0]["content"].as_str().unwrap();
            assert!(!prompt.contains("unpublished note"));
            let draft = if prompt.contains("Summarize the note") {
                json!({"summary":"short","key_points":["first"]})
            } else if prompt.contains("Extract durable rules") {
                json!({"candidates":[{"type":"feedback","content":"suggestion only"}]})
            } else if prompt.contains("Explain conflicts") {
                json!({"explanation":"diverge","recommendation":"check","keep_ids":["甲"]})
            } else {
                json!({"groups":[{"title":"example","note_ids":["甲","c"],"summary":"tooling"}]})
            };
            Json(json!({"choices":[{"message":{"content":draft.to_string()},"finish_reason":"stop"}]}))
        }))).await;
        let configure = client.put(format!("{base}/memory/refiner/config")).json(&json!({
            "mode":"local_model",
            "features":{"learn":true,"summarize":true,"conflicts":true,"consolidate":true},
            "local_model":{"endpoint":format!("{model}/v1/chat/completions"),"model":"fixture","api_key":"model-fixture"}
        }));
        let settings = send(configure, 200).await;
        assert!(!settings.to_string().contains("model-fixture"));
        let snapshot = || client.get(format!("{base}/{vault}"));
        let before = send(snapshot(), 200).await;
        let mut learned = send(post_to(learning, learn.clone()), 200).await;
        let reviewed = send(post_to(conflicts, review.clone()), 200).await;
        let planned = send(post_to(consolidate, plan.clone()), 200).await;
        let summary = send(
            post_to("memory/refiner/summarize", json!({"text":"first"})),
            200,
        )
        .await;
        for result in [&learned, &reviewed, &planned, &summary] {
            assert_eq!(result["refiner"]["advisory_only"], true, "{result}");
            assert_eq!(result["refiner"]["source"], "local_model", "{result}");
        }
        assert_eq!(summary["refiner"]["value"]["summary"], "short");
        assert_eq!(
            planned["refiner"]["value"]["groups"][0]["note_ids"],
            json!(["甲", "c"])
        );
        assert_eq!(reviewed["refiner"]["value"]["keep_ids"], json!(["甲"]));
        assert_eq!(
            learned["refiner"]["value"]["candidates"][0]["content"],
            "suggestion only"
        );
        learned.as_object_mut().unwrap().remove("refiner");
        assert_eq!(learned, original);
        assert_eq!(send(snapshot(), 200).await, before);
        let apply = |path: &str, body: Value, preview: &Value| {
            post_to(path, body).header(
                IF_MATCH,
                format!("\"{}\"", preview["etag"].as_str().unwrap()),
            )
        };
        let mut approve = learn;
        approve["action"] = json!("approve");
        approve["id"] = original["candidates"][0]["id"].clone();
        let approved = send(apply(learning, approve, &original), 200).await;
        assert!(approved.get("refiner").is_none());
        let after = send(snapshot(), 200).await;
        assert!(!after.to_string().contains("suggestion only"));
        assert!(
            after["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["content"] == original["candidates"][0]["content"])
        );
        let current = send(post_to(conflicts, review), 200).await;
        let archived = send(
            apply(
                conflicts,
                json!({"workspace":"repo","action":"archive","id":"b"}),
                &current,
            ),
            200,
        )
        .await;
        assert!(archived.get("refiner").is_none());
        let current = send(post_to(consolidate, plan), 200).await;
        let applied = send(
            apply(
                consolidate,
                json!({"workspace":"repo","dry_run":false}),
                &current,
            ),
            200,
        )
        .await;
        assert!(applied.get("refiner").is_none());
        assert_eq!(requests.load(Ordering::SeqCst), 6);
    }
}
