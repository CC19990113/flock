use async_trait::async_trait;
use flock_adapter_antigravity::*;
use flock_core::{ChatMessage, FlockError, Result};
use flock_plugin::{Components, Context, Extension};
use serde_json::{Value, from_value, json, to_value};
use std::sync::Arc;

struct Hooks(Arc<AntigravityRuntimeAdapter>);

#[async_trait]
impl Extension for Hooks {
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let rt = &self.0;
        Ok(match method {
            "register" => {
                let req: RegisterAntigravityEnvRequest = from_value(params)?;
                let id = req.conversation_id.clone();
                rt.register_env(req).await?;
                json!({"ok":true, "conversation_id":id})
            }
            "wait" => {
                let (id, timeout): (String, u64) = from_value(params)?;
                to_value(rt.wait_inbox(&id, timeout).await?)?
            }
            "hook" => {
                let req: AntigravityHookRequest = from_value(params)?;
                let event = if req.event.trim().is_empty() {
                    req.payload.hook_event_name.as_deref().unwrap_or_default()
                } else {
                    &req.event
                };
                to_value(rt.handle_hook(event, &req.payload, req.ls_env).await?)?
            }
            "poll" => {
                let (timeout, available) = from_value(params)?;
                to_value(rt.poll_sidecar_command(timeout, available).await)?
            }
            "result" => {
                json!({"ok":true, "matched":rt.report_sidecar_result(from_value(params)?).await})
            }
            "has_waiter" => {
                Value::Bool(rt.inbox().has_waiter(&from_value::<String>(params)?).await)
            }
            "pending_count" => to_value(
                rt.inbox()
                    .pending_count(&from_value::<String>(params)?)
                    .await,
            )?,
            "push" => {
                let (sid, messages): (String, Vec<ChatMessage>) = from_value(params)?;
                rt.inbox().push_messages(&sid, messages).await;
                Value::Null
            }
            "remove" => {
                let (sid, ids): (Option<String>, Vec<String>) = from_value(params)?;
                rt.inbox().remove_messages_by_id(sid.as_deref(), &ids).await;
                Value::Null
            }
            "busy" => Value::Bool(rt.has_busy_sessions(&from_value::<String>(params)?).await),
            "reconcile" => to_value(rt.reconcile_busy_sessions(&from_value(params)?).await)?,
            "gui_live" => Value::Bool(
                rt.registry().has_ls_entry().await
                    || rt.registry().has_live_sessions().await
                    || rt.sidecar().is_connected()
                    || !rt.inbox().waiter_session_ids().await.is_empty(),
            ),
            "latest" => {
                let latest = rt
                    .registry()
                    .all_live_sessions()
                    .await
                    .into_iter()
                    .max_by(|a, b| {
                        a.updated_at
                            .cmp(&b.updated_at)
                            .then_with(|| b.session_id.cmp(&a.session_id))
                    });
                to_value(match latest {
                    Some(s) => Some(s.session_id),
                    None => rt
                        .registry()
                        .any_ls_entry()
                        .await
                        .map(|e| e.conversation_id),
                })?
            }
            _ => {
                return Err(FlockError::InvalidRequest(
                    "unknown Antigravity operation".into(),
                ));
            }
        })
    }
}

fn main() -> Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = AntigravityLayout::from_installer_paths(&ctx.paths);
        let mut runtime = AntigravityRuntimeAdapter::with_layout(layout)
            .with_ui_tx(ctx.ui)
            .with_turn_reply_tx(ctx.turns)
            .with_queue_notify(ctx.notify);
        if let Some(store) = ctx.store {
            runtime = runtime.with_store(store);
        }
        if ctx.paths.path_env.is_none() {
            runtime = runtime.without_system_agy_probe();
        }
        let runtime = Arc::new(runtime);
        Components {
            installer: Box::new(AntigravityInstallerAdapter::new()),
            assets: Box::new(AntigravityAssetProvider::new()),
            scanner: Box::new(AntigravitySessionScanner::new()),
            runtime: runtime.clone(),
            extension: Some(Arc::new(Hooks(runtime))),
        }
    })
}
