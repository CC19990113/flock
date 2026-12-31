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
    return { target: "aarch64-apple-darwin", ext: "tar.gz", binName: "flock-memory", binExt: "" };
  }
  if (platform === "darwin" && arch === "x64") {
    return { target: "x86_64-apple-darwin", ext: "tar.gz", binName: "flock-memory", binExt: "" };
  }
  if (platform === "linux" && arch === "x64") {
    return { target: "x86_64-unknown-linux-gnu", ext: "tar.gz", binName: "flock-memory", binExt: "" };
  }
  if (platform === "linux" && arch === "arm64") {
    return { target: "aarch64-unknown-linux-gnu", ext: "tar.gz", binName: "flock-memory", binExt: "" };
  }
  if (platform === "win32" && arch === "x64") {
    return { target: "x86_64-pc-windows-msvc", ext: "zip", binName: "flock-memory.exe", binExt: ".exe" };
  }
  throw new Error(`Unsupported platform for @flock-hub/memory: ${platform}/${arch}`);
}

export function archiveNameFor(version, platform = process.platform, arch = process.arch) {
  const { target, ext } = resolvePlatformTarget(platform, arch);
  const ver = String(version).replace(/^v/i, "");
  return `flock-memory-v${ver}-${target}.${ext}`;
}

export function rawBinaryNameFor(platform = process.platform, arch = process.arch) {
  const { target, binExt } = resolvePlatformTarget(platform, arch);
  return `flock-memory-${target}${binExt}`;
}

export function candidateAssetNames(version, platform = process.platform, arch = process.arch) {
  return [
    { name: rawBinaryNameFor(platform, arch), isArchive: false },
    { name: archiveNameFor(version, platform, arch), isArchive: true },
  ];
}

export function checksumFilesForPlatform(platform = process.platform) {
  const files = ["SHA256SUMS.txt", "SHA256SUMS-memory.txt"];
  if (platform === "linux") files.push("SHA256SUMS-linux.txt");
  if (platform === "darwin") files.push("SHA256SUMS-macos.txt");
  if (platform === "win32") files.push("SHA256SUMS-windows.txt");
  return files;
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
  const binName = platform === "win32" ? "flock-memory.exe" : "flock-memory";
  return path.join(PKG_ROOT, "vendor", binName);
}

async function fetchBuffer(url) {
  const resp = await fetch(url, {
    headers: { "User-Agent": "flock-memory-npm-installer" },
    redirect: "follow",
  });
  if (!resp.ok) {
    const err = new Error(`HTTP ${resp.status} fetching ${url}`);
    err.status = resp.status;
    throw err;
  }
  return Buffer.from(await resp.arrayBuffer());
}

async function fetchExpectedSha(baseUrl, assetName, platform) {
  let firstFailure = null;
  for (const sumFile of checksumFilesForPlatform(platform)) {
    try {
      const buf = await fetchBuffer(`${baseUrl}/${sumFile}`);
      const expected = parseSha256ForAsset(buf.toString("utf8"), assetName);
      if (expected) return expected;
    } catch (err) {
      if (err.status !== 404) firstFailure ??= err;
    }
  }
  if (firstFailure) {
    throw firstFailure;
  }
  return null;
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
  baseUrl = process.env.FLOCK_MEMORY_DOWNLOAD_BASE_URL || process.env.FLOCK_DOWNLOAD_BASE_URL || "",
} = {}) {
  const { ext, binName } = resolvePlatformTarget(platform, arch);
  const ver = String(version).replace(/^v/i, "");
  const assets = candidateAssetNames(ver, platform, arch);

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
  let usedAsset = null;
  let lastErr = null;
  outer: for (const base of candidateBases) {
    for (const asset of assets) {
      try {
        assetBuf = await fetchBuffer(`${base}/${asset.name}`);
        usedBase = base;
        usedAsset = asset;
        break outer;
      } catch (err) {
        lastErr = err;
      }
    }
  }
  if (!assetBuf || !usedBase || !usedAsset) {
    throw lastErr || new Error(`Failed to download ${assets[0].name}`);
  }

  const expectedSha = await fetchExpectedSha(usedBase, usedAsset.name, platform);
  if (!expectedSha) {
    throw new Error(`Missing SHA-256 checksum entry for ${usedAsset.name}`);
  }
  const actualSha = crypto.createHash("sha256").update(assetBuf).digest("hex");
  if (actualSha !== expectedSha) {
    throw new Error(`SHA-256 mismatch for ${usedAsset.name}: expected ${expectedSha}, got ${actualSha}`);
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-memory-"));
  try {
    let sourceBin;
    if (usedAsset.isArchive) {
      const archivePath = path.join(tmpDir, usedAsset.name);
      fs.writeFileSync(archivePath, assetBuf);
      sourceBin = extractArchive(archivePath, tmpDir, binName, ext);
    } else {
      sourceBin = path.join(tmpDir, binName);
      fs.writeFileSync(sourceBin, assetBuf);
    }
    fs.mkdirSync(path.dirname(destPath), { recursive: true });
    const stageDest = `${destPath}.tmp-${process.pid}`;
    fs.copyFileSync(sourceBin, stageDest);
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
