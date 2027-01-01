import { ApiError, request } from "../../api";

export interface MemoryRetrieval {
  mode: "hybrid" | "lexical_fallback";
  provider: string;
  model_id: string;
  degraded_reason?: string;
}

export interface MemoryScoreBreakdown {
  lexical_rank?: number;
  semantic_score?: number;
  rrf_score?: number;
}

export type EmbeddingProvider = "hash" | "onnx" | "http";

export interface SavedKey {
  has_api_key: boolean;
  api_key_hint?: string;
}

export interface EmbeddingCounts {
  total: number;
  embedded: number;
  pending: number;
}

export interface EmbeddingStatus extends SavedKey {
  provider: EmbeddingProvider;
  model: string;
  dimensions: number;
  ready: boolean;
  degraded: boolean;
  degraded_reason?: string;
  download?: {
    model_id: string;
    state: "idle" | "downloading" | "ready" | "failed";
    downloaded_bytes: number;
    total_bytes?: number;
    error?: string;
  };
  vault: EmbeddingCounts;
  history: EmbeddingCounts & {
    enabled: boolean;
    workspaces_mode: "selected" | "all";
    workspaces: string[];
    running: boolean;
  };
  minimum_cosine: number;
  context_minimum_cosine: number;
  endpoint?: string;
  mirror_url?: string;
  local_model_dir?: string;
  background: boolean;
}

export interface EmbeddingModel {
  id: string;
  name: string;
  dimensions: number;
  size_mb: number;
  languages: string[];
  query_prefix: string;
  passage_prefix: string;
  recommended: boolean;
  installed: boolean;
  local_path?: string;
  sha256?: string;
}

export interface EmbeddingCatalog {
  models: EmbeddingModel[];
  mirrors: { id: string; label: string; base_url: string }[];
}

export interface KeyUpdate {
  api_key?: string;
  clear_api_key?: boolean;
}

export interface EmbeddingConfig extends KeyUpdate {
  provider: EmbeddingProvider;
  model?: string;
  revision?: string;
  dimensions?: number;
  minimum_cosine?: number;
  context_minimum_cosine?: number;
  endpoint?: string;
  mirror_url?: string;
  local_model_dir?: string;
  background?: boolean;
  history_workspaces?: string[];
  all_history_workspaces?: boolean;
  query_prefix?: string;
  passage_prefix?: string;
}

export interface ModelDownload {
  model_id: string;
  mirror_url?: string;
  local_dir?: string;
}

export type BackfillTarget = "vault" | "history" | "all";

export type RefinerMode = "off" | "local_model" | "flock_agent";
export type RefinerFeatures = Record<"learn" | "summarize" | "conflicts" | "consolidate", boolean>;
type LocalModel = { endpoint: string; model: string };

export interface RefinerConfig {
  mode: RefinerMode;
  features: RefinerFeatures;
  local_model?: LocalModel & SavedKey;
  flock_agent?: { peer_id: string; timeout_secs: number };
  available_peers?: { id: string; display_name: string; online: boolean }[];
}

export interface RefinerUpdate extends Pick<RefinerConfig, "mode" | "features" | "flock_agent"> {
  local_model?: LocalModel & KeyUpdate;
}

export interface RefinerTestResult {
  ok: boolean;
  latency_ms: number;
  detail: string;
}

const isString = (value: unknown) => typeof value === "string";
const optionalString = (value: unknown) => value == null || isString(value);
const strings = (value: unknown) => Array.isArray(value) && value.every(isString);
const validCounts = (value: EmbeddingCounts) =>
  value && [value.total, value.embedded, value.pending].every(n => Number.isSafeInteger(n) && n >= 0);
const validKey = (value: SavedKey) =>
  typeof value.has_api_key === "boolean" && optionalString(value.api_key_hint);

function validRefiner(value: RefinerConfig) {
  const f = value?.features;
  const local = value?.local_model;
  const agent = value?.flock_agent;
  const peers = value?.available_peers;
  return value && ["off", "local_model", "flock_agent"].includes(value.mode)
    && f && [f.learn, f.summarize, f.conflicts, f.consolidate].every(v => typeof v === "boolean")
    && (local == null || (isString(local.endpoint) && isString(local.model) && validKey(local)))
    && (agent == null || (isString(agent.peer_id) && Number.isSafeInteger(agent.timeout_secs)))
    && (peers == null || (Array.isArray(peers) && peers.every(p =>
      p && isString(p.id) && isString(p.display_name) && typeof p.online === "boolean")));
}

function validCatalog(value: EmbeddingCatalog) {
  return Array.isArray(value?.models) && value.models.every(m =>
    m && [m.id, m.name, m.query_prefix, m.passage_prefix].every(isString)
    && strings(m.languages) && Number.isFinite(m.dimensions) && Number.isFinite(m.size_mb)
    && typeof m.recommended === "boolean" && typeof m.installed === "boolean")
    && Array.isArray(value.mirrors) && value.mirrors.every(m => m && [m.id, m.label, m.base_url].every(isString));
}

