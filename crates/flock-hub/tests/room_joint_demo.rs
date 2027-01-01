//! T13/T17/T22. Run with FLOCK_TEST_DESKTOP=1 to use the real Desktop
//! components for confirmation, WS + history, supplement, pause/resume and stop.
//! FLOCK_JOINT_DEMO_TRACE optionally receives a redacted JSON evidence file.
#[path = "room_joint/demo.rs"]
mod demo;
#[path = "room_joint/mcp.rs"]
mod mcp;
#[path = "room_joint/remote.rs"]
mod remote;
use demo::{Hub, Turn, field};
use flock_core::{DeliveryRecord, DeliveryStatus, FlockError};
use serde_json::{Value, json};

const ROOT: &str = "检查项目并给出最终结论";
const SECOND: &str = "再次检查项目并给出最终结论";
const SUPPLEMENT: &str = "补充本请求，请同时检查测试覆盖";
const PROGRESS: &str = "进度：项目检查完成，等待复核";
const QUESTION: &str = "请复核项目中测试覆盖是否充足";
const MENTION: &str = "@codex 请复核项目中测试覆盖是否充足";
const REVIEW: &str = "C2 已复核：测试覆盖充足";
const FINAL: &str = "最终结论：项目检查通过，C2 已复核";
const LATE: &str = "迟到的检查结果 @codex 请复核";

fn route(peer: &str, session: &str) -> Value {
    json!({"peer_id":peer,"session_strategy":{"kind":"existing","session_id":session}})
}
fn single(session: &str) -> Value {
    json!({"targets":["claude"],"routes":[route("claude",session)]})
}

#[derive(Default)]
struct Trace(Vec<Value>);
impl Trace {
    fn event(&mut self, event: &str, data: Value) {
        self.0.push(
            json!({"seq":self.0.len()+1,"at":flock_core::now_unix_ms(),"event":event,"data":data}),
        );
    }
    fn start(&mut self, turn: &Turn, session: &str, input: &str) {
        let row = &turn.row;
        assert_eq!(turn.req.session_key, session);
        assert_eq!(turn.req.messages[0].id, input);
        self.event(
            "start",
            json!({"room":row.room_id,"peer":row.target_peer,"session":row.target_session,
            "cwd":std::path::Path::new(&turn.project).file_name().unwrap().to_str(),
            "input_id":input,"input":turn.req.messages[0].content,"attempt":row.attempts,"status":row.status,
            "delivery_id":row.id,"started_ms":row.updated_at}),
        );
    }
    fn end(&mut self, row: &DeliveryRecord, output: Option<&str>) {
        self.event("finish",json!({"delivery_id":row.id,"status":row.status,"output":output,"ended_ms":row.updated_at}));
    }
    fn message(&mut self, row: &Value) {
        let mut data = json!({});
        for key in [
            "id",
            "room_id",
            "channel_id",
            "actor",
            "from_peer",
            "from_session",
            "content",
            "reply_to",
            "targets",
            "hop_count",
            "request_id",
            "root_request_id",
            "request_status",
            "request_status_rev",
            "root_request_status",
            "root_request_status_rev",
            "parent_turn_id",
            "turn_id",
            "return_peer",
            "return_session",
            "source_message_id",
            "return_message_id",
            "return_channel_id",
            "created_at",
            "request_stopped",
            "round_id",
            "round_authority_epoch",
            "purpose",
        ] {
            if row.get(key).is_some() {
                data[key] = row[key].clone();
            }
        }
        self.event("ws_history", data);
    }
}

