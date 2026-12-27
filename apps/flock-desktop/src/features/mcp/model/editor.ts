import { ASSET_PEERS, type McpTransport, type UpsertMcpServerRequest } from "../../../types";

export type Pair = [string, string];

export function buildInitialForm(server?: UpsertMcpServerRequest) {
  const transport = server?.transport;
  return {
    id: server?.id ?? "",
    description: server?.description ?? "",
    transportType: transport?.type ?? "stdio",
    command: transport?.type === "stdio" ? transport.command : "",
    argsText: transport?.type === "stdio" ? transport.args.join("\n") : "",
    cwd: transport?.type === "stdio" ? transport.cwd ?? "" : "",
    url: transport && transport.type !== "stdio" ? transport.url : "",
    envRows: transport?.type === "stdio" ? Object.entries(transport.env) : [],
    headerRows: transport && transport.type !== "stdio" ? Object.entries(transport.headers) : [],
    enabledPeers: [...(server?.enabled_peers ?? ASSET_PEERS)],
    keepAlive: server?.keep_alive ?? false,
    idleTimeoutSecs: String(server?.idle_timeout_secs ?? 600),
    callTimeoutSecs: String(server?.call_timeout_secs ?? 60),
  };
}

export type McpForm = ReturnType<typeof buildInitialForm>;

function record(rows: Pair[]): Record<string, string> {
  return Object.fromEntries(rows.filter(([key]) => key.trim()).map(([key, value]) => [key.trim(), value]));
}

export function formToPayload(form: McpForm): UpsertMcpServerRequest {
  const transport: McpTransport = form.transportType === "stdio" ? {
    type: "stdio", command: form.command.trim(),
    args: form.argsText.split("\n").filter(Boolean),
    env: record(form.envRows), cwd: form.cwd.trim() || null,
  } : {
    type: form.transportType, url: form.url.trim(), headers: record(form.headerRows),
  };
  return {
    id: form.id.trim(), description: form.description.trim() || null,
    transport, enabled_peers: form.enabledPeers, keep_alive: form.keepAlive,
    idle_timeout_secs: Number(form.idleTimeoutSecs), call_timeout_secs: Number(form.callTimeoutSecs),
  };
}

function object(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || !value || Array.isArray(value)) throw new TypeError();
  return value as Record<string, unknown>;
}

function string(value: unknown) {
  if (typeof value !== "string") throw new TypeError();
  return value;
}

function scalar(value: unknown) {
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") return String(value);
  throw new TypeError();
}

function map(value: unknown) {
  return record(Object.entries(object(value ?? {})).map(([key, item]) => [key, scalar(item)]));
}

function list(value: unknown, convert = string) {
  if (!Array.isArray(value)) throw new TypeError();
  return value.map(convert);
}

// Support a full DTO, a transport fragment, or one standard mcpServers entry.
// The original ID is authoritative for an edit, even after switching tabs.
export function parseRawMcpJson(text: string, form: McpForm, fixedId?: string): UpsertMcpServerRequest {
  let data = object(JSON.parse(text));
  let id = string(data.id ?? "").trim() || form.id.trim();
  if ("mcpServers" in data) {
    const entries = Object.entries(object(data.mcpServers));
    if (entries.length !== 1) throw new TypeError();
    const [key, value] = entries[0];
    id = key.trim();
    data = object(value);
  }
  const raw = object(data.transport ?? data);
  const type = raw.type === undefined ? ("command" in raw ? "stdio" : "http")
    : string(raw.type).trim().toLowerCase();
  let transport: McpTransport;
  if (type === "stdio") {
    transport = {
      type, command: string(raw.command ?? "").trim(), args: list(raw.args ?? [], scalar),
      cwd: string(raw.cwd ?? "").trim() || null, env: map(raw.env),
    };
  } else if (type === "http" || type === "sse") {
    transport = { type, url: string(raw.url ?? "").trim(), headers: map(raw.headers) };
  } else {
    throw new TypeError();
  }
  const keep = data.keep_alive ?? form.keepAlive;
  const idle = data.idle_timeout_secs ?? Number(form.idleTimeoutSecs);
  const call = data.call_timeout_secs ?? Number(form.callTimeoutSecs);
  if (typeof keep !== "boolean" || typeof idle !== "number" || typeof call !== "number") throw new TypeError();
  return {
    id: fixedId ?? id, transport,
    description: data.description === null ? null : string(data.description ?? form.description).trim() || null,
    enabled_peers: list(data.enabled_peers ?? form.enabledPeers).map(peer => peer.trim().toLowerCase()).filter(Boolean),
    keep_alive: keep, idle_timeout_secs: idle, call_timeout_secs: call,
  };
}

export function validationError(body: UpsertMcpServerRequest) {
  if (!body.id.trim()) return "validationIdRequired";
  if (body.transport.type === "stdio") {
    if (!body.transport.command.trim()) return "validationCommandRequired";
  } else if (!body.transport.url.trim()) return "validationUrlRequired";
  if (!Number.isSafeInteger(body.idle_timeout_secs) || (body.idle_timeout_secs ?? 0) < 10 ||
      !Number.isSafeInteger(body.call_timeout_secs) || (body.call_timeout_secs ?? 0) < 5) return "timeout";
  return null;
}
