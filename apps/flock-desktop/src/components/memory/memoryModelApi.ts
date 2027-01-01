import { ApiError, request } from "../../api";
import { byteLength, maxSummaryBytes, validCosine, validDimensions, validPeer, validServiceUrl, validTimeout } from "./memoryModelValidation";

export interface MemoryRetrieval {
  mode: "hybrid" | "lexical_fallback";
  provider: string;
  model_id: string;
  degraded_reason?: string | null;
}

export interface MemoryScoreBreakdown {
  lexical_rank?: number | null;
  semantic_score?: number | null;
  rrf_score?: number;
}

export type EmbeddingProvider = "hash" | "onnx" | "http";
export const calibratedModel = "multilingual-e5-small";

export interface SavedKey {
  has_api_key: boolean;
  api_key_hint?: string | null;
}

export interface EmbeddingCounts {
  total: number;
  embedded: number;
  pending: number;
  running?: boolean;
}

export interface EmbeddingStatus extends SavedKey {
  configured?: boolean;
  enabled?: boolean;
  bilingual_calibration?: boolean;
  provider: EmbeddingProvider;
  model: string;
  dimensions: number;
  ready: boolean;
  degraded: boolean;
  degraded_reason?: string;
  effective_provider?: string | null;
  effective_model?: string | null;
  backfill_error?: string | null;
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
  context_minimum_cosine: number | null;
  query_prefix?: string | null;
  passage_prefix?: string | null;
  endpoint?: string | null;
  mirror_url?: string | null;
  local_model_dir?: string | null;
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
  bilingual_calibration?: boolean;
  model?: string;
  revision?: string;
  dimensions?: number;
  minimum_cosine?: number;
  context_minimum_cosine?: number | null;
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
type LocalModel = { endpoint: string; model: string; timeout_secs?: number };
export type RefinerPeer = { id: string; display_name: string; online: boolean };

export interface RefinerConfig {
  mode: RefinerMode;
  features: RefinerFeatures;
  local_model?: LocalModel & SavedKey;
  flock_agent?: { peer_id: string; timeout_secs: number };
  available_peers?: RefinerPeer[];
}

export interface RefinerSummary {
  source: "local_model" | "flock_agent" | "deterministic";
  advisory_only: true;
  fallback_reason: string | null;
  value: { summary: string; key_points: string[] };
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
const count = (n: number) => Number.isSafeInteger(n) && n >= 0;
const validCounts = (value: EmbeddingCounts) =>
  value && [value.total, value.embedded, value.pending].every(count)
    && value.embedded + value.pending === value.total
    && (value.running == null || typeof value.running === "boolean");
const validKey = (value: SavedKey) =>
  typeof value.has_api_key === "boolean" && optionalString(value.api_key_hint);

function validPeers(peers: RefinerPeer[]) {
  return Array.isArray(peers) && peers.every(p => p && isString(p.id) && validPeer(p.id)
    && isString(p.display_name) && typeof p.online === "boolean")
    && new Set(peers.map(p => p.id)).size === peers.length;
}

function validRefiner(value: RefinerConfig) {
  const f = value?.features;
  const local = value?.local_model;
  const agent = value?.flock_agent;
  const peers = value?.available_peers;
  return value && ["off", "local_model", "flock_agent"].includes(value.mode)
    && f && [f.learn, f.summarize, f.conflicts, f.consolidate].every(v => typeof v === "boolean")
    && (local == null || (isString(local.endpoint) && isString(local.model) && validKey(local)
      && (local.timeout_secs === undefined || validTimeout(local.timeout_secs))))
    && (agent == null || (isString(agent.peer_id) && validTimeout(agent.timeout_secs)))
    && (peers == null || validPeers(peers));
}

function validCatalog(value: EmbeddingCatalog) {
  return Array.isArray(value?.models) && value.models.every(m =>
    m && [m.id, m.name, m.query_prefix, m.passage_prefix].every(isString)
    && !!m.id.trim() && !!m.name.trim() && strings(m.languages) && validDimensions(m.dimensions) && count(m.size_mb)
    && optionalString(m.local_path) && optionalString(m.sha256)
    && typeof m.recommended === "boolean" && typeof m.installed === "boolean")
    && new Set(value.models.map(m => m.id)).size === value.models.length
    && Array.isArray(value.mirrors) && value.mirrors.every(m => m && [m.id, m.label, m.base_url].every(isString)
      && !!m.id.trim() && m.id !== "custom" && validServiceUrl(m.base_url))
    && new Set(value.mirrors.map(m => m.id)).size === value.mirrors.length;
}

function validStatus(value: EmbeddingStatus) {
  const d = value?.download;
  const h = value?.history;
  return value && ["hash", "onnx", "http"].includes(value.provider)
    && isString(value.model) && validDimensions(value.dimensions) && validCosine(value.minimum_cosine)
    && (value.context_minimum_cosine === null
      || (validCosine(value.context_minimum_cosine) && value.context_minimum_cosine >= value.minimum_cosine))
    && validCounts(value.vault) && validCounts(h) && strings(h.workspaces)
    && ["all", "selected"].includes(h.workspaces_mode)
    && (value.configured === undefined || typeof value.configured === "boolean")
    && (value.enabled === undefined || typeof value.enabled === "boolean")
    && (value.bilingual_calibration === undefined || typeof value.bilingual_calibration === "boolean")
    && [value.ready, value.degraded, value.background, h.enabled, h.running].every(v => typeof v === "boolean")
    && validKey(value) && [value.endpoint, value.mirror_url, value.local_model_dir, value.degraded_reason,
      value.query_prefix, value.passage_prefix, value.effective_provider, value.effective_model, value.backfill_error].every(optionalString)
    && (d == null || (isString(d.model_id) && ["idle", "downloading", "ready", "failed"].includes(d.state)
      && count(d.downloaded_bytes) && (d.total_bytes == null || count(d.total_bytes))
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

async function read<T>(path: string, valid: (value: T) => boolean, signal?: AbortSignal, method = "GET", body?: unknown) {
  const value = await send<T>(path, method, signal, body);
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
  refinerPeers: (signal?: AbortSignal) => read("refiner/peers", validPeers, signal),
  async summarize(text: string, signal?: AbortSignal): Promise<RefinerSummary> {
    if (!text.trim() || text.includes("\0") || byteLength(text) > maxSummaryBytes) throw new Error("Invalid summary input");
    const { refiner } = await read<{ refiner: RefinerSummary }>("refiner/summarize", result => {
      const r = result?.refiner;
      return r?.advisory_only === true && ["deterministic", "local_model", "flock_agent"].includes(r.source)
        && (r.fallback_reason === null || isString(r.fallback_reason))
        && isString(r.value?.summary) && strings(r.value.key_points);
    }, signal, "POST", { text });
    return refiner;
  },
  async refinerConfig(signal?: AbortSignal): Promise<RefinerConfig> {
    const { mode, features, local_model, flock_agent, available_peers } = await read("refiner/config", validRefiner, signal);
    const local = local_model && {
      endpoint: local_model.endpoint, model: local_model.model,
      timeout_secs: local_model.timeout_secs,
      has_api_key: local_model.has_api_key, api_key_hint: local_model.api_key_hint,
    };
    return { mode, features, local_model: local, flock_agent, available_peers };
  },
  saveRefiner({ mode, features, local_model, flock_agent }: RefinerUpdate, signal?: AbortSignal) {
    return write("refiner/config", "PUT", signal, {
      mode, features, flock_agent,
      local_model: local_model && {
        endpoint: local_model.endpoint, model: local_model.model, timeout_secs: local_model.timeout_secs, ...keyUpdate(local_model),
      },
    });
  },
  async testRefiner(signal?: AbortSignal): Promise<RefinerTestResult> {
    const { ok, latency_ms, detail } = await read<RefinerTestResult>("refiner/test", result =>
      typeof result?.ok === "boolean" && count(result.latency_ms) && isString(result.detail), signal, "POST");
    return { ok, latency_ms, detail };
  },
  embeddingCatalog: (signal?: AbortSignal) => read("embedding/catalog", validCatalog, signal),
  async setEmbeddingEnabled(enabled: boolean, signal?: AbortSignal) {
    // Send just the switch. Never apply fields in the editor or overwrite a saved credential.
    const { api_key: _ignored, ...updated } = await read<EmbeddingStatus & { api_key?: unknown }>(
      "embedding/config", validStatus, signal, "PUT", { enabled },
    );
    if (updated.enabled !== enabled) throw new Error("Embedding switch not confirmed");
    return updated;
  },
  saveEmbedding(config: EmbeddingConfig, signal?: AbortSignal) {
    const {
      provider, model, revision, dimensions, minimum_cosine, context_minimum_cosine, endpoint,
      mirror_url, local_model_dir, background, history_workspaces, all_history_workspaces, query_prefix, passage_prefix,
    } = config;
    return write("embedding/config", "PUT", signal, {
      provider, model, revision, dimensions, minimum_cosine, context_minimum_cosine, endpoint,
      bilingual_calibration: provider === "onnx" && model === calibratedModel ? config.bilingual_calibration : undefined,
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
