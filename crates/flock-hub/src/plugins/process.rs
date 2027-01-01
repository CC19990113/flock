//! A private duplex pipe per adapter. A dedicated I/O thread also serves synchronous
//! installer and Rayon scanner calls without blocking the Hub's Tokio executor.
use super::{Package, Spec};
use flock_core::*;
use flock_installer::InstallerPaths;
use flock_plugin::{
    Callback, Failure, Hello, Init, Input, Op, Output, PROTOCOL, Reply, read, send,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::BufReader,
    process::Command,
    sync::{Notify, broadcast, mpsc, oneshot},
};

#[derive(Clone)]
pub(crate) struct Hooks {
    pub ws: Arc<dyn WsAdapterTransport>,
    pub store: flock_store::FlockStore,
    pub active_sessions: crate::state::ActiveRoomPeerSessions,
    pub approval: InteractiveApprovalCallback,
    pub events: broadcast::Sender<WsUiEvent>,
    pub notify: Arc<Notify>,
    pub turns: mpsc::UnboundedSender<antigravity::AntigravityTurnReply>,
}

impl Hooks {
    async fn callback(&self, spec: Spec, cb: Callback, created: bool) -> Result<Value> {
        let dsh =
            |peer: &str| spec.kind == HarnessKind::DshDesktop && peer == spec.descriptor.peer_id;
        Ok(match cb {
            Callback::Connected(peer) if dsh(&peer) => {
                Value::Bool(self.ws.is_connected(&peer).await)
            }
            Callback::Rpc(peer, method, params, timeout) if dsh(&peer) => {
                if created
                    && !crate::queue::auto_session_is_available(
                        &self.store,
                        &self.active_sessions,
                        params["room_id"].as_str().unwrap_or_default(),
                        &peer,
                        params["session_id"].as_str().unwrap_or_default(),
                    )
                {
                    return Err(FlockError::InvalidRequest(
                        "DSH create_session returned a session unavailable for this delivery"
                            .into(),
                    ));
                }
                self.ws.send_rpc(&peer, &method, params, timeout).await?
            }
            Callback::Message(peer, msg) if dsh(&peer) => {
                self.ws.send_message(&peer, msg).await?;
                Value::Null
            }
            Callback::Approval(req)
                if spec.kind == HarnessKind::ChatGpt
                    && req.ctx.peer_id == spec.descriptor.peer_id =>
            {
                serde_json::to_value((self.approval)(req).await)?
            }
            _ => {
                return Err(FlockError::PermissionDenied(
                    "invalid adapter callback".into(),
                ));
            }
        })
    }
}

// Worker callbacks have independent RPC IDs. Match the first message, which
// DSH echoes in inject_prompt, to avoid restricting explicit Existing routes.
struct DshCreation {
    room: String,
    message: String,
}

impl DshCreation {
    fn capture(spec: Spec, op: &Op) -> Option<Self> {
        let Op::Dispatch(req) = op else { return None };
        if spec.kind != HarnessKind::DshDesktop
            || !(req.is_new_session || is_new_session_key(&req.session_key))
        {
            return None;
        }
        Some(Self {
            room: req.room_id.clone(),
            message: req
                .messages
                .first()
                .map(|m| m.id.clone())
                .unwrap_or_default(),
        })
    }

    fn matches(&self, callback: &Callback) -> bool {
        matches!(callback, Callback::Rpc(_, method, params, _)
            if method == "inject_prompt"
                && params["room_id"] == self.room
                && params["message_id"] == self.message)
    }
}

#[cfg(test)]
#[test]
fn dsh_creation_matches_only_the_original_new_dispatch() {
    use serde_json::json;

    let spec = super::specs()
        .find(|s| s.kind == HarnessKind::DshDesktop)
        .unwrap();
    let req = AdapterDispatchRequest {
        peer: flock_store::FlockStore::open_in_memory()
            .unwrap()
            .get_peer("dsh")
            .unwrap()
            .unwrap(),
        room_id: "room".into(),
        session_key: "__new__:room".into(),
        strategy: SessionStrategy::Auto,
        messages: vec![serde_json::from_value(json!({
            "room_id":"room", "id":"ask", "from_peer":"human", "content":"review", "created_at":1
        })).unwrap()],
        caller_workspace: None,
        is_new_session: true,
        timeout_secs: None,
        model: None,
    };
    let mut op = Op::Dispatch(Box::new(req));
    let key = DshCreation::capture(spec, &op).unwrap();
    let inject = |room: &str, message: &str| {
        Callback::Rpc(
            "dsh".into(),
            "inject_prompt".into(),
            json!({"room_id":room, "message_id":message, "session_id":"native"}),
            Duration::from_secs(1),
        )
    };
    assert!(key.matches(&inject("room", "ask")));
    assert!(!key.matches(&inject("other", "ask")));
    assert!(!key.matches(&inject("room", "concurrent")));
    let Op::Dispatch(req) = &mut op else {
        unreachable!()
    };
    req.session_key = "native".into();
    req.is_new_session = false;
    req.strategy = SessionStrategy::Existing {
        session_id: "native".into(),
        fallback_to_new: false,
    };
    assert!(DshCreation::capture(spec, &op).is_none());
}

