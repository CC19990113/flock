export const maxDimensions = 4096;
export const maxSummaryBytes = 128 * 1024;
export const byteLength = (value: string) => new TextEncoder().encode(value).length;
export const validCosine = (n: number) => Number.isFinite(n) && n >= 0 && n <= 1;
export const validDimensions = (n: number) => Number.isInteger(n) && n >= 1 && n <= maxDimensions;
export const validTimeout = (n: number) => Number.isInteger(n) && n >= 1 && n <= 120;
export const validPeer = (id: string) => /^[a-zA-Z0-9._:-]{1,128}$/.test(id)
  && ![".", "..", "all", "human"].includes(id.toLowerCase());
export const validLocalModel = (model: string) => !!model.trim() && byteLength(model) <= 256 && !/\p{Cc}/u.test(model);
export const validHttpModel = (model: string) => validLocalModel(model) && !/\s/.test(model);

export const embeddingPath = "/v1/embeddings";
export const refinerPath = "/v1/chat/completions";

// Check the raw authority and path too. URL() resolves dot segments and
// normalizes non-literal spellings of loopback addresses.
export function validServiceUrl(raw: string, path?: typeof embeddingPath | typeof refinerPath) {
  const parts = /^(https?):\/\/([^/]+)(\/.*)?$/i.exec(raw);
  if (!parts || byteLength(raw) > 2048 || /[\p{Cc}\s\\?#%]/u.test(raw)) return false;
  const [, scheme, authority, pathname = ""] = parts;
  if (authority.includes("@") || authority.endsWith(":") || (path && pathname !== path)
    || pathname.split("/").some(p => p === "." || p === "..")) return false;
  if (path === refinerPath && scheme !== scheme.toLowerCase()) return false;
  try {
    const url = new URL(raw);
    if (!url.hostname || url.port === "0") return false;
    const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
    if (url.protocol === "http:" && !loopback) return false;
    const host = authority.replace(/:\d+$/, "");
    if (path === refinerPath) return url.protocol === "https:" || host === url.hostname;
    return !loopback || host.toLowerCase() === url.hostname;
  } catch {
    return false;
  }
}

const absolute = (path: string) => /^(?:[a-z]:[\\/]|\/|\\\\[^\\/]+[\\/][^\\/]+)/i.test(path);
export const validDirectory = (path: string) => !path || (absolute(path) && !path.includes("\0")
  && !path.split(/[\\/]/).includes(".."));

export function validWorkspace(path: string) {
  if (!path || /[\\/]$|\p{Cc}/u.test(path)) return false;
  if (absolute(path)) return true;
  // SessionGraph also accepts an exact file URI, including escaped spaces.
  const uri = /^file:\/\/([^/]+)?\/([^?#\\]*)$/i.exec(path);
  if (!uri || (uri[1] && (/[@:%\\?#\s]/.test(uri[1]) || [".", ".."].includes(uri[1])))) return false;
  try {
    return !decodeURIComponent(uri[2]).includes("\0");
  } catch {
    return false;
  }
}
