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
  downloadBinary,
  parseSha256ForAsset,
  rawBinaryNameFor,
  resolvePlatformTarget,
} from "../lib/download.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BIN_SHIM = path.resolve(__dirname, "../bin/flock-memory.js");

testModuleInstall(BIN_SHIM, "FLOCK_MEMORY_BINARY_PATH", downloadBinary, rawBinaryNameFor);

test("resolvePlatformTarget and asset naming cover all 5 release targets", () => {
  assert.equal(resolvePlatformTarget("darwin", "arm64").target, "aarch64-apple-darwin");
  assert.equal(resolvePlatformTarget("darwin", "x64").target, "x86_64-apple-darwin");
  assert.equal(resolvePlatformTarget("linux", "x64").target, "x86_64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("linux", "arm64").target, "aarch64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("win32", "x64").target, "x86_64-pc-windows-msvc");
  assert.equal(rawBinaryNameFor("darwin", "arm64"), "flock-memory-aarch64-apple-darwin");
  assert.equal(rawBinaryNameFor("win32", "x64"), "flock-memory-x86_64-pc-windows-msvc.exe");
  assert.equal(
    archiveNameFor("v0.4.0-beta.7", "linux", "x64"),
    "flock-memory-v0.4.0-beta.7-x86_64-unknown-linux-gnu.tar.gz"
  );
  assert.equal(
    archiveNameFor("0.4.0-beta.7", "win32", "x64"),
    "flock-memory-v0.4.0-beta.7-x86_64-pc-windows-msvc.zip"
  );
  assert.throws(() => resolvePlatformTarget("freebsd", "x64"));
});

test("parseSha256ForAsset parses standard and binary-mode checksum lines", () => {
  const hashA = "a".repeat(64);
  const hashB = "b".repeat(64);
  const sums = [
    "# comment",
    `${hashA}  flock-memory-aarch64-apple-darwin`,
    `${hashB} *./flock-memory-v0.4.0-beta.7-x86_64-unknown-linux-gnu.tar.gz`,
  ].join("\n");
  assert.equal(parseSha256ForAsset(sums, "flock-memory-aarch64-apple-darwin"), hashA);
  assert.equal(
    parseSha256ForAsset(sums, "flock-memory-v0.4.0-beta.7-x86_64-unknown-linux-gnu.tar.gz"),
    hashB
  );
  assert.equal(parseSha256ForAsset(sums, "missing.tar.gz"), null);
});

test("downloadBinary verifies SHA-256 for raw binary asset and rejects tampering", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-memory-raw-test-"));
  const fakeBytes = Buffer.from('console.log("flock-memory-mock-" + process.argv[2]); process.exitCode = 7;\n');
  const rawName = rawBinaryNameFor("darwin", "arm64");
  const realHash = crypto.createHash("sha256").update(fakeBytes).digest("hex");

  let serveTampered = false;
  const server = http.createServer((req, res) => {
    if (req.url === `/${rawName}`) {
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(fakeBytes);
      return;
    }
    if (req.url === "/SHA256SUMS.txt") {
      const hash = serveTampered ? "0".repeat(64) : realHash;
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${hash}  ${rawName}\n`);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  const destBin = path.join(tmpDir, "out", "flock-memory.cjs");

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

    // Use the host Node executable to run the downloaded fixture on Windows and Unix.
    if (process.platform !== "win32") fs.accessSync(installed, fs.constants.X_OK);
    const runRes = spawnSync(process.execPath, [BIN_SHIM, installed, "ok"], {
      env: { ...process.env, FLOCK_MEMORY_BINARY_PATH: process.execPath },
      encoding: "utf8",
    });
    assert.equal(runRes.status, 7, runRes.stderr);
    assert.equal(runRes.stdout.trim(), "flock-memory-mock-ok");

    serveTampered = true;
    await assert.rejects(
      () =>
        downloadBinary({
          version: "0.4.0-beta.7",
          platform: "darwin",
          arch: "arm64",
          destPath: path.join(tmpDir, "out2", "flock-memory"),
          baseUrl,
        }),
      /SHA-256 mismatch/
    );
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("downloadBinary falls back to tar.gz archive asset and verifies SHA-256", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-memory-tar-test-"));
  const fakeScript = path.join(tmpDir, "flock-memory");
  fs.writeFileSync(fakeScript, "#!/bin/sh\necho flock-memory-tar-$1\nexit 0\n");
  fs.chmodSync(fakeScript, 0o755);

  const archive = archiveNameFor("0.4.0-beta.7", "linux", "x64");
  const archivePath = path.join(tmpDir, archive);
  const tarRes = spawnSync("tar", ["-C", tmpDir, "-czf", archivePath, "flock-memory"]);
  assert.equal(tarRes.status, 0);
  const archiveBytes = fs.readFileSync(archivePath);
  const realHash = crypto.createHash("sha256").update(archiveBytes).digest("hex");

  const server = http.createServer((req, res) => {
    if (req.url === `/${archive}`) {
      res.writeHead(200, { "Content-Type": "application/gzip" });
      res.end(archiveBytes);
      return;
    }
    if (req.url === "/SHA256SUMS-memory.txt") {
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
  const destBin = path.join(tmpDir, "out", "flock-memory");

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
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("preserves checksum failures when later candidates return 404", async (t) => {
  let requests = 0;
  let failure;
  t.mock.method(globalThis, "fetch", async () => {
    requests += 1;
    if (requests === 1) return new Response("sample");
    if (requests === 2) {
      if (failure instanceof Error) throw failure;
      return new Response(null, { status: failure });
    }
    return new Response(null, { status: 404 });
  });
  const options = { baseUrl: "https://example.invalid/files", platform: "linux", arch: "x64" };
  failure = 500;
  await assert.rejects(downloadBinary(options), { status: 500 });
  requests = 0;
  failure = new Error("offline");
  await assert.rejects(downloadBinary(options), (err) => err === failure);
});
