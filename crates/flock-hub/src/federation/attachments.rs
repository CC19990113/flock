use super::{FederationCallerContext, HubState};
use crate::routes::{
    MAX_ROOM_ATTACHMENT_BYTES, is_safe_path_segment, sanitize_attachment_filename,
};
use crate::webhook::sha256_hex;
use crate::workspace_sync::{b64_decode, b64_encode};
use flock_core::{
    Attachment, ChatMessage, FederationAttachment, FlockError, RemoteHubRecord, Result,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::fs;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const CHUNK: usize = 384 * 1024;
const MAX_FILES: usize = 32;
const MAX_TOTAL: u64 = 64 * 1024 * 1024;

// Only the send future keeps the snapshot alive. Cancellation, error or ACK revokes access.
pub(super) struct Transfer {
    recipient: String,
    bytes: Vec<u8>,
}
pub(super) type Transfers = Mutex<HashMap<String, Weak<Transfer>>>;

fn invalid() -> FlockError {
    FlockError::InvalidRequest("invalid federation attachment path, size or digest".into())
}

async fn room_dir(state: &HubState, room: &str) -> Result<PathBuf> {
    if !is_safe_path_segment(room) || room.contains(':') {
        return Err(invalid());
    }
    let base = state.asset_paths.flock_home().join("attachments");
    let dir = base.join(room);
    for path in [&base, &dir] {
        fs::create_dir_all(path).await?;
        let meta = fs::symlink_metadata(path).await?;
        if !meta.is_dir() || flock_core::is_link_or_junction(&meta) {
            return Err(invalid());
        }
    }
    Ok(dir)
}

async fn read_file(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).await?;
    if !meta.is_file()
        || flock_core::is_link_or_junction(&meta)
        || meta.len() > MAX_ROOM_ATTACHMENT_BYTES as u64
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .await?
        .take(MAX_ROOM_ATTACHMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX_ROOM_ATTACHMENT_BYTES {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) async fn prepare(
    state: &HubState,
    msg: &ChatMessage,
    recipient: Option<&str>,
) -> Result<(Vec<FederationAttachment>, Vec<Arc<Transfer>>)> {
    if msg.attachments.len() > MAX_FILES {
        return Err(invalid());
    }
    let mut metadata = Vec::new();
    let mut snapshots = Vec::new();
    let mut total = 0;
    for att in &msg.attachments {
        if !is_safe_path_segment(&att.name) {
            return Err(invalid());
        }
        let (bytes, transfer) = if let Some(uri) = &att.uri {
            let recipient = recipient
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| {
                    FlockError::PermissionDenied(
                        "file transfers require a bound recipient node".into(),
                    )
                })?;
            let path = Path::new(uri.strip_prefix("file://").unwrap_or(uri));
            let dir = room_dir(state, &msg.room_id).await?;
            if path.parent() != Some(dir.as_path())
                || !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| is_safe_path_segment(name) && !name.contains(':'))
            {
                return Err(invalid());
            }
            (
                read_file(path).await?,
                Some((Uuid::new_v4().to_string(), recipient)),
            )
        } else {
            (
                att.text.as_deref().ok_or_else(invalid)?.as_bytes().to_vec(),
                None,
            )
        };
        let size = bytes.len() as u64;
        total += size;
        if size > MAX_ROOM_ATTACHMENT_BYTES as u64 || total > MAX_TOTAL {
            return Err(invalid());
        }
        metadata.push(FederationAttachment {
            name: att.name.clone(),
            mime_type: att.mime_type.clone(),
            text: att.text.clone(),
            size,
            sha256: sha256_hex(&bytes),
            transfer_id: transfer.as_ref().map(|(id, _)| id.clone()),
        });
        if let Some((id, recipient)) = transfer {
            let snapshot = Arc::new(Transfer {
                recipient: recipient.to_owned(),
                bytes,
            });
            let mut transfers = state
                .federation
                .transfers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            transfers.retain(|_, transfer| transfer.strong_count() > 0);
            transfers.insert(id, Arc::downgrade(&snapshot));
            snapshots.push(snapshot);
        }
    }
    Ok((metadata, snapshots))
}

