import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const PKG_ROOT = path.resolve(__dirname, "..");
export const REPO = "CC19990113/flock";
export const BIN_STEM = "flock-iroh-gateway";

export function readPackageVersion() {
  const pkg = JSON.parse(fs.readFileSync(path.join(PKG_ROOT, "package.json"), "utf8"));
  return String(pkg.version || "").replace(/^v/i, "");
}

export function resolvePlatformTarget(platform = process.platform, arch = process.arch) {
  if (platform === "darwin" && arch === "arm64") {
    return { target: "aarch64-apple-darwin", binName: BIN_STEM, checksumFile: "SHA256SUMS-macos.txt" };
  }
  if (platform === "darwin" && arch === "x64") {
    return { target: "x86_64-apple-darwin", binName: BIN_STEM, checksumFile: "SHA256SUMS-macos.txt" };
  }
  if (platform === "linux" && arch === "x64") {
    return { target: "x86_64-unknown-linux-gnu", binName: BIN_STEM, checksumFile: "SHA256SUMS-linux.txt" };
  }
  if (platform === "linux" && arch === "arm64") {
    return { target: "aarch64-unknown-linux-gnu", binName: BIN_STEM, checksumFile: "SHA256SUMS-linux.txt" };
  }
  if (platform === "win32" && arch === "x64") {
    return { target: "x86_64-pc-windows-msvc", binName: `${BIN_STEM}.exe`, checksumFile: "SHA256SUMS-windows.txt" };
  }
  throw new Error(`Unsupported platform for @flock-hub/iroh-gateway: ${platform}/${arch}`);
}

export function assetNameFor(platform = process.platform, arch = process.arch) {
  const { target } = resolvePlatformTarget(platform, arch);
  return platform === "win32" ? `${BIN_STEM}-${target}.exe` : `${BIN_STEM}-${target}`;
}

export function parseSha256ForAsset(sumsText, filename) {
  const wanted = path.basename(filename).trim();
  for (const rawLine of String(sumsText).split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const match = line.match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
    if (!match) continue;
    const entryName = path.basename(match[2].trim().replace(/^\.\//, ""));
    if (entryName === wanted) {
      return match[1].toLowerCase();
    }
  }
  return null;
}

export function getVendorBinaryPath(platform = process.platform) {
  const binName = platform === "win32" ? `${BIN_STEM}.exe` : BIN_STEM;
  return path.join(PKG_ROOT, "vendor", binName);
}

async function fetchBuffer(url) {
  const resp = await fetch(url, {
    headers: { "User-Agent": "flock-iroh-gateway-npm-installer" },
    redirect: "follow",
  });
  if (!resp.ok) {
    const err = new Error(`HTTP ${resp.status} fetching ${url}`);
    err.status = resp.status;
    throw err;
  }
  return Buffer.from(await resp.arrayBuffer());
}

async function fetchChecksumForAsset(baseUrl, assetName, preferredSumsFile) {
  const candidates = [
    `${baseUrl}/SHA256SUMS.txt`,
    `${baseUrl}/${preferredSumsFile}`,
    `${baseUrl}/SHA256SUMS-macos.txt`,
    `${baseUrl}/SHA256SUMS-windows.txt`,
  ].filter((v, i, arr) => arr.indexOf(v) === i);

  let lastErr;
  for (const url of candidates) {
    try {
      const text = (await fetchBuffer(url)).toString("utf8");
      const hash = parseSha256ForAsset(text, assetName);
      if (hash) {
        return hash;
      }
      lastErr = new Error(`Missing SHA-256 checksum entry for ${assetName} in ${path.basename(url)}`);
    } catch (err) {
      lastErr = err;
    }
  }
  throw lastErr || new Error(`Missing SHA-256 checksum entry for ${assetName}`);
}

export async function downloadBinary({
  version = readPackageVersion(),
  platform = process.platform,
  arch = process.arch,
  destPath = getVendorBinaryPath(platform),
  baseUrl = process.env.FLOCK_IROH_GATEWAY_DOWNLOAD_BASE_URL || process.env.FLOCK_DOWNLOAD_BASE_URL || "",
} = {}) {
  const { binName, checksumFile } = resolvePlatformTarget(platform, arch);
  const ver = String(version).replace(/^v/i, "");
  const asset = assetNameFor(platform, arch);

  const candidateBases = baseUrl.trim()
    ? [baseUrl.trim().replace(/\/+$/, "")]
    : [
        `https://github.com/${REPO}/releases/download/v${ver}`,
      ];
  if (!baseUrl.trim() && process.env.FLOCK_ALLOW_LATEST_FALLBACK === "1") {
    candidateBases.push(`https://github.com/${REPO}/releases/latest/download`);
  }

  let assetBuf = null;
  let usedBase = null;
  let lastErr = null;
  for (const base of candidateBases) {
    try {
      assetBuf = await fetchBuffer(`${base}/${asset}`);
      usedBase = base;
      break;
    } catch (err) {
      lastErr = err;
    }
  }
  if (!assetBuf || !usedBase) {
    throw lastErr || new Error(`Failed to download ${asset}`);
  }

  const expectedSha = await fetchChecksumForAsset(usedBase, asset, checksumFile);
  const actualSha = crypto.createHash("sha256").update(assetBuf).digest("hex");
  if (actualSha !== expectedSha) {
    throw new Error(`SHA-256 mismatch for ${asset}: expected ${expectedSha}, got ${actualSha}`);
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-iroh-gateway-"));
  try {
    const staged = path.join(tmpDir, binName);
    fs.writeFileSync(staged, assetBuf);
    fs.mkdirSync(path.dirname(destPath), { recursive: true });
    const stageDest = `${destPath}.tmp-${process.pid}`;
    fs.copyFileSync(staged, stageDest);
    if (platform !== "win32") {
      fs.chmodSync(stageDest, 0o755);
    }
    fs.renameSync(stageDest, destPath);
    return destPath;
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

export async function ensureBinary(options = {}) {
  const destPath = options.destPath || getVendorBinaryPath(options.platform);
  if (fs.existsSync(destPath)) {
    return destPath;
  }
  return downloadBinary({ ...options, destPath });
}
