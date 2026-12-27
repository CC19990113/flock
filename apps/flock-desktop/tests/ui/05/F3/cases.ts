export const urlCases = [
  { provider: "generic", url: " http://192.168.1.20:47200/ ", baseUrl: "http://192.168.1.20:47200", host: "192.168.1.20:47200" },
  { provider: "generic", url: "http://[::1]:47200/", baseUrl: "http://[::1]:47200", host: "[::1]:47200" },
  { provider: "generic", url: "https://Hub.Test/proxy///", baseUrl: "https://hub.test/proxy", host: "hub.test" },
  { provider: "generic", url: "   ", error: "empty" },
  { provider: "generic", url: "iroh://node", error: "invalid" },
  { provider: "generic", url: "https://user:example@hub.test", error: "invalid" },
  { provider: "generic", url: "http://hub.local:47200/?key=synthetic", error: "invalid" },
  { provider: "generic", url: "https://hub.test/proxy#part", error: "invalid" },
  { provider: "generic", url: "http://", error: "invalid" },
  { provider: "gptbots-tool", url: " https://Hub.Test:8443/edge/// ", baseUrl: "https://hub.test:8443/edge", host: "hub.test:8443" },
  { provider: "gptbots-tool", url: "https://hub.test:443/", baseUrl: "https://hub.test", host: "hub.test" },
  { provider: "gptbots-tool", url: null, error: "empty" },
  { provider: "gptbots-tool", url: "http://192.168.1.20:47200", error: "invalid" },
  { provider: "gptbots-tool", url: "https://user:example@hub.test", error: "invalid" },
  { provider: "gptbots-tool", url: "https://hub.test/?key=synthetic", error: "invalid" },
  { provider: "gptbots-tool", url: "https://hub.test/path#part", error: "invalid" },
  { provider: "gptbots-tool", url: "not a URL", error: "invalid" },
  { provider: "gptbots-bridge", url: null, baseUrl: null, host: null },
  { provider: "grok-bridge", url: "iroh://unrelated", baseUrl: null, host: null },
] as const;

export const initial = { phase: "idle", scopeId: 7, requestId: 0 } as const;
export const target = { provider: "gptbots-tool", nodeId: "bot-1", displayName: "Bot 1" } as const;
export const start = {
  type: "start", scopeId: 7, requestId: 0, ...target, savedUrl: "https://hub.test/edge",
} as const;
export const issued = { type: "issued", scopeId: 7, requestId: 1 } as const;
export const failed = { type: "registrationFailed", scopeId: 7, requestId: 2 } as const;
export const retry = { type: "retryRegistration", scopeId: 7, requestId: 2 } as const;
export const registered = { type: "registered", scopeId: 7, requestId: 2 } as const;
export const sensitiveEvents = [
  { ...start, savedUrl: "https://hub.test/private-address", apiKey: "synthetic-key" },
  { ...issued, token: "synthetic-token", summary: { token_preview: "synthetic-preview" } },
  { ...failed, error: "Bearer synthetic-token" },
  { ...retry, nodeId: "changed", displayName: "changed", token: "synthetic-token" },
  { ...registered, requestId: 3, response: { token: "synthetic-token" } },
] as const;

export const flows = [
  {
    name: "normal registration",
    events: [start, issued, registered],
    phases: ["issuing", "registering", "complete"],
    writes: ["issue", "register"],
  },
  {
    name: "issue failure allows a new explicit attempt and rejects a late success",
    events: [
      start, { type: "issueFailed", scopeId: 7, requestId: 1 }, { ...start, requestId: 1 },
      issued, { ...issued, requestId: 2 }, { ...registered, requestId: 3 },
    ],
    phases: ["issuing", "issueFailed", "issuing", "issuing", "registering", "complete"],
    writes: ["issue", "issue", "register"],
  },
  {
    name: "partial success retries only registration despite duplicate clicks and late replies",
    events: [
      start, { ...start, requestId: 1 }, issued, failed,
      { ...start, requestId: 2, nodeId: "other" }, retry, retry, failed, registered,
      { ...registered, requestId: 3 },
    ],
    phases: [
      "issuing", "issuing", "registering", "registrationFailed", "registrationFailed",
      "registering", "registering", "registering", "registering", "complete",
    ],
    writes: ["issue", "register", "register"],
  },
] as const;
