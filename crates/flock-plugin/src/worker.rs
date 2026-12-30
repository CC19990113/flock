use super::*;
use async_trait::async_trait;
use flock_assets::{AssetPaths, HarnessAssetProvider};
use flock_installer::HarnessInstallerAdapter;
use flock_sessiongraph::SessionSourceScanner;
use flock_store::FlockStore;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

pub struct Context {
    pub paths: InstallerPaths,
    pub store: Option<FlockStore>,
    pub ui: broadcast::Sender<WsUiEvent>,
    pub notify: Arc<Notify>,
    pub turns: mpsc::UnboundedSender<antigravity::AntigravityTurnReply>,
    pub ws: Arc<dyn WsAdapterTransport>,
    pub approval: InteractiveApprovalCallback,
}

#[async_trait]
pub trait Extension: Send + Sync {
    async fn call(&self, method: &str, params: Value) -> Result<Value>;
}

pub struct Components {
    pub runtime: Arc<dyn HarnessRuntimeAdapter>,
    pub installer: Box<dyn HarnessInstallerAdapter>,
    pub scanner: Box<dyn SessionSourceScanner>,
    pub assets: Box<dyn HarnessAssetProvider>,
    pub extension: Option<Arc<dyn Extension>>,
}

struct Host {
    next: AtomicU64,
    callbacks: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    output: mpsc::Sender<Output>,
}

struct PendingCallback<'a>(&'a Host, u64);
impl Drop for PendingCallback<'_> {
    fn drop(&mut self) {
        self.0.callbacks.lock().unwrap().remove(&self.1);
    }
}

impl Host {
    async fn call<T: DeserializeOwned>(&self, op: Callback) -> Result<T> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.callbacks.lock().unwrap().insert(id, tx);
        let _pending = PendingCallback(self, id);
        let disconnected = || FlockError::Internal("Hub disconnected".into());
        self.output
            .send(Output::Callback(id, Box::new(op)))
            .await
            .map_err(|_| disconnected())?;
        let value = rx.await.map_err(|_| disconnected())??;
        Ok(serde_json::from_value(value)?)
    }
}

#[async_trait]
impl WsAdapterTransport for Host {
    async fn is_connected(&self, peer: &str) -> bool {
        self.call(Callback::Connected(peer.into()))
            .await
            .unwrap_or(false)
    }
    async fn send_rpc(
        &self,
        peer: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.call(Callback::Rpc(peer.into(), method.into(), params, timeout))
            .await
    }
    async fn send_message(&self, peer: &str, message: WsAdapterMessage) -> Result<()> {
        self.call(Callback::Message(peer.into(), message)).await
    }
}

impl Components {
    fn sync(&self, op: Op, paths: &AssetPaths) -> Result<Value> {
        let p = &paths.installer;
        let s = &self.scanner;
        let sg = |e: flock_sessiongraph::SessionGraphError| FlockError::Internal(e.to_string());
        Ok(match op {
            Op::Detect => serde_json::to_value(self.installer.detect(p)?)?,
            Op::Apply(dry, dir) => {
                serde_json::to_value(self.installer.apply(p, dry, dir.as_deref())?)?
            }
            Op::Rollback(dry, dir) => {
                serde_json::to_value(self.installer.rollback(p, dry, dir.as_deref())?)?
            }
            Op::Doctor => serde_json::to_value(self.installer.doctor(p)?)?,
            Op::McpTargets => serde_json::to_value(self.assets.mcp_targets(paths))?,
            Op::SkillTargets => serde_json::to_value(self.assets.skill_targets(paths))?,
            Op::SkillDir => serde_json::to_value(self.assets.canonical_skill_dir(paths))?,
            Op::HostBound(t, raw) => Value::Bool(self.assets.is_host_bound_mcp(&t, raw.as_ref())),
            Op::Root(cfg) => serde_json::to_value(s.root_path(&cfg))?,
            Op::Scan(cfg, index) => serde_json::to_value(s.scan_for_index(&cfg, index.as_ref()))?,
            Op::Workspaces(cfg) => serde_json::to_value(s.scan_workspaces(&cfg))?,
            Op::Parse(session, limits) => {
                serde_json::to_value(s.parse(&session, &limits).map_err(FlockError::Internal)?)?
            }
            Op::Locate(cfg, id) => serde_json::to_value(s.locate_session_log(&cfg, &id))?,
            Op::WorkRecord(path, req) => {
                serde_json::to_value(s.extract_work_record(&path, &req).map_err(sg)?)?
            }
            Op::Raw(path, seq) => serde_json::to_value(s.read_raw_event(&path, seq).map_err(sg)?)?,
            _ => {
                return Err(FlockError::InvalidRequest(
                    "unknown plugin operation".into(),
                ));
            }
        })
    }