function validStatus(value: EmbeddingStatus) {
  const d = value?.download;
  const h = value?.history;
  return value && ["hash", "onnx", "http"].includes(value.provider)
    && isString(value.model) && [value.dimensions, value.minimum_cosine, value.context_minimum_cosine].every(Number.isFinite)
    && validCounts(value.vault) && validCounts(h) && strings(h.workspaces)
    && ["all", "selected"].includes(h.workspaces_mode)
    && [value.ready, value.degraded, value.background, h.enabled, h.running].every(v => typeof v === "boolean")
    && validKey(value) && [value.endpoint, value.mirror_url, value.local_model_dir, value.degraded_reason].every(optionalString)
    && (d == null || (isString(d.model_id) && ["idle", "downloading", "ready", "failed"].includes(d.state)
      && Number.isFinite(d.downloaded_bytes) && (d.total_bytes == null || Number.isFinite(d.total_bytes))
      && optionalString(d.error)));
}

// Preserve the desktop transport's auth, retry and scope checks. Provider errors
// can echo request fields, so only pass their HTTP status to the settings UI.
async function send<T>(path: string, method: string, signal?: AbortSignal, body?: unknown): Promise<T> {
  try {
    return await request<T>("/api/v1/memory/" + path, {
      method, signal, ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
  } catch (error) {
    if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
    if (error instanceof ApiError) throw new ApiError(error.status, "", "Memory request failed");
    throw new Error("Memory request failed");
  }
}

async function read<T>(path: string, valid: (value: T) => boolean, signal?: AbortSignal, method = "GET") {
  const value = await send<T>(path, method, signal);
  if (!valid(value)) throw new Error("Invalid memory response");
  return value;
}

async function write(path: string, method: "PUT" | "POST" | "DELETE", signal?: AbortSignal, body?: unknown) {
  await send(path, method, signal, body);
}

function keyUpdate({ api_key, clear_api_key }: KeyUpdate): KeyUpdate {
  if (clear_api_key) return { clear_api_key: true };
  return api_key?.trim() ? { api_key: api_key.trim() } : {};
}

export const memoryModelApi = {
  async refinerConfig(signal?: AbortSignal): Promise<RefinerConfig> {
    const { mode, features, local_model, flock_agent, available_peers } = await read("refiner/config", validRefiner, signal);
    const local = local_model && {
      endpoint: local_model.endpoint, model: local_model.model,
      has_api_key: local_model.has_api_key, api_key_hint: local_model.api_key_hint,
    };
    return { mode, features, local_model: local, flock_agent, available_peers };
  },
  saveRefiner({ mode, features, local_model, flock_agent }: RefinerUpdate, signal?: AbortSignal) {
    return write("refiner/config", "PUT", signal, {
      mode, features, flock_agent,
      local_model: local_model && {
        endpoint: local_model.endpoint, model: local_model.model, ...keyUpdate(local_model),
      },
    });
  },
  async testRefiner(signal?: AbortSignal): Promise<RefinerTestResult> {
    const { ok, latency_ms, detail } = await read<RefinerTestResult>("refiner/test", result =>
      typeof result?.ok === "boolean" && Number.isFinite(result.latency_ms) && isString(result.detail), signal, "POST");
    return { ok, latency_ms, detail };
  },
  embeddingCatalog: (signal?: AbortSignal) => read("embedding/catalog", validCatalog, signal),
  saveEmbedding(config: EmbeddingConfig, signal?: AbortSignal) {
    const {
      provider, model, revision, dimensions, minimum_cosine, context_minimum_cosine, endpoint,
      mirror_url, local_model_dir, background, history_workspaces, all_history_workspaces, query_prefix, passage_prefix,
    } = config;
    return write("embedding/config", "PUT", signal, {
      provider, model, revision, dimensions, minimum_cosine, context_minimum_cosine, endpoint,
      mirror_url, local_model_dir, background, history_workspaces, all_history_workspaces, query_prefix, passage_prefix,
      ...keyUpdate(config),
    });
  },
  downloadModel: (body: ModelDownload, signal?: AbortSignal) =>
    write("embedding/download", "POST", signal, body),
  deleteModel: (id: string, signal?: AbortSignal) =>
    write("embedding/models/" + encodeURIComponent(id), "DELETE", signal),
  backfill: (target: BackfillTarget, signal?: AbortSignal) =>
    write("embedding/backfill", "POST", signal, { target }),
  async embeddingStatus(signal?: AbortSignal): Promise<EmbeddingStatus> {
    const value = await read("embedding/status", validStatus, signal);
    const { api_key: _ignored, ...status } = value as EmbeddingStatus & { api_key?: unknown };
    return status;
  },
};
