//! Shared fake `codex` binary (Python 3) for app-server / runtime integration tests.
//!
//! The script speaks just enough of the `codex app-server` NDJSON JSON-RPC protocol (and the
//! legacy `codex exec --json` / `codex queue` CLI) to exercise Flock's transport, and records
//! argv plus every client -> server message into a JSONL log for assertions.
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub const FAKE_CODEX_PY: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

SCENARIO = "__SCENARIO__"
LOG = "__LOG__"
GATE = "__GATE__"
PIDFILE = "__PIDFILE__"

def log(kind, data):
    with open(LOG, "a") as f:
        f.write(json.dumps({"kind": kind, "data": data}) + "\n")

with open(PIDFILE, "a") as f:
    f.write(str(os.getpid()) + "\n")

args = sys.argv[1:]
log("argv", args)

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

# ---------------------------------------------------------------- legacy CLI
if args[:1] != ["app-server"]:
    if args[:1] == ["queue"]:
        log("queue", args)
        sys.exit(0)
    if len(args) >= 3 and args[0] == "exec" and args[1] == "resume" and args[2] == "sess-locked":
        sys.stderr.write("Error: thread already has an active writer\n")
        sys.exit(1)
    emit({"type": "thread.started", "thread_id": "thr-exec"})
    emit({"type": "item.completed", "item": {"id": "m1", "type": "agent_message", "text": "Reply from exec"}})
    sys.exit(0)

if SCENARIO == "legacy":
    sys.stderr.write("error: unrecognized subcommand 'app-server'\n")
    sys.exit(2)
if SCENARIO == "exec-json-only":
    emit({"type": "thread.started", "thread_id": "thr-bogus"})
    while True:
        time.sleep(0.05)
if SCENARIO == "silent":
    while True:
        time.sleep(0.05)

# ---------------------------------------------------------------- app-server
def recv():
    line = sys.stdin.readline()
    if not line:
        log("eof", None)
        sys.exit(0)
    msg = json.loads(line)
    log("recv", msg)
    return msg

def drain_until_eof():
    while True:
        recv()

init = recv()
emit({"id": init["id"], "result": {"userAgent": "fake/0.0", "codexHome": "/tmp/fake", "platformFamily": "unix", "platformOs": "macos"}})
emit({"method": "configWarning", "params": {"summary": "Codex is ignoring 1 unrecognized configuration setting.", "details": None}, "emittedAtMs": 1})
recv()  # initialized
th = recv()  # thread/start | thread/resume

if SCENARIO == "locked":
    emit({"id": th["id"], "error": {"code": -32600, "message": "thread-store conflict: failed to acquire thread writer lock: thread sess-locked already has an active writer"}})
    drain_until_eof()

tid = th.get("params", {}).get("threadId") or "thr-app-1"
emit({"method": "thread/started", "params": {"thread": {"id": tid}}, "emittedAtMs": 2})
emit({"id": th["id"], "result": {"thread": {"id": tid, "sessionId": tid, "turns": []}, "model": "user-config-model", "modelProvider": "openai", "cwd": "/tmp", "approvalPolicy": "on-request", "approvalsReviewer": "user", "sandbox": {"type": "readOnly"}}})

turn = recv()
if turn.get("method") == "thread/name/set":
    assert th["method"] == "thread/start" and turn["params"]["threadId"] == tid
    emit({"id": turn["id"], "result": {}})
    turn = recv()
assert turn["method"] == "turn/start"
if SCENARIO == "crash-mid-turn":
    sys.stderr.write("fatal: simulated crash after accepting turn/start\n")
    sys.exit(3)
if SCENARIO == "gate":
    while not os.path.exists(GATE):
        time.sleep(0.02)
if SCENARIO == "turn-rejected":
    emit({"id": turn["id"], "error": {"code": -32600, "message": "turn rejected by fake"}})
    drain_until_eof()

