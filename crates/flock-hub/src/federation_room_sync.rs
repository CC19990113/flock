//! Room-scoped wire checks and merge rules. The local authority binding is trusted;
//! neither a payload's claimed authority nor its capability list grants ownership.
use flock_core::{
    DeliveryRecord, FEDERATION_HISTORY_ID_PREFIX, FederationDispatchRequest, FlockError, Result,
    StreamDeltaPayload,
};
use flock_store::FlockStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};

pub const MAIN_CHANNEL_ID: &str = "main";
pub const CHANNELS_CAPABILITY: &str = "room_channels_v1";
pub const BOUNDARY_CAPABILITY: &str = "room_boundary_v1";
pub const UNMATCHED_MESSAGE_ID: &str = "unmatched";
const DELIVERY_ONLY: &str = "federation-delivery:";

fn invalid(reason: impl Into<String>) -> FlockError {
    FlockError::InvalidRequest(reason.into())
}

fn require(capabilities: &[String], name: &str) -> Result<()> {
    if !capabilities.iter().any(|c| c == name) {
        return Err(invalid(format!("missing federation capability: {name}")));
    }
    Ok(())
}

pub(crate) fn prepare_dispatch(req: &mut FederationDispatchRequest) -> Result<()> {
    if req.channel_id.is_some() {
        require(&req.capabilities, CHANNELS_CAPABILITY)?;
    }
    if req.boundary.is_some() {
        require(&req.capabilities, BOUNDARY_CAPABILITY)?;
    }
    // A sender advertising support isn't enough. Until the local queue can
    // persist these fields, lossless delivery is possible only for plain main.
    if req
        .channel_id
        .as_deref()
        .is_some_and(|id| id != MAIN_CHANNEL_ID)
        || req.boundary.is_some()
    {
        return Err(invalid(
            "local dispatch cannot preserve channel or boundary semantics",
        ));
    }
    let mid = req
        .origin_message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if mid.is_some_and(|id| id.starts_with(DELIVERY_ONLY)) {
        return Err(invalid("reserved origin_message_id"));
    }
    if let Some(rows) = &req.initial_history {
        let mut ids = HashSet::new();
        for row in rows {
            if row.id.trim().is_empty()
                || row.id.trim() != row.id
                || row.id.starts_with(DELIVERY_ONLY)
                || Some(row.id.as_str()) == mid
                || !ids.insert(&row.id)
                || row.from_peer.trim().is_empty()
            {
                return Err(invalid("invalid or duplicate initial_history identity"));
            }
        }
    }
    // Older callers may supply a delivery id without a message id. Still use
    // the atomic source-scoped link + delivery publication used by modern peers.
    if mid.is_none()
        && let Some(did) = req
            .origin_delivery_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        req.origin_message_id = Some(format!("{DELIVERY_ONLY}{did}"));
    }
    Ok(())
}

pub(crate) fn replay(
    store: &FlockStore,
    origin_hub: &str,
    source: &str,
    room: &str,
    target: &str,
    message_id: Option<&str>,
    delivery_id: Option<&str>,
) -> Result<Option<DeliveryRecord>> {
    let local = message_id
        .map(|id| store.federation_local_message_id(source, id, room))
        .transpose()?
        .flatten();
    if local
        .as_deref()
        .is_some_and(|id| id.starts_with(FEDERATION_HISTORY_ID_PREFIX))
    {
        return Err(invalid("initial_history is read-only"));
    }
    let Some(did) = delivery_id else {
        return Ok(None);
    };
    let prior = store.federation_dispatch_by_origin(origin_hub, source, room, did)?;
    // A pre-upgrade delivery-only dispatch did not publish a message link.
    let legacy = local.is_none() && message_id.is_some_and(|id| id.starts_with(DELIVERY_ONLY));
    if let Some(d) = &prior
        && (d.target_peer != target || (!legacy && Some(&d.message_id) != local.as_ref()))
    {
        return Err(invalid(
            "origin_delivery_id already used for another message or target",
        ));
    }
    Ok(prior)
}