enum Return {
    Sync(std::sync::mpsc::Sender<Reply>),
    Async(oneshot::Sender<Reply>),
}
impl Return {
    fn complete(self, value: Reply) {
        match self {
            Self::Sync(tx) => {
                let _ = tx.send(value);
            }
            Self::Async(tx) => {
                let _ = tx.send(value);
            }
        }
    }
}

type Commands = mpsc::Sender<(Input, Option<Return>)>;
struct Connection {
    tx: Commands,
    caps: AdapterCapabilities,
}

pub(super) struct Client {
    pub package: Package,
    paths: InstallerPaths,
    hooks: Option<Hooks>,
    connection: Mutex<Option<Connection>>,
    next: AtomicU64,
}

fn stopped() -> FlockError {
    FlockError::Internal("adapter stopped unexpectedly. Check the client and retry".into())
}

impl Client {
    pub fn new(package: Package, paths: InstallerPaths, hooks: Option<Hooks>) -> Arc<Self> {
        Arc::new(Self {
            package,
            paths,
            hooks,
            connection: Mutex::new(None),
            next: AtomicU64::new(1),
        })
    }

    /// Sandbox callers may pass different roots to an installer from the original registry.
    pub fn for_paths(self: &Arc<Self>, paths: &InstallerPaths) -> Arc<Self> {
        if paths == &self.paths {
            return self.clone();
        }
        Self::new(self.package.clone(), paths.clone(), None)
    }

    pub fn spec(&self) -> Spec {
        self.package.spec
    }

    fn connect(&self, cancelling: bool, staged: bool) -> Result<(Commands, AdapterCapabilities)> {
        let mut guard = self.connection.lock().unwrap();
        if !cancelling && !staged {
            self.package.ensure_current()?;
        }
        if let Some(conn) = guard.as_ref().filter(|c| !c.tx.is_closed()) {
            return Ok((conn.tx.clone(), conn.caps));
        }
        if cancelling {
            return Err(stopped());
        }
        let (tx, rx) = mpsc::channel(256);
        let (ready, result) = std::sync::mpsc::channel();
        let package = self.package.clone();
        let hooks = self.hooks.clone();
        let mut paths = self.paths.clone();
        // A new executable can be slow on its first launch (e.g. under Rosetta).
        // Only an explicit management command gets the longer budget.
        let handshake_timeout = Duration::from_secs(if staged { 15 } else { 5 });
        if package.dir.join("adapters").is_dir() {
            paths.repo_root = Some(package.dir.clone());
        }
        std::thread::Builder::new()
            .name(format!("adapter-{}", self.spec().slug))
            .spawn(move || {
                let run = || -> Result<()> {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    rt.block_on(connection(
                        package,
                        paths,
                        hooks,
                        rx,
                        &ready,
                        handshake_timeout,
                    ))
                };
                if let Err(err) = run() {
                    let _ = ready.send(Err(err));
                }
            })?;
        let caps = result
            .recv_timeout(handshake_timeout + Duration::from_secs(1))
            .map_err(|_| FlockError::Internal("adapter handshake timed out".into()))??;
        *guard = Some(Connection {
            tx: tx.clone(),
            caps,
        });
        Ok((tx, caps))
    }

    pub fn probe(&self) -> Result<AdapterCapabilities> {
        self.connect(false, true).map(|(_, caps)| caps)
    }
    pub fn capabilities(&self) -> Result<AdapterCapabilities> {
        self.connect(false, false).map(|(_, caps)| caps)
    }

    pub fn sync<T: DeserializeOwned>(&self, op: Op) -> Result<T> {
        let (tx, _) = self.connect(false, false)?;
        let (ret, rx) = std::sync::mpsc::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        tx.try_send((Input::Request(id, Box::new(op)), Some(Return::Sync(ret))))
            .map_err(|_| stopped())?;
        let reply = rx
            .recv_timeout(Duration::from_secs(120))
            .map_err(|e| match e {
                std::sync::mpsc::RecvTimeoutError::Disconnected => stopped(),
                std::sync::mpsc::RecvTimeoutError::Timeout => {
                    let _ = tx.try_send((Input::Abort(id), None));
                    FlockError::Internal("adapter operation timed out".into())
                }
            })??;
        Ok(serde_json::from_value(reply)?)
    }