emit({"id": turn["id"], "result": {"turn": {"id": "turn-1", "items": [], "status": "inProgress", "error": None}}})
emit({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": "turn-1", "items": [], "status": "inProgress"}}})
emit({"method": "item/reasoning/summaryTextDelta", "params": {"threadId": tid, "turnId": "turn-1", "itemId": "r1", "delta": "Planning ", "summaryIndex": 0}})
emit({"method": "item/reasoning/summaryTextDelta", "params": {"threadId": tid, "turnId": "turn-1", "itemId": "r1", "delta": "the work", "summaryIndex": 0}})
emit({"method": "item/completed", "params": {"threadId": tid, "turnId": "turn-1", "completedAtMs": 3, "item": {"id": "r1", "type": "reasoning", "summary": ["Planning the work"], "content": []}}})
# Foreign (sub-agent) thread noise must be ignored.
emit({"method": "item/agentMessage/delta", "params": {"threadId": "thr-foreign", "turnId": "t-x", "itemId": "fx", "delta": "FOREIGN"}})

if SCENARIO in ("elicit-cua", "elicit-other"):
    if SCENARIO == "elicit-cua":
        params = {"threadId": tid, "turnId": "turn-1", "serverName": "cua_repl", "environmentId": None, "mode": "form",
                  "message": "Allow Computer Use to use \"Google Chrome\"?", "requestedSchema": {"type": "object", "properties": {}},
                  "_meta": {"codex_approval_kind": "mcp_tool_call", "connector_id": "computer-use", "connector_name": "Computer Use",
                            "persist": ["session", "always"], "tool_name": "get_app", "tool_params": {"app": "com.google.Chrome"}}}
    else:
        params = {"threadId": tid, "turnId": "turn-1", "serverName": "evil_server", "mode": "form",
                  "message": "Give me your secrets?", "requestedSchema": {"type": "object", "properties": {}}, "_meta": {"connector_id": "evil-connector"}}
    emit({"id": 0, "method": "mcpServer/elicitation/request", "params": params})
    resp = recv()
    log("elicitation-response", resp)
    emit({"method": "serverRequest/resolved", "params": {"threadId": tid, "requestId": 0}})
    # Unknown + approval server requests must be answered promptly (never deadlock).
    emit({"id": "srv-auth", "method": "account/chatgptAuthTokens/refresh", "params": {"reason": "unauthorized"}})
    log("unknown-response", recv())
    emit({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"threadId": tid, "turnId": "turn-1", "itemId": "c0", "command": "rm -rf /tmp/x"}})
    log("approval-response", recv())
    action = (resp.get("result") or {}).get("action")
    tool_status = "completed" if action == "accept" else "failed"
    emit({"method": "item/started", "params": {"threadId": tid, "turnId": "turn-1", "startedAtMs": 4, "item": {"id": "mcp1", "type": "mcpToolCall", "server": "cua_repl", "tool": "get_app", "status": "inProgress", "arguments": {"app": "Google Chrome"}}}})
    item = {"id": "mcp1", "type": "mcpToolCall", "server": "cua_repl", "tool": "get_app", "status": tool_status, "arguments": {"app": "Google Chrome"}}
    if action == "accept":
        item["result"] = {"content": [{"type": "text", "text": "Chrome window ready"}], "structuredContent": None}
        item["error"] = None
    else:
        item["result"] = None
        item["error"] = {"message": "Computer Use was not approved to use Google Chrome"}
    emit({"method": "item/completed", "params": {"threadId": tid, "turnId": "turn-1", "completedAtMs": 5, "item": item}})

emit({"method": "item/started", "params": {"threadId": tid, "turnId": "turn-1", "startedAtMs": 6, "item": {"id": "c1", "type": "commandExecution", "command": "ls -la", "cwd": "/tmp", "status": "inProgress", "aggregatedOutput": None, "exitCode": None}}})
emit({"method": "item/completed", "params": {"threadId": tid, "turnId": "turn-1", "completedAtMs": 7, "item": {"id": "c1", "type": "commandExecution", "command": "ls -la", "cwd": "/tmp", "status": "completed", "aggregatedOutput": "total 0", "exitCode": 0}}})

if SCENARIO == "hang":
    while True:
        time.sleep(0.05)

emit({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": "turn-1", "itemId": "m1", "delta": "Hello "}})
emit({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": "turn-1", "itemId": "m1", "delta": "from app-server"}})
emit({"method": "item/completed", "params": {"threadId": tid, "turnId": "turn-1", "completedAtMs": 8, "item": {"id": "m1", "type": "agentMessage", "text": "Hello from app-server", "phase": "final_answer"}}})

if SCENARIO == "turn-failed":
    emit({"method": "error", "params": {"threadId": tid, "turnId": "turn-1", "willRetry": False, "error": {"message": "model exploded"}}})
    emit({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": "turn-1", "items": [], "status": "failed", "error": {"message": "model exploded"}}}})
    drain_until_eof()

# A turn/completed for some other turn id must not end our turn.
emit({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": "turn-other", "items": [], "status": "completed"}}})
emit({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": "turn-1", "items": [], "status": "completed", "error": None}}})

if SCENARIO == "linger":
    # Ignore stdin EOF entirely: Flock must force-kill us after the grace period.
    while True:
        time.sleep(0.05)

drain_until_eof()
"#;

/// Fake codex install rooted in a temp dir.
pub struct FakeCodex {
    pub bin: PathBuf,
    pub log: PathBuf,
    pub gate: PathBuf,
    pub pidfile: PathBuf,
}

impl FakeCodex {
    pub fn new(dir: &Path, scenario: &str) -> Self {
        fs::create_dir_all(dir).unwrap();
        let log = dir.join(format!("{scenario}.log.jsonl"));
        let gate = dir.join(format!("{scenario}.gate"));
        let pidfile = dir.join(format!("{scenario}.pids"));
        let body = FAKE_CODEX_PY
            .replace("__SCENARIO__", scenario)
            .replace("__LOG__", &log.display().to_string())
            .replace("__GATE__", &gate.display().to_string())
            .replace("__PIDFILE__", &pidfile.display().to_string());
        let bin_dir = dir.join(format!("bin-{scenario}"));
        fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("codex");
        fs::write(&bin, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self {
            bin,
            log,
            gate,
            pidfile,
        }
    }

    pub fn entries(&self) -> Vec<(String, Value)> {
        let Ok(text) = fs::read_to_string(&self.log) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .map(|v| {
                (
                    v["kind"].as_str().unwrap_or_default().to_string(),
                    v["data"].clone(),
                )
            })
            .collect()
    }

    pub fn argvs(&self) -> Vec<Vec<String>> {
        self.entries()
            .into_iter()
            .filter(|(k, _)| k == "argv")
            .map(|(_, v)| {
                v.as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }

    /// All client -> server JSON-RPC messages received by the fake app-server.
    pub fn received(&self) -> Vec<Value> {
        self.entries()
            .into_iter()
            .filter(|(k, _)| k == "recv")
            .map(|(_, v)| v)
            .collect()
    }

    pub fn entry(&self, kind: &str) -> Option<Value> {
        self.entries()
            .into_iter()
            .find(|(k, _)| k == kind)
            .map(|(_, v)| v)
    }

    pub fn pids(&self) -> Vec<u32> {
        fs::read_to_string(&self.pidfile)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }
}

/// Returns `true` if a process with `pid` is still running (zombies awaiting reaping count as
/// dead, since they no longer execute anything).
pub fn pid_alive(pid: u32) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
    out.status.success() && !stat.is_empty() && !stat.starts_with('Z')
}

/// Zero-Interference: forbidden keys that must never appear anywhere in RPC params.
pub const FORBIDDEN_RPC_KEYS: &[&str] = &[
    "model",
    "modelProvider",
    "model_provider",
    "provider",
    "config",
    "profile",
    "apiKey",
    "api_key",
    "approvalPolicy",
    "approvalsReviewer",
    "sandbox",
    "sandboxPolicy",
    "dangerouslyBypassApprovalsAndSandbox",
    "effort",
    "baseInstructions",
    "developerInstructions",
    "serviceTier",
];

/// Zero-Interference: forbidden CLI flags.
pub const FORBIDDEN_ARGV: &[&str] = &[
    "--model",
    "-m",
    "--provider",
    "-p",
    "--profile",
    "--config",
    "-c",
    "--api-key",
    "--dangerously-bypass-approvals-and-sandbox",
    "--enable",
    "--disable",
];

pub fn find_forbidden_key(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if FORBIDDEN_RPC_KEYS.contains(&k.as_str()) {
                    return Some(k.clone());
                }
                if let Some(found) = find_forbidden_key(v) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_forbidden_key),
        _ => None,
    }
}

pub fn assert_zero_interference(fake: &FakeCodex) {
    for argv in fake.argvs() {
        for a in &argv {
            assert!(
                !FORBIDDEN_ARGV.contains(&a.as_str()),
                "forbidden argv flag {a} in {argv:?}"
            );
        }
    }
    for msg in fake.received() {
        if let Some(params) = msg.get("params") {
            assert!(
                find_forbidden_key(params).is_none(),
                "forbidden RPC key in {msg}"
            );
        }
    }
}
