import { gptBotsSchema, type CloudKit } from "../../../../cloudKits";

export type ProviderUrlResult =
  | { ok: false; reason: "empty" | "invalid" }
  | { ok: true; baseUrl: string; host: string; schema: string | null }
  | { ok: true; baseUrl: null; host: null; schema: null };

// Save and generate use this same normalized address. "empty" allows a separate
// clear-config action, but cannot authorize issuance for a URL-based provider.
export function validateProviderUrl(
  provider: CloudKit,
  raw: string | null | undefined,
  nodeId: string,
): ProviderUrlResult {
  if (provider === "gptbots-bridge" || provider === "grok-bridge") {
    return { ok: true, baseUrl: null, host: null, schema: null };
  }

  const value = raw?.trim();
  if (!value) return { ok: false, reason: "empty" };

  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return { ok: false, reason: "invalid" };
  }

  let schema: string | null = null;
  if (provider === "gptbots-tool") {
    schema = gptBotsSchema(value, nodeId);
    if (schema === null) return { ok: false, reason: "invalid" };
  } else if (
    (url.protocol !== "http:" && url.protocol !== "https:") ||
    url.username || url.password || url.search || url.hash
  ) {
    return { ok: false, reason: "invalid" };
  }
  return { ok: true, baseUrl: url.href.replace(/\/+$/, ""), host: url.host, schema };
}

type RequestKey = { readonly scopeId: number; readonly requestId: number };
type Target = { readonly provider: CloudKit; readonly nodeId: string; readonly displayName: string };

export type ProvisionState = RequestKey & (
  | { readonly phase: "idle" }
  | {
      readonly phase: "issuing" | "issueFailed" | "registering" | "registrationFailed" | "complete";
      readonly target: Target;
    }
);

export type ProvisionEvent = RequestKey & (
  | (Target & { type: "start"; savedUrl: string | null | undefined; draftUrl?: string | null })
  | { type: "issued" | "issueFailed" | "registered" | "registrationFailed" | "retryRegistration" | "reset" }
);

// Start at { phase: "idle", scopeId, requestId: 0 } per desktop scope. Dispatch
// with the current key, capturing it when a write begins. Only a new issuing or
// registering state requests a write. The one-time token stays with the caller.
export function reduceProvision(state: ProvisionState, event: ProvisionEvent): ProvisionState {
  const { scopeId, requestId, phase } = state;
  if (event.scopeId !== scopeId || event.requestId !== requestId) return state;

  switch (event.type) {
    case "start": {
      if (phase !== "idle" && phase !== "issueFailed") return state;
      const { provider, nodeId, displayName, savedUrl, draftUrl } = event;
      const saved = validateProviderUrl(provider, savedUrl, nodeId);
      if (!saved.ok) return state;
      if (draftUrl !== undefined && draftUrl !== savedUrl) {
        const draft = validateProviderUrl(provider, draftUrl, nodeId);
        if (!draft.ok || draft.baseUrl !== saved.baseUrl) return state;
      }
      // Project the public fields explicitly. Do not retain the URL, schema,
      // original event, response or error in state, even on partial failure.
      return { scopeId, requestId: requestId + 1, phase: "issuing", target: { provider, nodeId, displayName } };
    }
    case "issueFailed":
      return phase === "issuing" ? { ...state, phase: "issueFailed" } : state;
    case "issued":
    case "retryRegistration":
      if (phase !== (event.type === "issued" ? "issuing" : "registrationFailed")) return state;
      return { ...state, phase: "registering", requestId: requestId + 1 };
    case "registrationFailed":
      return phase === "registering" ? { ...state, phase: "registrationFailed" } : state;
    case "registered":
      return phase === "registering" ? { ...state, phase: "complete" } : state;
    case "reset":
      if (phase === "issuing" || phase === "registering") return state;
      return { phase: "idle", scopeId, requestId: requestId + 1 };
  }
}