    pub async fn call<T: DeserializeOwned>(self: &Arc<Self>, op: Op) -> Result<T> {
        let cancelling = matches!(op, Op::Cancel(..));
        let dispatch = matches!(op, Op::Dispatch(_));
        let client = self.clone();
        let (tx, _) = tokio::task::spawn_blocking(move || client.connect(cancelling, false))
            .await
            .map_err(|_| stopped())??;
        let (ret, rx) = oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let timeout = match &op {
            Op::Dispatch(req) => cli_wall_cap(
                req.timeout_secs
                    .map(Duration::from_secs)
                    .unwrap_or(Duration::from_secs(86400)),
            )
            .saturating_add(Duration::from_secs(60)),
            Op::Extension(method, _) if method == "wait" || method == "poll" => {
                Duration::from_secs(3610)
            }
            _ => Duration::from_secs(90),
        };
        tx.send((Input::Request(id, Box::new(op)), Some(Return::Async(ret))))
            .await
            .map_err(|_| stopped())?;
        // After enqueueing, the worker may already have run the prompt. Only an
        // explicit failure from the adapter can take the ordinary retry path.
        let unconfirmed = |cause: FlockError| {
            if dispatch {
                FlockError::Internal(super::DISPATCH_UNCERTAIN.into())
            } else {
                cause
            }
        };
        let mut pending = Pending(Some((tx, id)));
        let reply = tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| unconfirmed(FlockError::Internal("adapter operation timed out".into())))?
            .map_err(|_| unconfirmed(stopped()))?;
        pending.0 = None;
        serde_json::from_value(reply?).map_err(|err| unconfirmed(err.into()))
    }
}

// Abandoning a Hub future (e.g. a disconnected long poll) must release its worker-side guard.
struct Pending(Option<(Commands, u64)>);
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some((tx, id)) = self.0.take() {
            let _ = tx.try_send((Input::Abort(id), None));
        }
    }
}

async fn connection(
    package: Package,
    paths: InstallerPaths,
    hooks: Option<Hooks>,
    mut requests: mpsc::Receiver<(Input, Option<Return>)>,
    ready: &std::sync::mpsc::Sender<Result<AdapterCapabilities>>,
    handshake_timeout: Duration,
) -> Result<()> {
    let spec = package.spec;
    let mut child = Command::from(flock_core::subprocess::background_command(package.binary()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let start = async {
        send(
            &mut stdin,
            &Init {
                protocol: PROTOCOL,
                paths,
                attach_store: hooks.is_some(),
            },
        )
        .await?;
        read::<_, Hello>(&mut stdout).await
    };
    let hello = tokio::time::timeout(handshake_timeout, start)
        .await
        .map_err(|_| FlockError::Internal("adapter handshake timed out".into()))??;
    if hello.protocol != PROTOCOL
        || hello.kind != spec.kind
        || hello.peer != spec.descriptor.peer_id
        || hello.source != spec.source()
        || hello.installer != spec.descriptor.id
        || hello.version != package.version
    {
        return Err(FlockError::InvalidRequest(format!(
            "incompatible {} handshake",
            spec.package()
        )));
    }
    ready.send(Ok(hello.capabilities)).map_err(|_| stopped())?;
    // A read must run to the frame boundary even if the next request arrives first.
    let (output, mut frames) = mpsc::channel(64);
    tokio::spawn(async move {
        while let Ok(frame) = read::<_, Output>(&mut stdout).await {
            if output.send(frame).await.is_err() {
                break;
            }
        }
    });
    let (responses, mut callbacks) = mpsc::channel(64);
    let mut waiting = HashMap::new();
    loop {
        tokio::select! {
            request = requests.recv() => {
                let Some((input, ret)) = request else { break };
                if let (Input::Request(id, op), Some(ret)) = (&input, ret) {
                    waiting.insert(*id, (ret, DshCreation::capture(spec, op)));
                }
                if let Input::Abort(id) = &input { waiting.remove(id); }
                send(&mut stdin, &input).await?;
            }
            Some(response) = callbacks.recv() => send(&mut stdin, &response).await?,
            frame = frames.recv() => match frame {
                None => break,
                Some(Output::Reply(id, reply)) => {
                    if let Some((ret, _)) = waiting.remove(&id) { ret.complete(reply); }
                }
                Some(Output::Callback(id, cb)) => {
                    let created = spec.kind == HarnessKind::DshDesktop && waiting.values()
                        .any(|(_, key)| key.as_ref().is_some_and(|key| key.matches(&cb)));
                    let hooks = hooks.clone();
                    let tx = responses.clone();
                    tokio::spawn(async move {
                        let reply = match hooks {
                            Some(hooks) => hooks.callback(spec, *cb, created).await.map_err(Failure::from),
                            None => Err(Failure::Denied("no runtime attached".into())),
                        };
                        let _ = tx.send(Input::Callback(id, reply)).await;
                    });
                }
                Some(Output::Wake) => if let Some(h) = &hooks { h.notify.notify_one(); },
                Some(Output::Event(event)) => if let Some(h) = &hooks { let _ = h.events.send(*event); },
                Some(Output::Turn(turn)) => if let Some(h) = &hooks && spec.kind == HarnessKind::Antigravity {
                    let _ = h.turns.send(turn);
                },
            },
        }
    }
    requests.close();
    drop(waiting);
    drop(stdin);
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
    Ok(())
}
