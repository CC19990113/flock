import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { testModuleInstall } from "../../tests/module-install.mjs";
import { fileURLToPath } from "node:url";
import {
  archiveNameFor,
  assetNameFor,
  downloadBinary,
  parseSha256ForAsset,
  resolvePlatformTarget,
} from "../lib/download.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BIN_SHIM = path.resolve(__dirname, "../bin/wt.js");

testModuleInstall(BIN_SHIM, "FLOCK_WORKTREE_BINARY_PATH", downloadBinary, assetNameFor);

test("resolvePlatformTarget, assetNameFor, and archiveNameFor cover all 5 targets", () => {
  assert.equal(resolvePlatformTarget("darwin", "arm64").target, "aarch64-apple-darwin");
  assert.equal(resolvePlatformTarget("darwin", "x64").target, "x86_64-apple-darwin");
  assert.equal(resolvePlatformTarget("linux", "x64").target, "x86_64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("linux", "arm64").target, "aarch64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("win32", "x64").target, "x86_64-pc-windows-msvc");
  assert.equal(assetNameFor("darwin", "arm64"), "flock-worktree-aarch64-apple-darwin");
  assert.equal(assetNameFor("win32", "x64"), "flock-worktree-x86_64-pc-windows-msvc.exe");
  assert.equal(
    archiveNameFor("0.4.0-beta.7", "linux", "x64"),
    "flock-worktree-v0.4.0-beta.7-x86_64-unknown-linux-gnu.tar.gz"
  );
  assert.throws(() => resolvePlatformTarget("freebsd", "x64"));
});

test("parseSha256ForAsset parses standard and binary-mode checksum lines", () => {
  const hashA = "a".repeat(64);
  const hashB = "b".repeat(64);
  const sums = [
    "# comment",
    `${hashA}  flock-worktree-aarch64-apple-darwin`,
    `${hashB} *./flock-worktree-x86_64-unknown-linux-gnu`,
  ].join("\n");
  assert.equal(parseSha256ForAsset(sums, "flock-worktree-aarch64-apple-darwin"), hashA);
  assert.equal(parseSha256ForAsset(sums, "flock-worktree-x86_64-unknown-linux-gnu"), hashB);
  assert.equal(parseSha256ForAsset(sums, "missing"), null);
});

test("downloadBinary verifies raw binary with SHA256SUMS.txt, runs shim, and rejects tampering", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-wt-test-"));
  const rawAsset = assetNameFor("linux", "x64");
  const scriptBytes = Buffer.from("#!/bin/sh\necho flock-wt-mock-$1\nexit 0\n");
  const realHash = crypto.createHash("sha256").update(scriptBytes).digest("hex");

  let mode = "ok";
  const server = http.createServer((req, res) => {
    if (req.url === `/${rawAsset}`) {
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(scriptBytes);
      return;
    }
    if (req.url === "/SHA256SUMS.txt") {
      if (mode === "missing") {
        res.writeHead(404);
        res.end();
        return;
      }
      const hash = mode === "tampered" ? "0".repeat(64) : realHash;
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${hash}  ${rawAsset}\n`);
      return;
    }
    if (req.url === "/SHA256SUMS-macos.txt" && mode === "platform-fallback") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${realHash}  ${rawAsset}\n`);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  const destBin = path.join(tmpDir, "out", "flock-worktree");

  try {
    const installed = await downloadBinary({
      version: "0.4.0-beta.7",
      platform: "linux",
      arch: "x64",
      destPath: destBin,
      baseUrl,
    });
    assert.equal(installed, destBin);
    assert.ok(fs.existsSync(destBin));

    const runRes = spawnSync(process.execPath, [BIN_SHIM, "ok"], {
      env: { ...process.env, FLOCK_WORKTREE_BINARY_PATH: destBin },
      encoding: "utf8",
    });
    assert.equal(runRes.status, 0);
    assert.equal(runRes.stdout.trim(), "flock-wt-mock-ok");

    mode = "tampered";
    await assert.rejects(
      () =>
        downloadBinary({
          version: "0.4.0-beta.7",
          platform: "linux",
          arch: "x64",
          destPath: path.join(tmpDir, "out2", "flock-worktree"),
          baseUrl,
        }),
      /SHA-256 mismatch/
    );

    mode = "missing";
    await assert.rejects(
      () =>
        downloadBinary({
          version: "0.4.0-beta.7",
          platform: "linux",
          arch: "x64",
          destPath: path.join(tmpDir, "out3", "flock-worktree"),
          baseUrl,
        }),
      /HTTP 404|Missing SHA-256/
    );
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("downloadBinary supports tar.gz archive fallback and platform SHA256SUMS-macos.txt", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-wt-arc-test-"));
  const fakeBin = path.join(tmpDir, "flock-worktree");
  fs.writeFileSync(fakeBin, "#!/bin/sh\necho arc-ok\n");
  fs.chmodSync(fakeBin, 0o755);

  const archive = archiveNameFor("0.4.0-beta.7", "darwin", "arm64");
  const archivePath = path.join(tmpDir, archive);
  const tarRes = spawnSync("tar", ["-C", tmpDir, "-czf", archivePath, "flock-worktree"]);
  assert.equal(tarRes.status, 0);
  const archiveBytes = fs.readFileSync(archivePath);
  const realHash = crypto.createHash("sha256").update(archiveBytes).digest("hex");

  const server = http.createServer((req, res) => {
    if (req.url === `/${archive}`) {
      res.writeHead(200, { "Content-Type": "application/gzip" });
      res.end(archiveBytes);
      return;
    }
    if (req.url === "/SHA256SUMS-macos.txt") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${realHash}  ${archive}\n`);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  const destBin = path.join(tmpDir, "out", "flock-worktree");

  try {
    const installed = await downloadBinary({
      version: "0.4.0-beta.7",
      platform: "darwin",
      arch: "arm64",
      destPath: destBin,
      baseUrl,
    });
    assert.equal(installed, destBin);
    assert.ok(fs.existsSync(destBin));
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