async fn success(h: &mut Hub, audit: &mut Trace) -> (String, String) {
    if h.desktop {
        h.ui("T22A", &[]).await;
        audit.event("desktop", json!({"phase":"T22A","confirmed":["preview","send","replay","ws_and_history_controls"]}));
    } else {
        h.human("R", ROOT, single("Claude-R")).await;
    }
    let root = h.message("R", ROOT).id;
    let row = h.check_message("R", &root).await;
    assert_eq!(row["request_id"], root);
    assert_eq!(row["request_status"], "pending_answer");
    assert_eq!(row["targets"], json!(["claude"]));
    assert_eq!(row["channel_id"], "main");
    audit.message(&row);
    let first = h.next().await;
    audit.start(&first, "Claude-R", &root);
    let other = h.human("S", "只检查项目 S", single("Claude-S")).await;
    let other_id = field(&other, "message_id");
    let s = h.check_message("S", other_id).await;
    assert_eq!(s["root_request_id"], other_id);
    audit.message(&s);
    let parallel = h.next().await;
    audit.start(&parallel, "Claude-S", other_id);
    let progress = h
        .tool(
            "flock_send",
            json!({"room_id":"R","from_session":"Claude-R","reply_to":root,
        "targets":[{"peer_id":"human"}],"purpose":"progress","content":PROGRESS}),
        )
        .await;
    let p = h.check_message("R", field(&progress, "message_id")).await;
    assert_eq!(p["root_request_id"], root);
    assert_eq!(p["content"], PROGRESS);
    assert_eq!(p["purpose"], "progress");
    assert_eq!(p["request_status"], "pending_answer");
    assert_eq!(progress["request_status"], p["request_status"]);
    assert_eq!(progress["request_status_rev"], p["request_status_rev"]);
    audit.message(&p);
    let question = h
        .tool(
            "flock_send",
            json!({"room_id":"R","from_session":"Claude-R","parent_message_id":root,
        "channel_peers":["claude","codex"],"targets":[route("codex","C2")],"content":QUESTION}),
        )
        .await;
    let qid = field(&question, "message_id");
    let channel = field(&question, "channel_id");
    assert_ne!(channel, "main");
    let q = h.check_message("R", qid).await;
    assert_eq!(q["request_id"], qid);
    assert_eq!(q["root_request_id"], root);
    assert_eq!(q["parent_turn_id"], first.row.id);
    assert_eq!(q["return_channel_id"], "main");
    assert_eq!(q["return_peer"], "claude");
    assert_eq!(q["return_session"], "Claude-R");
    assert!(q["reply_to"].is_null());
    let key = h
        .state
        .store
        .get_room_channel("R", channel)
        .unwrap()
        .unwrap()
        .canonical_key_json;
    let members: Vec<(String, String)> = serde_json::from_str(&key).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].0, members[1].0);
    assert_eq!(members[0].1, "claude");
    assert_eq!(members[1].1, "codex");
    audit.event(
        "channel",
        json!({"room":"R","channel_id":channel,"participants":members}),
    );
    audit.message(&q);
    let before = h.deliveries(qid);
    assert_eq!(before.len(), 1);
    let (c1, anonymous, s) = tokio::join!(
        h.observe("R", channel, "&session_id=C1"),
        h.observe("R", channel, ""),
        h.observe("S", "main", "&session_id=C2")
    );
    for page in [c1, anonymous] {
        if page["timed_out"] == true {
            assert_eq!(
                page["status_snapshot"]["unresolved_deliveries"][0]["message_id"], qid,
                "{page}"
            );
        } else {
            assert_eq!(page["messages"][0]["id"], qid, "{page}");
        }
    }
    assert!(
        s["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] == other_id)
    );
    assert_eq!(h.deliveries(qid), before);
    audit.event(
        "observers",
        json!({"claimed":[],"listeners":["R/C1","R/no_session","S/C2"]}),
    );
    audit.end(&h.finish(first, Ok(MENTION)).await, Some(MENTION));
    let mention = h.message("R", MENTION);
    assert!(h.deliveries(&mention.id).is_empty());
    let echoed = h.check_message("R", &mention.id).await;
    assert_eq!(echoed["purpose"], "message");
    assert_eq!(echoed["targets"], json!([]));
    audit.message(&echoed);
    let turn = h.next().await;
    audit.start(&turn, "C2", qid);
    assert_eq!(turn.req.messages[0].hop_count, 1);
    assert_eq!(parallel.req.messages[0].hop_count, 0);
    audit.end(
        &h.finish(parallel, Ok("S 检查完成")).await,
        Some("S 检查完成"),
    );
    let other_result = h.message("S", "S 检查完成");
    assert_eq!(other_result.reply_to.as_deref(), Some(other_id));
    assert_eq!(other_result.hop_count, 1);
    let s = h.check_message("S", &other_result.id).await;
    assert_eq!(s["root_request_id"], other_id);
    assert_eq!(s["request_status"], "delivered");
    audit.message(&s);
    audit.end(&h.finish(turn, Ok(REVIEW)).await, Some(REVIEW));
    let review = h.message("R", REVIEW);
    assert_eq!(review.hop_count, 2);
    let r = h.check_message("R", &review.id).await;
    assert_eq!(r["root_request_id"], root);
    assert_eq!(r["channel_id"], channel);
    assert_eq!(r["reply_to"], qid);
    assert_eq!(r["from_session"], "C2");
    assert_eq!(r["root_request_status"], "pending_summary");
    audit.message(&r);
    let back = h.next().await;
    audit.start(&back, "Claude-R", &review.id);
    let original = h.get(&format!("rooms/R/messages?message_id={root}")).await;
    let original = &original["messages"][0];
    assert_eq!(original["request_status"], "pending_summary");
    audit.event("review_ready", json!({"request_id":root,"child":qid,
        "request_status":original["request_status"],"revision":original["request_status_rev"],
        "recipient":back.row.target_peer,"session":back.row.target_session,"delivery_id":back.row.id}));
    let rounds = h.get("rooms/R/rounds").await;
    assert_eq!(rounds.as_array().unwrap().len(), 1, "{rounds}");
    let round = &rounds[0];
    assert_eq!(round["coordinator_peer"], "claude");
    assert_eq!(round["root_id"], root);
    assert_eq!(round["status"], "open");
    assert_eq!(h.get("rooms/S/rounds").await, json!([]));
    audit.event("round", round.clone());
    let summary = h
        .tool(
            "flock_room_summary",
            json!({"room_id":"R","operation":"set","base_rev":0,
        "round_id":round["round_id"],"expected_round_authority_epoch":round["authority_epoch"],
        "source_message_id":review.id,"content":FINAL}),
        )
        .await;
    assert_eq!(summary["summary"]["source_message_id"], review.id);
    audit.event("summary", summary["summary"].clone());
    audit.end(&h.finish(back, Ok(FINAL)).await, Some(FINAL));
    let result = h.message("R", FINAL);
    assert_eq!(result.hop_count, 3);
    audit.event(
        "independent_hops",
        json!({"R":{"root":root,"review":review.hop_count,"final":result.hop_count},
               "S":{"root":other_id,"final":other_result.hop_count}}),
    );
    let row = h.check_message("R", &result.id).await;
    assert_eq!(row["request_id"], root);
    assert_eq!(row["root_request_id"], root);
    assert_eq!(row["channel_id"], "main");
    assert_eq!(row["reply_to"], root);
    assert_eq!(row["from_session"], "Claude-R");
    assert_eq!(row["return_peer"], "human");
    assert_eq!(row["request_status"], "delivered");
    assert!(
        row["request_status_rev"].as_u64().unwrap()
            > original["request_status_rev"].as_u64().unwrap()
    );
    let child = h.get(&format!("rooms/R/messages?message_id={qid}")).await;
    assert_eq!(child["messages"][0]["request_status"], "delivered");
    assert_eq!(child["messages"][0]["root_request_status"], "delivered");
    let page = h.get("rooms/R/messages?channel_id=main").await;
    let finals: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| {
            m["request_id"] == root && matches!(m["purpose"].as_str(), Some("answer" | "final"))
        })
        .collect();
    assert_eq!(finals.len(), 1, "{page}");
    assert_eq!(finals[0]["id"], result.id);
    assert_eq!(finals[0]["targets"], json!(["human"]));
    assert_eq!(finals[0]["deliveries"][0]["status"], "delivered");
    audit.message(&row);
    audit.event(
        "final_delivery",
        json!({"request_id":root,"message_id":result.id,
        "source_message_id":review.id,"recipient":"human","count":finals.len(),
        "evidence":"main channel HTTP history and UI WebSocket"}),
    );
    assert_eq!(h.state.store.list_room_messages("S", 100).unwrap().len(), 2);
    h.idle().await;
    (result.id, review.id)
}

