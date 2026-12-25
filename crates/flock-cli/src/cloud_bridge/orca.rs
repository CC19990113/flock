//! Orca's supported JSON CLI. Pin one chat to one Flock room and never read a terminal.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

// Accepted IDs keep their original on-disk representation. An uncertain send may only
// replay its receipt, never start a fresh request for the same delivery.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Request {
    Accepted(String),
    Unconfirmed { retry_request: String },
}

struct CliOutput {
    success: bool,
    json: Value,
}

impl CliOutput {
    fn result(mut self, action: &str) -> Result<Value> {
        if action == "wait" && self.json["result"]["status"] == "timed_out" {
            bail!("Orca is still waiting for approval or completion");
        }
        ensure!(
            self.success && self.json["ok"] == true,
            "Orca agent {action} failed"
        );
        Ok(self.json["result"].take())
    }

    fn uncertain_send_id(&self) -> Option<&str> {
        let err = &self.json["error"];
        if self.json["ok"] != false
            || !matches!(
                err["code"].as_str()?,
                "runtime_timeout" | "runtime_unavailable" | "operation_unknown"
            )
        {
            return None;
        }
        let id = err["data"]["orchestrationRequestId"].as_str()?;
        // Only the UUID is safe to persist and pass back to Orca, never the error body.
        (id.len() == 36 && uuid::Uuid::try_parse(id).is_ok()).then_some(id)
    }
}

pub(super) struct Chat {
    pub room: String,
    pub session: String,
    executable: PathBuf,
}

impl Chat {
    pub fn new(room: String, session: String, executable: Option<PathBuf>) -> Result<Self> {
        let session = session
            .strip_prefix("orca_session_id:")
            .unwrap_or(&session)
            .to_owned();
        ensure!(
            !room.trim().is_empty() && !session.trim().is_empty(),
            "supply an Orca chat and Flock room ID"
        );
        let program = if cfg!(target_os = "linux") {
            "orca-ide"
        } else {
            "orca"
        };
        Ok(Self {
            room,
            session,
            executable: executable.unwrap_or_else(|| program.into()),
        })
    }

    async fn invoke(&self, action: &str, args: &[&str]) -> Result<CliOutput> {
        let mut cmd = Command::new(&self.executable);
        cmd.arg("agent")
            .arg(action)
            .args(args)
            .arg("--json")
            .kill_on_drop(true)
            .stdin(Stdio::null());
        for var in [
            "FLOCK_CLOUD_TOKEN",
            "FLOCK_ADMIN_TOKEN",
            "FLOCK_AUTH_TOKEN",
            "GPTBOTS_API_KEY",
            "XAI_API_KEY",
        ] {
            cmd.env_remove(var);
        }
        let seconds = if action == "wait" { 165 } else { 20 };
        let output = tokio::time::timeout(Duration::from_secs(seconds), cmd.output())
            .await
            .context("Orca CLI timed out")?
            .context("could not run the Orca CLI")?;
        Ok(CliOutput {
            success: output.status.success(),
            json: serde_json::from_slice(&output.stdout).context("expected Orca CLI JSON")?,
        })
    }

    pub async fn send(&self, text: &str, retry: Option<&str>) -> Result<Request> {
        let id = format!("orca_session_id:{}", self.session);
        let mut args = vec!["--id", &id, "--text", text];
        if let Some(request) = retry {
            args.extend(["--retry-request", request]);
        }
        let output = self.invoke("send", &args).await?;
        if retry.is_none()
            && let Some(request) = output.uncertain_send_id()
        {
            return Ok(Request::Unconfirmed {
                retry_request: request.to_owned(),
            });
        }
        let result = output.result("send")?;
        let receipt = &result["receipt"];
        ensure!(
            result["status"] == "accepted"
                && receipt["kind"] == "chat"
                && receipt["orcaSessionId"] == self.session,
            "Orca did not accept the message into the designated chat"
        );
        let request = receipt["requestId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing Orca request ID")?;
        ensure!(
            retry.is_none_or(|id| id == request),
            "Orca returned a different receipt"
        );
        Ok(Request::Accepted(request.to_owned()))
    }

    pub async fn wait_and_read(&self, request: &str, text: &str) -> Result<String> {
        let wait = self
            .invoke("wait", &["--request-id", request, "--timeout", "140"])
            .await?
            .result("wait")?;
        ensure!(
            wait["requestId"] == request
                && wait["status"] == "done"
                && wait["turn"] == "own"
                && wait["outcome"] == "success"
                && wait["orcaSessionId"]
                    .as_str()
                    .is_none_or(|id| id == self.session),
            "Orca could not verify a successful, unshared turn"
        );
        let id = format!("orca_session_id:{}", self.session);
        let read = self
            .invoke("read", &["--id", &id, "--limit", "100"])
            .await?
            .result("read")?;
        self.extract_reply(&read, text)
    }

    pub(super) fn extract_reply(&self, read: &Value, text: &str) -> Result<String> {
        ensure!(
            read["orcaSessionId"] == self.session
                && read["kind"] == "chat"
                && read["source"] == "chat",
            "Orca chat mismatch"
        );
        // wait proves the request finished. read is a separate snapshot of the latest turn.
        ensure!(
            read["state"] == "done",
            "Orca history does not confirm a completed turn"
        );
        let (reply, earlier) = read["entries"]
            .as_array()
            .and_then(|entries| entries.split_last())
            .context("missing Orca chat entries")?;
        let prompt = earlier
            .iter()
            .rev()
            .find(|e| e["kind"] == "message" && e["role"] == "user")
            .context("missing Orca prompt")?;
        // agentChatEntryOf applies JavaScript String.trim() to displayed message text.
        let displayed =
            text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{0085}'));
        ensure!(
            prompt["text"] == displayed && prompt["shortened"] != true,
            "the latest Orca turn belongs to another prompt"
        );
        ensure!(
            reply["kind"] == "message" && reply["role"] == "assistant",
            "no final Orca assistant reply"
        );
        ensure!(reply["shortened"] != true, "Orca reply was truncated");
        Ok(reply["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("empty Orca reply")?
            .to_owned())
    }
}
