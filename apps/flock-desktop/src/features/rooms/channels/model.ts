import type { ChatMessage, PeerStatusSummary, Room, RoomChannel } from "@/types";

export const MAIN_CHANNEL_ID = "main";
export type ChannelParticipant = readonly [nodeId: string, canonicalPeerId: string];
export interface ChannelMember {
  id: string;
  participant: ChannelParticipant;
}

export function messageChannelId(message?: Pick<ChatMessage, "channel_id">) {
  return message?.channel_id?.trim() || MAIN_CHANNEL_ID;
}

const utf8 = new TextEncoder();
function compareBytes(a: Uint8Array, b: Uint8Array) {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    if (a[i] !== b[i]) return a[i] - b[i];
  }
  return a.length - b.length;
}

// Validate the original ID, never a trimmed replacement. BOM is Cf rather than
// White_Space, and U+2065 is the reserved gap in the U+2060–206F format range.
function validId(id: string) {
  return typeof id === "string" && id.length > 0 && id.trim() === id &&
    !/[\p{White_Space}\p{Cc}\p{Cf}\p{Cs}\u2065]/u.test(id);
}

function validParticipant(node: string, peer: string) {
  return validId(node) && validId(peer) && !peer.startsWith("@") && !peer.includes(":") && peer.toLowerCase() !== "all";
}

function validMember({ id, participant: [node, peer] }: ChannelMember) {
  return validId(id) && id !== MAIN_CHANNEL_ID && id.toLowerCase() !== "human" &&
    validParticipant(node, peer) && peer.toLowerCase() !== "human";
}

/** Sort the two fields independently, before JSON escaping. JS string order is UTF-16. */
export function canonicalChannelKey(participants: readonly ChannelParticipant[]): string | null {
  const unique = new Map<string, ChannelParticipant>();
  for (const [node, peer] of participants) {
    if (!validParticipant(node, peer)) return null;
    if (peer.toLowerCase() === "human") continue;
    const pair: ChannelParticipant = [node, peer];
    unique.set(JSON.stringify(pair), pair);
  }
  if (!unique.size) return null;
  return JSON.stringify([...unique.values()]
    .map(pair => ({ pair, node: utf8.encode(pair[0]), peer: utf8.encode(pair[1]) }))
    .sort((a, b) => compareBytes(a.node, b.node) || compareBytes(a.peer, b.peer))
    .map(({ pair }) => pair));
}

/** The roster supplies endpoint metadata only; it must never expand room membership. */
export function channelMembers(room: Room, peers: readonly PeerStatusSummary[]): ChannelMember[] {
  const endpoints = new Map(peers.map(peer => [peer.id, peer.endpoint]));
  const members = new Map<string, ChannelMember>();
  for (const id of room.members ?? []) {
    const endpoint = endpoints.get(id);
    const node = endpoint?.kind === "remote" ? endpoint.remote_hub_id :
      endpoint?.kind === "cloud_pull" ? endpoint.node_id : "local";
    // Resolve routed roster IDs only via endpoint metadata; never split a node ID on ':'.
    const peer = endpoint?.kind === "remote" ? endpoint.remote_peer_id ?? id : id;
    if (!node) continue;
    const member: ChannelMember = { id, participant: [node, peer] };
    if (!validMember(member)) continue;
    const key = JSON.stringify(member.participant);
    if (!members.has(key)) members.set(key, member);
  }
  return [...members.values()];
}

export function selectedChannelKey(members: readonly ChannelMember[], selection: readonly string[]) {
  const ids = new Set(selection);
  const subset = members.filter(member => ids.has(member.id));
  if (subset.length < 2 || subset.length !== ids.size || !subset.every(validMember)) return null;
  // Even all room members form an explicit subset, not the reserved main channel.
  return canonicalChannelKey(subset.map(member => member.participant));
}

export interface ChannelTab {
  id: string;
  label: string;
  count: number;
  canonicalKey: string;
}

/** Resolve a stored key only against current members, including for composer targeting. */
export function membersForKey(members: readonly ChannelMember[], key: string): string[] {
  try {
    const pairs: unknown = JSON.parse(key);
    if (!Array.isArray(pairs)) return [];
    const keys = new Set(pairs.map(pair => JSON.stringify(pair)));
    const subset = members.filter(member => keys.has(JSON.stringify(member.participant)));
    return subset.length === pairs.length && subset.every(validMember) ? subset.map(member => member.id) : [];
  } catch {
    return [];
  }
}

/** Only materialized channels, observed messages and the single active draft contribute tabs. */
export function buildChannelTabs(
  roomId: string,
  channels: readonly RoomChannel[],
  messages: readonly ChatMessage[],
  selected: string,
  members: readonly ChannelMember[],
) {
  const byId = new Map<string, ChannelTab>();
  function add(id: string, key = id, label = "", count = 0) {
    const title = label.trim() || (key.startsWith("[") && membersForKey(members, key).join(" + ")) || id;
    const tab = { id, label: title, count, canonicalKey: key };
    byId.set(id, tab);
    return tab;
  }
  add(MAIN_CHANNEL_ID, "[]");
  let activeId = selected;
  for (const channel of channels) {
    if (channel.room_id !== roomId) continue;
    const id = channel.channel_id;
    // Even for callers bypassing decode, never attribute a subset's label or
    // totals to virtual main. Ignore the entire conflicting row, not just its key.
    if (id === MAIN_CHANNEL_ID && channel.canonical_key_json !== "[]") continue;
    // The server's opaque ID can arrive after a user opened a virtual subset.
    if (selected !== MAIN_CHANNEL_ID && id !== MAIN_CHANNEL_ID && channel.canonical_key_json === selected) {
      activeId = id;
    }
    add(id, channel.canonical_key_json, channel.display_label, channel.message_count);
  }
  const counts = new Map<string, number>();
  const seen = new Set<string>();
  for (const message of messages) {
    if (message.room_id !== roomId || seen.has(message.id)) continue;
    seen.add(message.id);
    const id = messageChannelId(message);
    counts.set(id, (counts.get(id) ?? 0) + 1);
  }
  for (const [id, count] of counts) {
    const tab = byId.get(id) ?? add(id);
    // The local history is a window, not an increment to the server total.
    tab.count = Math.max(tab.count, count);
  }
  const active = byId.get(activeId) ?? add(activeId);
  const tabs = [...byId.values()].filter(tab => tab.id === MAIN_CHANNEL_ID || tab.count > 0 || tab === active);
  return { active, tabs };
}
