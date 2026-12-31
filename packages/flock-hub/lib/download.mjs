import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const PKG_ROOT = path.resolve(__dirname, "..");
export const REPO = "CC19990113/flock";

export function readPackageVersion() {
  const pkg = JSON.parse(fs.readFileSync(path.join(PKG_ROOT, "package.json"), "utf8"));
  return String(pkg.version || "").replace(/^v/i, "");
}

export function resolvePlatformTarget(platform = process.platform, arch = process.arch) {
  if (platform === "darwin" && arch === "arm64") {
    return { target: "aarch64-apple-darwin", ext: "tar.gz", binName: "flock" };
  }
  if (platform === "darwin" && arch === "x64") {
    return { target: "x86_64-apple-darwin", ext: "tar.gz", binName: "flock" };
  }
  if (platform === "linux" && arch === "x64") {
    return { target: "x86_64-unknown-linux-gnu", ext: "tar.gz", binName: "flock" };
  }
  if (platform === "linux" && arch === "arm64") {
    return { target: "aarch64-unknown-linux-gnu", ext: "tar.gz", binName: "flock" };
  }
  if (platform === "win32" && arch === "x64") {
    return { target: "x86_64-pc-windows-msvc", ext: "zip", binName: "flock.exe" };
  }
  throw new Error(`Unsupported platform for flock-hub: ${platform}/${arch}`);
}

export function archiveNameFor(version, platform = process.platform, arch = process.arch) {
  const { target, ext } = resolvePlatformTarget(platform, arch);
  const ver = String(version).replace(/^v/i, "");
  return `flock-v${ver}-${target}.${ext}`;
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
  const binName = platform === "win32" ? "flock.exe" : "flock";
  return path.join(PKG_ROOT, "vendor", binName);
}

async function fetchBuffer(url) {
  const resp = await fetch(url, {
    headers: { "User-Agent": "flock-hub-npm-installer" },
    redirect: "follow",
  });
  if (!resp.ok) {
    const err = new Error(`HTTP ${resp.status} fetching ${url}`);
    err.status = resp.status;
    throw err;
  }
  return Buffer.from(await resp.arrayBuffer());
}

async function fetchTextWithFallback(urls) {
  let lastErr;
  for (const u of urls) {
    try {
      const buf = await fetchBuffer(u);
      return buf.toString("utf8");
    } catch (err) {
      lastErr = err;
    }
  }
  throw lastErr || new Error("Failed to fetch checksum file");
}

function extractArchive(archivePath, destDir, binName, ext) {
  if (ext === "tar.gz") {
    const res = spawnSync("tar", ["-xzf", archivePath, "-C", destDir, binName], {
      stdio: "pipe",
    });
    if (res.status !== 0) {
      throw new Error(`tar extraction failed: ${res.stderr?.toString("utf8") || res.status}`);
    }
    return path.join(destDir, binName);
  }
  if (ext === "zip") {
    const ps = `Expand-Archive -LiteralPath $env:FLOCK_ZIP -DestinationPath $env:FLOCK_DEST -Force`;
    const res = spawnSync(
      "powershell.exe",
      ["-NoProfile", "-NonInteractive", "-Command", ps],
      {
        stdio: "pipe",
        env: { ...process.env, FLOCK_ZIP: archivePath, FLOCK_DEST: destDir },
      }
    );
    if (res.status !== 0) {
      throw new Error(`zip extraction failed: ${res.stderr?.toString("utf8") || res.status}`);
    }
    return path.join(destDir, binName);
  }
  throw new Error(`Unsupported archive format: ${ext}`);
}

export async function downloadBinary({
  version = readPackageVersion(),
  platform = process.platform,
  arch = process.arch,
  destPath = getVendorBinaryPath(platform),
  baseUrl = process.env.FLOCK_DOWNLOAD_BASE_URL || "",
} = {}) {
  const { ext, binName } = resolvePlatformTarget(platform, arch);
  const ver = String(version).replace(/^v/i, "");
  const archive = archiveNameFor(ver, platform, arch);

  const candidateBases = baseUrl.trim()
    ? [baseUrl.trim().replace(/\/+$/, "")]
    : [`https://github.com/${REPO}/releases/download/v${ver}`];
  if (!baseUrl.trim() && process.env.FLOCK_ALLOW_LATEST_FALLBACK === "1") {
    candidateBases.push(`https://github.com/${REPO}/releases/latest/download`);
  }

  let archiveBuf = null;
  let usedBase = null;
  let lastErr = null;
  for (const base of candidateBases) {
    try {
      archiveBuf = await fetchBuffer(`${base}/${archive}`);
      usedBase = base;
      break;
    } catch (err) {
      lastErr = err;
    }
  }
  if (!archiveBuf || !usedBase) {
    throw lastErr || new Error(`Failed to download ${archive}`);
  }

  const sumsText = await fetchTextWithFallback([
    `${usedBase}/SHA256SUMS.txt`,
    `${usedBase}/SHA256SUMS-cli.txt`,
  ]);
  const expectedSha = parseSha256ForAsset(sumsText, archive);
  if (!expectedSha) {
    throw new Error(`Missing SHA-256 checksum entry for ${archive}`);
  }
  const actualSha = crypto.createHash("sha256").update(archiveBuf).digest("hex");
  if (actualSha !== expectedSha) {
    throw new Error(`SHA-256 mismatch for ${archive}: expected ${expectedSha}, got ${actualSha}`);
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-hub-"));
  try {
    const archivePath = path.join(tmpDir, archive);
    fs.writeFileSync(archivePath, archiveBuf);
    const extracted = extractArchive(archivePath, tmpDir, binName, ext);
    fs.mkdirSync(path.dirname(destPath), { recursive: true });
    const stageDest = `${destPath}.tmp-${process.pid}`;
    fs.copyFileSync(extracted, stageDest);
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
