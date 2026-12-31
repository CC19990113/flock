import { workspaceGroupKey } from "../rooms/sidebar/model";

// Only produces a sidebar key. No filesystem calls, expansion or URL resolution.
export function destinationKey(value: string): string | null {
  if (!value || value.length > 1024 || value.trim() !== value) return null;
  const windows = /^[a-z]:[\\/]/i.test(value);
  if (!windows && !value.startsWith("/")) return null;
  const relative = windows ? value.slice(3).replaceAll("\\", "/") : value.slice(1);
  const parts = relative.replace(/\/$/, "").split("/");
  for (const part of parts) {
    if (!part || part.length > 255 || part.startsWith(".") || part.endsWith(".")
      || part.trim() !== part || /[^\p{L}\p{M}\p{N} _.()+@-]/u.test(part)
      || (windows && /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]) *(?:\.|$)/i.test(part))) {
      return null;
    }
  }
  return workspaceGroupKey(value);
}