async fn pause(h: &mut Hub, audit: &mut Trace, result: &str, review: &str) -> String {
    if h.desktop {
        h.ui(
            "T22B",
            &[
                ("FLOCK_TEST_RESULT_ID", result),
                ("FLOCK_TEST_REVIEW_ID", review),
            ],
        )
        .await;
        audit.event("desktop", json!({"phase":"T22B","result_id":result,"source_id":review,
            "confirmed":["jump_to_source","draft_isolation","attachment_upload","reply_isolation","supplement","pause"]}));
    } else {
        let original = h.human("R", SECOND, single("Claude-R")).await;
        let mut addition = single("Claude-R");
        addition["supplement_request_id"] = original["request_id"].clone();
        h.human("R", SUPPLEMENT, addition).await;
        h.post("rooms/R/pause", &json!({})).await;
    }
    let id = h.message("R", SECOND).id;
    let addition = h.message("R", SUPPLEMENT).id;
    for msg in [&id, &addition] {
        let row = h.check_message("R", msg).await;
        assert_eq!(row["request_id"], id);
        assert_eq!(row["root_request_id"], id);
        audit.message(&row);
    }
    assert!(h.state.store.is_room_paused("R").unwrap());
    assert!(!h.state.store.is_room_paused("S").unwrap());
    h.tick().await;
    for msg in [&id, &addition] {
        let row = &h.deliveries(msg)[0];
        assert_eq!(row.attempts, 0);
        assert_eq!(row.status, DeliveryStatus::WaitingIdle);
    }
    audit.event(
        "pause",
        json!({"request_id":id,"supplement":addition,"attempts":0}),
    );
    id
}

