import type { UpdateCheckResult } from "../../../types";

// Do not forward an arbitrary URL to the host's browser fallback.
export function officialRelease(url?: string | null): string | null {
  if (!url || /\s/.test(url)) return null;
  return /^https:\/\/github\.com\/CC19990113\/flock\/releases(?:\/latest|\/tag\/(?:[a-zA-Z0-9_.+-]|%2[Bb])+)?\/?$/.test(url)
    && !/\/\.{1,2}\/?$/.test(url) ? url : null;
}

export function versionLabel(version?: string | null) {
  return version?.trim() ? "v" + version.trim().replace(/^v/i, "") : "—";
}

// Keep the exact arguments the host will pass to the installer in the review identity.
export function installTarget(info?: UpdateCheckResult | null) {
  if (!info?.hasUpdate || !info.canInstallInApp || !info.latestVersion.trim() ||
      !info.assetName?.trim() || !info.downloadUrl?.trim() || !info.sha256Url?.trim()) return null;
  return JSON.stringify([info.currentVersion, info.latestVersion, info.assetName, info.assetSize,
    info.downloadUrl, info.sha256Url]);
}

export function progressView(stage: string, value?: number | null) {
  const percent = value != null && Number.isFinite(value) && value >= 0 && value <= 100 ? value : null;
  switch (stage) {
    case "downloading": return { stage, percent } as const;
    case "verifying":
    case "installing":
    case "restarting":
    case "opened_installer": return { stage, percent: null } as const;
    default: return { stage: "unknown", percent: null } as const;
  }
}

export function failureKind(message: string) {
  if (/signature|signing identity|apple team|gatekeeper|ad[ -]?hoc|notari[sz]/i.test(message)) return "signature";
  if (/checksum mismatch|digest mismatch|sha-?256 mismatch/i.test(message)) return "digest";
  if (/permission|access denied|read.only|EACCES|EPERM/i.test(message)) return "permission";
  if (/timed? ?out|connection failed|network|HTTP \d{3}|failed to (fetch|download)|download interrupted|request failed/i.test(message)) return "network";
  if (/sha256sums|checksum|manifest|unverified installation/i.test(message)) return "manifest";
  if (/helper startup|installer launch/i.test(message)) return "helper";
  return "other";
}

// Acquire before calling the host. A completion from a previous mount cannot unlock a later action.
export function createUpdateLock() {
  let owner: symbol | undefined;
  return {
    get busy() { return !!owner; },
    reset() { owner = undefined; },
    acquire() {
      if (owner) return null;
      const ticket = Symbol();
      owner = ticket;
      return {
        current: () => owner === ticket,
        finish() {
          if (owner !== ticket) return false;
          owner = undefined;
          return true;
        },
      };
    },
  };
}