/// Send the source-local id, not the receiver's id. Translation happens once,
/// on receipt. A bad room hint must never leak a different room's message id.
pub(crate) fn outbound_delta(
    store: &FlockStore,
    room: &str,
    delta: &StreamDeltaPayload,
) -> Result<StreamDeltaPayload> {
    let mut delta = delta.clone();
    if let Some(id) = &delta.message_id
        && !store.federation_message_in_room(id, room)?
    {
        delta.message_id = Some(UNMATCHED_MESSAGE_ID.into());
    }
    Ok(delta)
}

/// Never infer the source from room membership, peer name or the latest session
/// turn. A stable non-message sentinel prevents pre-ACK frames matching by session.
pub(crate) fn translate_delta(
    store: &FlockStore,
    source_hub_id: Option<&str>,
    source_node_id: Option<&str>,
    room: &str,
    delta: &mut StreamDeltaPayload,
) -> Result<()> {
    let Some(id) = delta.message_id.as_deref() else {
        return Ok(());
    };
    let key = match (source_hub_id, source_node_id) {
        (Some(hub), None) => Some(hub.to_owned()),
        (Some(hub), Some(node)) => store
            .get_remote_hub(hub)?
            .filter(|h| h.remote_node_id.as_deref() == Some(node))
            .map(|h| h.id),
        (None, Some(node)) => match store.get_remote_hub_by_node_id(node)? {
            Some(hub) => Some(hub.id),
            // An unregistered node must not borrow a registered hub's namespace.
            None if store.get_remote_hub(node)?.is_none() && !node.starts_with("token:") => {
                Some(node.to_owned())
            }
            None => None,
        },
        (None, None) => None,
    };
    let mapped = match key {
        Some(key) if id != UNMATCHED_MESSAGE_ID => {
            store.federation_local_message_id(&key, id, room)?
        }
        _ => None,
    };
    delta.message_id = Some(mapped.unwrap_or_else(|| UNMATCHED_MESSAGE_ID.into()));
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSummary {
    pub room_id: String,
    pub authority_hub_id: String,
    pub authority_epoch: u64,
    pub rev: u64,
    pub idempotency_key: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomChannel {
    pub room_id: String,
    pub channel_id: String,
    pub canonical_key_json: String,
    pub authority_hub_id: String,
    pub authority_epoch: u64,
}

/// Per-room merge state. The authority and epoch come from the local room
/// binding, not from the incoming payload. Bind `authority_hub_id` to the stable
/// global `node_id`, not a local hub record key. When integrating channels-store,
/// filter history by channel before LIMIT in the store's `federation/room_sync.rs`.
#[derive(Debug)]
pub struct RoomSync {
    room_id: String,
    authority_hub_id: String,
    authority_epoch: u64,
    summary: Option<RoomSummary>,
    applied_keys: HashSet<String>,
    room_channels: Vec<RoomChannel>,
}

impl RoomSync {
    pub fn new(room_id: &str, authority_hub_id: &str, authority_epoch: u64) -> Self {
        Self {
            room_id: room_id.into(),
            authority_hub_id: authority_hub_id.into(),
            authority_epoch,
            summary: None,
            applied_keys: HashSet::new(),
            room_channels: Vec::new(),
        }
    }

    fn check_authority(&self, source: &str, room: &str, authority: &str, epoch: u64) -> Result<()> {
        if source.is_empty()
            || room != self.room_id
            || source != self.authority_hub_id
            || authority != source
        {
            return Err(FlockError::PermissionDenied(
                "room authority mismatch".into(),
            ));
        }
        if epoch < self.authority_epoch {
            return Err(invalid("stale authority_epoch"));
        }
        Ok(())
    }

    pub fn summary(&self) -> Option<&RoomSummary> {
        self.summary.as_ref()
    }

    /// An exact retry is a no-op. Never let a reused key carry a new write,
    /// even after an intervening revision. Only a new epoch can restart rev.
    pub fn apply_summary(&mut self, source: &str, incoming: RoomSummary) -> Result<bool> {
        self.check_authority(
            source,
            &incoming.room_id,
            &incoming.authority_hub_id,
            incoming.authority_epoch,
        )?;
        if let Some(current) = &self.summary {
            if current == &incoming {
                return Ok(false);
            }
            if incoming.authority_epoch == current.authority_epoch && incoming.rev <= current.rev {
                return Err(invalid("stale or conflicting summary rev"));
            }
        }
        if incoming.idempotency_key.trim().is_empty()
            || !self.applied_keys.insert(incoming.idempotency_key.clone())
        {
            return Err(invalid("invalid or reused summary idempotency_key"));
        }
        self.authority_epoch = incoming.authority_epoch;
        self.summary = Some(incoming);
        Ok(true)
    }

    pub fn room_channels(&self) -> &[RoomChannel] {
        &self.room_channels
    }

    /// Only the authority assigns short ids. Replicas may not derive an id from
    /// their own insertion order or silently resolve a key collision to main.
    pub fn allocate_channel(&mut self, local_hub: &str, key: &str) -> Result<RoomChannel> {
        self.check_authority(local_hub, &self.room_id, local_hub, self.authority_epoch)?;
        let key = canonical_key(key)?;
        if let Some(row) = self
            .room_channels
            .iter_mut()
            .find(|c| c.canonical_key_json == key)
        {
            row.authority_epoch = self.authority_epoch;
            return Ok(row.clone());
        }
        let mut n = self.room_channels.len() + 1;
        let mut channel_id = format!("c{n}");
        while self
            .room_channels
            .iter()
            .any(|c| c.channel_id == channel_id)
        {
            n += 1;
            channel_id = format!("c{n}");
        }
        let row = RoomChannel {
            room_id: self.room_id.clone(),
            authority_hub_id: self.authority_hub_id.clone(),
            authority_epoch: self.authority_epoch,
            channel_id,
            canonical_key_json: key,
        };
        self.room_channels.push(row.clone());
        Ok(row)
    }

    pub fn apply_channel(
        &mut self,
        source: &str,
        capabilities: &[String],
        mut row: RoomChannel,
    ) -> Result<bool> {
        require(capabilities, CHANNELS_CAPABILITY)?;
        self.check_authority(
            source,
            &row.room_id,
            &row.authority_hub_id,
            row.authority_epoch,
        )?;
        if row.channel_id.eq_ignore_ascii_case(MAIN_CHANNEL_ID)
            || row.channel_id.is_empty()
            || row.channel_id.len() > 16
            || !row
                .channel_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(invalid("invalid or reserved channel_id"));
        }
        row.canonical_key_json = canonical_key(&row.canonical_key_json)?;
        for current in &mut self.room_channels {
            if current.channel_id == row.channel_id
                && current.canonical_key_json == row.canonical_key_json
            {
                if current.authority_epoch == row.authority_epoch {
                    return Ok(false);
                }
                self.authority_epoch = row.authority_epoch;
                *current = row;
                return Ok(true);
            }
            if current.channel_id == row.channel_id
                || current.canonical_key_json == row.canonical_key_json
            {
                return Err(invalid("room channel id or canonical key conflict"));
            }
        }
        self.authority_epoch = row.authority_epoch;
        self.room_channels.push(row);
        Ok(true)
    }
}

fn canonical_key(key: &str) -> Result<String> {
    let pairs: Vec<(String, String)> = serde_json::from_str(key).map_err(|_| {
        invalid("channel key must be an array of [node_id, canonical_peer_id] pairs")
    })?;
    let mut members = BTreeSet::new();
    let invalid_id =
        |id: &str| id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control());
    for (node, peer) in pairs {
        if invalid_id(&node) || invalid_id(&peer) || peer.contains(':') {
            return Err(invalid("invalid channel node_id or canonical_peer_id"));
        }
        members.insert((node, peer));
    }
    if members.is_empty() {
        return Err(invalid("channel key must contain at least one member"));
    }
    // Tuple ordering compares node then peer by UTF-8 bytes, as in channels-store.
    Ok(serde_json::to_string(&members)?)
}