async fn stop(h: &mut Hub, audit: &mut Trace, id: &str) {
    assert!(h.state.store.is_room_paused("R").unwrap());
    h.tick().await;
    assert_eq!(h.deliveries(id)[0].attempts, 0);
    audit.event("reopen", json!({"paused":true,"request_id":id}));
    let turn = if h.desktop {
        let ui = h.ui("T22C", &[("FLOCK_TEST_REQUEST_ID", id)]);
        let driver = async {
            tokio::time::timeout(std::time::Duration::from_secs(70), async {
                while h.state.store.is_room_paused("R").unwrap() {
                    h.state.queue_notify.notified().await;
                }
            })
            .await
            .expect("Desktop did not resume the room");
            h.next().await
        };
        let (_, turn) = tokio::join!(ui, driver);
        turn
    } else {
        h.post("rooms/R/resume", &json!({})).await;
        h.next().await
    };
    assert!(!h.state.store.is_room_paused("R").unwrap());
    audit.event("resume", json!({"request_id":id}));
    audit.start(&turn, "Claude-R", id);
    if h.desktop {
        assert!(h.state.store.request_is_stopped(id).unwrap());
        audit.event("desktop", json!({"phase":"T22C","request_id":id,"confirmed":["resume","stop","per_target_status"]}));
    }
    let stopped = h.post(&format!("requests/{id}/stop"), &json!({})).await;
    let statuses = stopped["targets"].as_array().unwrap();
    assert_eq!(statuses.len(), 2);
    assert!(
        statuses
            .iter()
            .any(|s| s["delivery_id"] == turn.row.id && s["stop_status"] == "unconfirmed")
    );
    assert!(statuses.iter().any(|s| s["stop_status"] == "stopped"));
    audit.event("stop", json!({"request_id":id,"targets":statuses}));
    assert_eq!(h.deliveries(&h.message("R", SUPPLEMENT).id)[0].attempts, 0);
    audit.end(&h.finish(turn, Ok(LATE)).await, Some(LATE));
    let late = h.message("R", LATE);
    assert_eq!(late.reply_to.as_deref(), Some(id));
    assert!(
        h.deliveries(&late.id)
            .iter()
            .all(|d| d.target_peer == "human")
    );
    let row = h.check_message("R", &late.id).await;
    assert_eq!(row["request_stopped"], true);
    assert_eq!(row["request_status"], "stopped");
    audit.message(&row);
    h.idle().await;
    let mut fresh = single("Claude-R");
    fresh["reply_to"] = json!(id);
    let next = h.human("R", "独立请求，重新检查", fresh).await;
    let fresh_id = field(&next, "message_id");
    assert_ne!(fresh_id, id);
    assert_eq!(next["root_request_id"], fresh_id);
    audit.message(&h.check_message("R", fresh_id).await);
    let new = h.next().await;
    audit.start(&new, "Claude-R", fresh_id);
    const REPLY: &str = "独立请求检查完成";
    audit.end(&h.finish(new, Ok(REPLY)).await, Some(REPLY));
    let result = h.message("R", REPLY);
    assert_eq!(result.reply_to.as_deref(), Some(fresh_id));
    audit.message(&h.check_message("R", &result.id).await);
    h.idle().await;
}

