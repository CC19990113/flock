//! Room-scoped wire checks and merge rules. The local authority binding is trusted;
//! neither a payload's claimed authority nor its capability list grants ownership.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FEDERATION_HISTORY_ID_PREFIX,
    FederationDispatchRequest, FlockError, Result, StreamDeltaPayload,
};
use flock_store::FlockStore;
use serde::{Deserialize, Serialize, de::Deserializer};
use std::collections::HashSet;

pub use flock_core::MAIN_CHANNEL_ID;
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

/// A v1 link has no channel field. The persisted row, including when a caller
/// bypasses the queue or refers to an existing local parent, is authoritative.
pub(crate) fn require_main(store: &FlockStore, room: &str, id: &str) -> Result<()> {
    if store.message_channel_id(room, id)?.as_deref() != Some(MAIN_CHANNEL_ID) {
        return Err(invalid(
            "v1 federation requires a message in the main channel",
        ));
    }
    Ok(())
}

/// An ordinary room mirror has no authority to wake a local session. Require
/// exactly one started route to this sender on the mapped direct parent.
pub(crate) fn reply_origin(
    store: &FlockStore,
    reply: &ChatMessage,
) -> Result<Option<DeliveryRecord>> {
    let Some(parent) = reply.reply_to.as_deref() else {
        return Ok(None);
    };
    let mut matching = store
        .list_deliveries_for_message(parent)?
        .into_iter()
        .filter(|d| {
            d.room_id == reply.room_id
                && d.target_peer == reply.from_peer
                && d.target_session
                    .as_ref()
                    .is_none_or(|session| Some(session) == reply.from_session.as_ref())
        });
    let Some(route) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some()
        || route.attempts == 0
        || !matches!(
            route.status,
            DeliveryStatus::Dispatched | DeliveryStatus::RemoteWaiting | DeliveryStatus::Delivered
        )
    {
        return Ok(None);
    }
    Ok(Some(route))
}

/// Older workers can reply before pushing an explicit delivery status.
pub(crate) fn acknowledge_reply(
    store: &FlockStore,
    route: &DeliveryRecord,
    reply: &ChatMessage,
) -> Result<Option<DeliveryRecord>> {
    if route.status != DeliveryStatus::RemoteWaiting {
        return Ok(None);
    }
    let Some(remote_id) = route.remote_delivery_id.as_deref() else {
        return Ok(None);
    };
    store.apply_remote_delivery_status(
        &route.id,
        remote_id,
        DeliveryStatus::Delivered,
        reply.from_session.as_deref(),
        None,
        None,
    )
}

/// Send the source-local id. Translation happens once, on receipt. Legacy
/// frames without IDs are safe only while the room has no subset channels.
pub(crate) fn outbound_delta(
    store: &FlockStore,
    room: &str,
    delta: &StreamDeltaPayload,
) -> Result<StreamDeltaPayload> {
    if let Some(id) = &delta.message_id {
        require_main(store, room, id)?;
    } else if store.list_room_channels(room)?.len() > 1 {
        return Err(invalid("missing stream message_id in a multi-channel room"));
    }
    Ok(delta.clone())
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
        if store.list_room_channels(room)?.len() > 1 {
            return Err(invalid("missing stream message_id in a multi-channel room"));
        }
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
    if let Some(id) = &mapped {
        require_main(store, room, id)?;
    }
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChannelPublication {
    #[serde(flatten)]
    pub channel: flock_core::RoomChannel,
    pub authority_hub_id: String,
    pub authority_epoch: u64,
}

/// The publication wire format predates the channel metadata fields. Keep the
/// required identity and authority fields required here, while accepting those
/// three metadata fields as absent on legacy five-field publications.
#[derive(Debug, Deserialize)]
struct ChannelPublicationWire {
    room_id: String,
    channel_id: String,
    canonical_key_json: String,
    #[serde(default)]
    display_label: String,
    #[serde(default)]
    created_by: String,
    #[serde(default)]
    created_at: i64,
    authority_hub_id: String,
    authority_epoch: u64,
}

impl<'de> Deserialize<'de> for ChannelPublication {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ChannelPublicationWire::deserialize(deserializer)?;
        Ok(Self {
            channel: flock_core::RoomChannel {
                room_id: wire.room_id,
                channel_id: wire.channel_id,
                canonical_key_json: wire.canonical_key_json,
                display_label: wire.display_label,
                created_by: wire.created_by,
                created_at: wire.created_at,
            },
            authority_hub_id: wire.authority_hub_id,
            authority_epoch: wire.authority_epoch,
        })
    }
}

/// Per-room merge state. The authority and epoch come from the local room
/// binding, not from the incoming payload. Bind `authority_hub_id` to the stable
/// global `node_id`, not a local hub record key.
#[derive(Debug)]
pub struct RoomSync {
    room_id: String,
    authority_hub_id: String,
    authority_epoch: u64,
    summary: Option<RoomSummary>,
    applied_keys: HashSet<String>,
    room_channels: Vec<ChannelPublication>,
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

    pub fn room_channels(&self) -> &[ChannelPublication] {
        &self.room_channels
    }

    /// Only the authority assigns short ids. Replicas may not derive an id from
    /// their own insertion order or silently resolve a key collision to main.
    pub fn allocate_channel(&mut self, local_node: &str, key: &str) -> Result<ChannelPublication> {
        self.check_authority(local_node, &self.room_id, local_node, self.authority_epoch)?;
        let key = canonical_key(key)?;
        if let Some(row) = self
            .room_channels
            .iter_mut()
            .find(|c| c.channel.canonical_key_json == key)
        {
            row.authority_epoch = self.authority_epoch;
            return Ok(row.clone());
        }
        let mut n = self.room_channels.len() + 1;
        let mut channel_id = format!("c{n}");
        while self
            .room_channels
            .iter()
            .any(|c| c.channel.channel_id == channel_id)
        {
            n += 1;
            channel_id = format!("c{n}");
        }
        let row = ChannelPublication {
            channel: flock_core::RoomChannel {
                room_id: self.room_id.clone(),
                display_label: channel_id.clone(),
                channel_id,
                canonical_key_json: key,
                created_by: local_node.to_owned(),
                created_at: flock_core::now_unix_ms(),
            },
            authority_hub_id: self.authority_hub_id.clone(),
            authority_epoch: self.authority_epoch,
        };
        self.room_channels.push(row.clone());
        Ok(row)
    }

    pub fn apply_channel(
        &mut self,
        source: &str,
        capabilities: &[String],
        mut row: ChannelPublication,
    ) -> Result<bool> {
        require(capabilities, CHANNELS_CAPABILITY)?;
        self.check_authority(
            source,
            &row.channel.room_id,
            &row.authority_hub_id,
            row.authority_epoch,
        )?;
        if !flock_core::valid_subset_channel_id(&row.channel.channel_id) {
            return Err(invalid("invalid or reserved channel_id"));
        }
        row.channel.canonical_key_json = canonical_key(&row.channel.canonical_key_json)?;
        for current in &mut self.room_channels {
            if current.channel.channel_id == row.channel.channel_id
                && current.channel.canonical_key_json == row.channel.canonical_key_json
            {
                if current.authority_epoch == row.authority_epoch {
                    return Ok(false);
                }
                self.authority_epoch = row.authority_epoch;
                *current = row;
                return Ok(true);
            }
            if current.channel.channel_id == row.channel.channel_id
                || current.channel.canonical_key_json == row.channel.canonical_key_json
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
    flock_core::canonical_channel_key(&pairs)
}