pub(super) fn chunk(
    state: &HubState,
    caller: FederationCallerContext<'_>,
    params: Value,
) -> Result<Value> {
    let id = params["transfer_id"].as_str().ok_or_else(invalid)?;
    let offset = params["offset"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(invalid)?;
    let transfer = state
        .federation
        .transfers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .and_then(Weak::upgrade)
        .filter(|t| caller.verified_node_id == Some(t.recipient.as_str()))
        .ok_or_else(|| FlockError::PermissionDenied("attachment transfer unavailable".into()))?;
    let remaining = transfer.bytes.get(offset..).ok_or_else(invalid)?;
    Ok(json!({"data_b64": b64_encode(&remaining[..remaining.len().min(CHUNK)])}))
}

async fn pull(
    state: &HubState,
    hub: Option<&RemoteHubRecord>,
    node: Option<&str>,
    id: &str,
    size: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    loop {
        let params = json!({"transfer_id":id,"offset":bytes.len()});
        let timeout = Duration::from_secs(10);
        let result = if let Some(hub) = hub {
            state
                .federation
                .rpc_to_hub(
                    state,
                    hub,
                    "attachment_chunk",
                    "/api/v1/federation/attachment",
                    &params,
                    timeout,
                )
                .await?
        } else if let Some(node) = node
            && let Some(conn) = state.federation.get_active_conn_for_node(node, state).await
        {
            conn.send_rpc("attachment_chunk", params, timeout).await?
        } else {
            return Err(FlockError::PermissionDenied(
                "no authenticated federation attachment channel".into(),
            ));
        };
        let expected = CHUNK.min(size - bytes.len());
        let data = result["data_b64"]
            .as_str()
            .filter(|s| s.len() == expected.div_ceil(3) * 4)
            .ok_or_else(invalid)?;
        let chunk = b64_decode(data)?;
        if chunk.len() != expected {
            return Err(invalid());
        }
        bytes.extend(chunk);
        if bytes.len() == size {
            return Ok(bytes);
        }
    }
}

pub(super) async fn receive(
    state: &HubState,
    room: &str,
    hub: Option<&RemoteHubRecord>,
    node: Option<&str>,
    files: Vec<FederationAttachment>,
) -> Result<Vec<Attachment>> {
    if files.len() > MAX_FILES {
        return Err(invalid());
    }
    let mut total = 0;
    for file in &files {
        if !is_safe_path_segment(&file.name)
            || file.size > MAX_ROOM_ATTACHMENT_BYTES as u64
            || file.sha256.len() != 64
            || !file.sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        total += file.size;
        if total > MAX_TOTAL {
            return Err(invalid());
        }
    }
    let mut result = Vec::new();
    for file in files {
        let valid =
            |bytes: &[u8]| bytes.len() as u64 == file.size && sha256_hex(bytes) == file.sha256;
        let uri = if let Some(id) = &file.transfer_id {
            if node.is_none() && hub.is_none() {
                return Err(invalid());
            }
            let path = room_dir(state, room).await?.join(format!(
                "{}-{}",
                file.sha256,
                sanitize_attachment_filename(&file.name)?
            ));
            if !read_file(&path).await.is_ok_and(|bytes| valid(&bytes)) {
                let bytes = pull(state, hub, node, id, file.size as usize).await?;
                if !valid(&bytes) {
                    return Err(invalid());
                }
                let dest = path.clone();
                tokio::task::spawn_blocking(move || {
                    flock_core::atomic_write_bytes(&dest, &bytes, None, true)
                })
                .await
                .map_err(|e| FlockError::Internal(e.to_string()))??;
            }
            Some(path.to_string_lossy().into_owned())
        } else {
            if !file
                .text
                .as_ref()
                .is_some_and(|text| valid(text.as_bytes()))
            {
                return Err(invalid());
            }
            None
        };
        result.push(Attachment {
            name: file.name,
            mime_type: file.mime_type,
            uri,
            text: file.text,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::handle_federation_rpc;

    #[tokio::test]
    async fn only_the_intended_node_can_read_an_active_scoped_transfer() {
        let state = HubState::new(flock_store::FlockStore::open_in_memory().unwrap());
        let room = state.store.ensure_room(None, None).unwrap();
        let dir = room_dir(&state, &room.id).await.unwrap();
        let path = dir.join("test.txt");
        fs::write(&path, b"abc").await.unwrap();
        let mut msg: ChatMessage = serde_json::from_value(json!({
            "id":"msg-test","room_id":room.id,"from_peer":"human","content":"test","created_at":1,
            "attachments":[{"name":"test.txt","uri":path}]
        }))
        .unwrap();
        let (metadata, snapshots) = prepare(&state, &msg, Some("recipient")).await.unwrap();
        let read = |node, scopes| {
            handle_federation_rpc(
                &state,
                true,
                FederationCallerContext {
                    verified_node_id: Some(node),
                    scopes: Some(scopes),
                    ..Default::default()
                },
                "attachment_chunk",
                json!({"transfer_id":metadata[0].transfer_id,"offset":0}),
            )
        };
        let denied = [flock_core::DISPATCH.to_string()];
        let granted = [flock_core::ROOMS_READ.to_string()];
        assert!(read("recipient", &denied).await.is_err());
        assert!(read("different", &granted).await.is_err());
        assert_eq!(
            read("recipient", &granted).await.unwrap()["data_b64"],
            "YWJj"
        );
        drop(snapshots);
        assert!(read("recipient", &granted).await.is_err());
        assert!(prepare(&state, &msg, None).await.is_err());
        msg.attachments[0].uri = Some(dir.join("../test.txt").to_string_lossy().into_owned());
        assert!(prepare(&state, &msg, Some("recipient")).await.is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&path, dir.join("link")).unwrap();
            msg.attachments[0].uri = Some(dir.join("link").to_string_lossy().into_owned());
            assert!(prepare(&state, &msg, Some("recipient")).await.is_err());
        }
    }
}