    async fn call(self: Arc<Self>, op: Op, paths: Arc<AssetPaths>) -> Result<Value> {
        let rt = &self.runtime;
        Ok(match op {
            Op::Online(peer) => Value::Bool(rt.is_online(&peer).await),
            Op::CanPush(peer) => Value::Bool(rt.can_push_inbound(&peer).await),
            Op::Sessions(peer, filter) => {
                serde_json::to_value(rt.list_sessions(&peer, &filter).await?)?
            }
            Op::Resolve(peer, ctx) => {
                serde_json::to_value(rt.resolve_auto_session(&peer, &ctx).await?)?
            }
            Op::Refresh(peer, ids) => {
                serde_json::to_value(rt.refresh_session_states(&peer, &ids).await?)?
            }
            Op::Idle(peer, key) => Value::Bool(rt.is_session_idle(&peer, &key).await?),
            Op::WaitReason(peer, key) => {
                serde_json::to_value(rt.session_wait_reason(&peer, &key).await)?
            }
            Op::Resume(peer, key) => Value::Bool(rt.can_resume_session(&peer, &key).await),
            Op::Dispatch(req) => serde_json::to_value(rt.dispatch(*req).await?)?,
            Op::Cancel(peer, key) => {
                rt.cancel_session(&peer, &key).await?;
                Value::Null
            }
            Op::Outbound(peer, msg) => {
                rt.on_outbound_message(&peer, &msg).await;
                Value::Null
            }
            Op::Ws(peer, msg) => {
                rt.on_ws_message(&peer, &msg).await?;
                Value::Null
            }
            Op::Extension(method, params) => {
                self.extension
                    .as_ref()
                    .ok_or_else(|| {
                        FlockError::InvalidRequest("unsupported adapter extension".into())
                    })?
                    .call(&method, params)
                    .await?
            }
            other => {
                return tokio::task::spawn_blocking(move || self.sync(other, &paths))
                    .await
                    .map_err(|_| FlockError::Internal("adapter operation failed".into()))?;
            }
        })
    }
}

type Active = Arc<Mutex<HashMap<u64, (Option<(String, String)>, tokio::task::AbortHandle)>>>;

/// stdin is the lifetime lease. EOF shuts down the runtime and drops active CLI children.
pub fn serve(build: fn(Context) -> Components) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(run(build))
}

async fn run(build: fn(Context) -> Components) -> Result<()> {
    let mut input = tokio::io::BufReader::new(tokio::io::stdin());
    let init: Init = read(&mut input).await?;
    if init.protocol != PROTOCOL {
        return Err(FlockError::InvalidRequest(
            "incompatible adapter protocol".into(),
        ));
    }
    let store = init
        .attach_store
        .then(|| FlockStore::attach_adapter(&init.paths.flock_home))
        .transpose()?;
    let paths = Arc::new(AssetPaths::from_installer(init.paths.clone()));
    let (tx, mut out) = mpsc::channel(128);
    let host = Arc::new(Host {
        next: AtomicU64::new(1),
        callbacks: Mutex::default(),
        output: tx.clone(),
    });
    let (ui, mut events) = broadcast::channel(512);
    let (turns, mut replies) = mpsc::unbounded_channel();
    let notify = Arc::new(Notify::new());
    let approval_host = host.clone();
    let components = Arc::new(build(Context {
        paths: init.paths,
        store,
        ui,
        turns,
        notify: notify.clone(),
        ws: host.clone(),
        approval: Arc::new(move |request| {
            let host = approval_host.clone();
            Box::pin(async move { host.call(Callback::Approval(request)).await.unwrap_or(None) })
        }),
    }));
    let mut stdout = tokio::io::stdout();
    send(
        &mut stdout,
        &Hello {
            protocol: PROTOCOL,
            version: VERSION.into(),
            kind: components.runtime.kind(),
            installer: components.installer.id().into(),
            peer: components.assets.peer_id().into(),
            source: components.scanner.source_id().into(),
            capabilities: components.runtime.capabilities(),
        },
    )
    .await?;
    tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                Some(msg) = out.recv() => msg,
                Ok(event) = events.recv() => Output::Event(Box::new(event)),
                Some(reply) = replies.recv() => Output::Turn(reply),
                () = notify.notified() => Output::Wake,
            };
            if send(&mut stdout, &msg).await.is_err() {
                break;
            }
        }
    });
    let active: Active = Arc::default();
    while let Ok(msg) = read::<_, Input>(&mut input).await {
        match msg {
            Input::Callback(id, reply) => {
                if let Some(tx) = host.callbacks.lock().unwrap().remove(&id) {
                    let _ = tx.send(reply);
                }
            }
            Input::Abort(id) => {
                if let Some((_, task)) = active.lock().unwrap().get(&id) {
                    task.abort();
                }
            }
            Input::Request(id, op) => {
                let mut tasks = active.lock().unwrap();
                if let Op::Cancel(peer, sid) = op.as_ref() {
                    for (session, task) in tasks.values() {
                        if session
                            .as_ref()
                            .is_some_and(|(p, s)| p == &peer.id && s == sid)
                        {
                            task.abort();
                        }
                    }
                }
                let session = match op.as_ref() {
                    Op::Dispatch(req) => Some((req.peer.id.clone(), req.session_key.clone())),
                    _ => None,
                };
                let task = tokio::spawn(components.clone().call(*op, paths.clone()));
                tasks.insert(id, (session, task.abort_handle()));
                let active = active.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let result = match task.await {
                        Ok(res) => res.map_err(Failure::from),
                        Err(e) if e.is_cancelled() => {
                            Err(Failure::Internal("adapter request cancelled".into()))
                        }
                        Err(_) => Err(Failure::Internal("adapter request failed".into())),
                    };
                    active.lock().unwrap().remove(&id);
                    let _ = tx.send(Output::Reply(id, result)).await;
                });
            }
        }
    }
    Ok(())
}
