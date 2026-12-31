//! Queue state is shared across projects that reference the same GitHub repository.
//! Only explicit administrator commands can change order or authorize an operation.
mod merge;
mod repair;
use super::{
    FlockStore, gh,
    service::{board, invalid, roots},
};
use crate::{routes::ApiResult, state::HubState};
use axum::{Json, extract::State, http::HeaderMap};
use flock_core::{FlockError, Result};
pub(super) use merge::{Approval, Writer, approve, recheck};
pub(super) use repair::tick;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Queue {
    pub version: i64,
    paused: bool,
    items: Vec<Entry>,
    pending: Option<merge::Operation>,
    history: Vec<merge::Operation>,
    #[serde(default)]
    repairs: Vec<repair::Repair>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    number: u32,
    after: Option<u32>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Approve {
        approval: Approval,
    },
    Recheck,
    Handoff {
        id: String,
    },
    Repair {
        number: u32,
        revision: i64,
        agent: String,
    },
    StopRepair {
        number: u32,
    },
    Add {
        numbers: Vec<u32>,
    },
    Remove {
        number: u32,
    },
    Depend {
        number: u32,
        after: Option<u32>,
    },
    Move {
        number: u32,
        up: bool,
    },
    Pause {
        paused: bool,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    root: String,
    repo: String,
    version: i64,
    action: Action,
}

impl Queue {
    pub(super) fn load(store: &FlockStore, id: i64) -> Result<Self> {
        let Some((version, payload)) = store.github_queue(id)? else {
            return Ok(Self::default());
        };
        let mut queue: Self = serde_json::from_str(&payload)
            .map_err(|_| FlockError::Storage("Invalid GitHub queue".into()))?;
        queue.version = version;
        Ok(queue)
    }

    fn save(
        &mut self,
        store: &FlockStore,
        root: &str,
        repo: &str,
        id: i64,
        evidence: Option<(u32, i64)>,
    ) -> Result<()> {
        let payload = serde_json::to_string(&self).map_err(|_| invalid())?;
        if !store.github_save_queue(root, repo, id, self.version, &payload, evidence)? {
            return Err(invalid());
        }
        self.version += 1;
        Ok(())
    }

    pub(super) fn pending_number(&self) -> Option<u32> {
        self.pending.as_ref().map(|op| op.approval.number)
    }

    fn index(&self, number: u32) -> Result<usize> {
        self.items
            .iter()
            .position(|i| i.number == number)
            .ok_or_else(invalid)
    }

    fn change(&mut self, action: Action) -> Result<()> {
        if self.pending.is_some() {
            return Err(invalid());
        }
        match action {
            Action::Approve { .. }
            | Action::Handoff { .. }
            | Action::Recheck
            | Action::Repair { .. } => {
                return Err(invalid());
            }
            Action::StopRepair { number } => self.stop_repair(number)?,
            Action::Pause { paused } => self.paused = paused,
            Action::Add { numbers } => {
                if numbers.is_empty() || self.items.len() + numbers.len() > 50 {
                    return Err(invalid());
                }
                for number in numbers {
                    if !(1..=i32::MAX as u32).contains(&number)
                        || self.items.iter().any(|e| e.number == number)
                    {
                        return Err(invalid());
                    }
                    self.items.push(Entry {
                        number,
                        after: None,
                    });
                }
            }
            Action::Remove { number } => {
                self.items.remove(self.index(number)?);
            }
            Action::Depend { number, after } => {
                let index = self.index(number)?;
                self.items[index].after = after;
            }
            Action::Move { number, up } => {
                let index = self.index(number)?;
                let to = if up {
                    index.checked_sub(1).ok_or_else(invalid)?
                } else {
                    index + 1
                };
                if to >= self.items.len() {
                    return Err(invalid());
                }
                self.items.swap(index, to);
            }
        }
        // Requiring every predecessor to precede its dependent also prevents cycles.
        for (index, item) in self.items.iter().enumerate() {
            if let Some(n) = item.after
                && self.index(n)? >= index
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

pub(super) fn edit(
    store: &FlockStore,
    root: &str,
    repo: &str,
    id: i64,
    version: i64,
    action: Action,
) -> Result<()> {
    let mut q = Queue::load(store, id)?;
    if version != q.version {
        return Err(invalid());
    }
    q.change(action)?;
    q.save(store, root, repo, id, None)
}

pub(super) async fn route(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(cmd): Json<Command>,
) -> ApiResult<Value> {
    // The containing router already requires an administrator. Reject requests
    // made on behalf of an agent, including ones using an admin transport.
    if headers.contains_key("x-flock-peer") {
        return Err(FlockError::PermissionDenied("Human approval required".into()).into());
    }
    let root = cmd.root.clone();
    let verified = apply(&state, &mut gh::Gh, &mut gh::Gh, cmd).await?;
    let store = &state.store;
    if let Some((repo, id)) = verified {
        let queue = Queue::load(store, id)?;
        if let Some(receipt) = queue.history.last() {
            // Re-read the target and remaining PRs after each verified merge.
            // This path carries no authorization for another write.

            let number = receipt.approval.number;
            let root = root.clone();
            let state = state.clone();
            tokio::spawn(async move {
                for n in std::iter::once(number).chain(queue.items.iter().map(|entry| entry.number))
                {
                    let Ok(current) = Queue::load(&state.store, id) else {
                        break;
                    };
                    if current.version != queue.version
                        || current.paused
                        || state.is_sleeping()
                        || state.store.is_paused().unwrap_or(true)
                    {
                        break;
                    }
                    let result = super::service::refresh(
                        &state.store,
                        &mut gh::Gh,
                        &root,
                        &repo,
                        id,
                        n,
                        None,
                    )
                    .await;
                    if matches!(result, Err(_) | Ok(Some("offline" | "denied" | "limited"))) {
                        break;
                    }
                }
            });
        }
    }
    Ok(Json(board(store, &root)?))
}

pub(super) async fn apply(
    state: &Arc<HubState>,
    reader: &mut impl super::Reader,
    writer: &mut impl Writer,
    cmd: Command,
) -> Result<Option<(String, i64)>> {
    let store = &state.store;
    let (repo, id) = store.github_mapping(&cmd.root)?.ok_or_else(invalid)?;
    if !roots(store)?.contains(&cmd.root) || repo != cmd.repo {
        return Err(invalid());
    }
    let verified = match cmd.action {
        Action::Approve { approval } => {
            approve(
                store,
                reader,
                writer,
                &cmd.root,
                &repo,
                id,
                cmd.version,
                approval,
            )
            .await?
        }
        Action::Handoff { id: operation } => {
            let mut q = Queue::load(store, id)?;
            if cmd.version != q.version {
                return Err(invalid());
            }
            q.handoff(reader, &cmd.root, &repo, id, &operation).await?;
            q.save(store, &cmd.root, &repo, id, None)?;
            false
        }
        Action::Recheck => recheck(store, reader, &cmd.root, &repo, id).await?,
        Action::Repair {
            number,
            revision,
            agent,
        } => {
            let mut q = Queue::load(store, id)?;
            if cmd.version != q.version {
                return Err(invalid());
            }
            q.begin_repair(
                state,
                reader,
                repair::Request {
                    root: cmd.root,
                    repo: &repo,
                    id,
                    number,
                    revision,
                    agent,
                },
            )
            .await?;
            false
        }
        action => {
            edit(store, &cmd.root, &repo, id, cmd.version, action)?;
            false
        }
    };
    Ok(verified.then_some((repo, id)))
}

impl Queue {
    // Refresh older observations first, with a bounded request budget per pass.
    // A foreground read must never be replaced by an older background scan.
    async fn poll_items(
        &self,
        state: &HubState,
        reader: &mut impl super::Reader,
        root: &str,
        repo: &str,
        id: i64,
    ) -> Result<bool> {
        if self.items.is_empty() {
            return Ok(true);
        }
        let store = &state.store;
        let now = flock_core::now_unix_ms();
        let rows = store.github_rows(Some(root))?;
        let mut due = self
            .items
            .iter()
            .filter(|entry| !self.repair_blocks(entry.number))
            .filter_map(|entry| {
                let row = rows
                    .iter()
                    .find(|row| row.number == entry.number && row.repo_id == id);
                if row.is_some_and(|r| {
                    r.pending
                        || (r.fault.is_none()
                            && (0..90_000).contains(&now.saturating_sub(r.checked_at)))
                }) {
                    return None;
                }
                Some((entry.number, row))
            })
            .collect::<Vec<_>>();
        due.sort_by_key(|(_, row)| row.map(|r| r.checked_at));
        for (number, row) in due.into_iter().take(12) {
            if state.is_sleeping() || store.is_paused()? {
                return Ok(false);
            }
            if Self::load(store, id)?.version != self.version {
                break;
            }
            let ticket = match row {
                Some(row) => store.github_begin_recovery(row)?,
                None => store.github_begin_queued(root, id, number)?,
            };
            let Some(ticket) = ticket else { continue };
            let (_, fault) =
                super::service::complete(store, reader, repo, id, number, &ticket).await?;
            if matches!(fault, Some("offline" | "limited" | "denied")) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