async fn partial(h: &mut Hub, audit: &mut Trace) {
    let multi = h
        .human(
            "R",
            "请分别提交独立意见",
            json!({
                "reply_strategy":"all","targets":["claude","codex"],
                "routes":[route("claude","Claude-R"),route("codex","C2")]
            }),
        )
        .await;
    let id = field(&multi, "message_id");
    audit.message(&h.check_message("R", id).await);
    let first = h.next().await;
    let second = h.next().await;
    const REPLY: &str = "Claude 已提交独立意见";
    for call in [&first, &second] {
        let codex = call.req.peer.id == "codex";
        audit.start(call, if codex { "C2" } else { "Claude-R" }, id);
    }
    for call in [first, second] {
        let codex = call.req.peer.id == "codex";
        if codex {
            let err = FlockError::Internal("simulated C2 failure".into());
            audit.end(&h.finish(call, Err(err)).await, None);
        } else {
            audit.end(&h.finish(call, Ok(REPLY)).await, Some(REPLY));
        }
    }
    let result = h.message("R", REPLY);
    assert_eq!(result.reply_to.as_deref(), Some(id));
    audit.message(&h.check_message("R", &result.id).await);
    let page = h.get(&format!("rooms/R/messages?message_id={id}")).await;
    assert_eq!(page["messages"][0]["request_status"], "partial_success");
    let rows = page["messages"][0]["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r["target_peer"] == "codex" && r["status"] == "failed")
    );
    assert!(
        rows.iter()
            .any(|r| r["target_peer"] == "claude" && r["status"] == "delivered")
    );
    audit.event(
        "partial_failure",
        json!({"request_id":id,"deliveries":rows,"request_status":page["messages"][0]["request_status"],
            "revision":page["messages"][0]["request_status_rev"]}),
    );
    h.idle().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn t22_desktop_to_hub_review_restart_and_remote_delivery() {
    let dir = tempfile::tempdir().unwrap();
    demo::seed(dir.path());
    let mut hub = Hub::start(dir.path()).await;
    let mut trace = Trace::default();
    trace.event(
        "fixture",
        json!({"rooms":["R","S"],"members":["human","claude","codex","pi","dsh"],
        "observers":["pi","dsh"],"human_input":if hub.desktop{"Desktop"}else{"HTTP"}}),
    );
    let (result, review) = success(&mut hub, &mut trace).await;
    let id = pause(&mut hub, &mut trace, &result, &review).await;
    hub.close().await;
    let mut hub = Hub::start(dir.path()).await;
    stop(&mut hub, &mut trace, &id).await;
    partial(&mut hub, &mut trace).await;
    let mut starts = json!({"Claude-R":0,"Claude-S":0,"C1":0,"C2":0,"pi":0,"dsh":0});
    for event in trace.0.iter().filter(|e| e["event"] == "start") {
        let session = field(&event["data"], "session");
        starts[session] = json!(starts[session].as_u64().unwrap() + 1);
    }
    assert_eq!(
        starts,
        json!({"Claude-R":5,"Claude-S":1,"C1":0,"C2":2,"pi":0,"dsh":0})
    );
    let mut report = json!({"scenario":"1.1","desktop":hub.desktop,"starts":starts,
        "result":result,"review":review,"events":trace.0});
    hub.close().await;
    report["federation"] = remote::demo(dir.path()).await;
    if let Some(path) = std::env::var_os("FLOCK_JOINT_DEMO_TRACE") {
        let output = serde_json::to_string_pretty(&report).unwrap();
        assert!(!output.contains(&dir.path().to_string_lossy().replace('\\', "\\\\")));
        std::fs::write(path, output + "\n").unwrap();
    }
    println!("T22 starts: {}", report["starts"]);
}
