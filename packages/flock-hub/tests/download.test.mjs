import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  archiveNameFor,
  downloadBinary,
  parseSha256ForAsset,
  resolvePlatformTarget,
} from "../lib/download.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BIN_SHIM = path.resolve(__dirname, "../bin/flock.js");

test("resolvePlatformTarget and archiveNameFor cover all 5 release targets", () => {
  assert.equal(resolvePlatformTarget("darwin", "arm64").target, "aarch64-apple-darwin");
  assert.equal(resolvePlatformTarget("darwin", "x64").target, "x86_64-apple-darwin");
  assert.equal(resolvePlatformTarget("linux", "x64").target, "x86_64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("linux", "arm64").target, "aarch64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("win32", "x64").target, "x86_64-pc-windows-msvc");
  assert.equal(archiveNameFor("v0.3.1", "linux", "x64"), "flock-v0.3.1-x86_64-unknown-linux-gnu.tar.gz");
  assert.equal(archiveNameFor("0.3.1", "win32", "x64"), "flock-v0.3.1-x86_64-pc-windows-msvc.zip");
  assert.throws(() => resolvePlatformTarget("freebsd", "x64"));
});

test("parseSha256ForAsset parses standard and binary-mode checksum lines", () => {
  const hashA = "a".repeat(64);
  const hashB = "b".repeat(64);
  const sums = [
    "# comment",
    `${hashA}  flock-v0.3.1-aarch64-apple-darwin.tar.gz`,
    `${hashB} *./flock-v0.3.1-x86_64-unknown-linux-gnu.tar.gz`,
  ].join("\n");
  assert.equal(parseSha256ForAsset(sums, "flock-v0.3.1-aarch64-apple-darwin.tar.gz"), hashA);
  assert.equal(parseSha256ForAsset(sums, "flock-v0.3.1-x86_64-unknown-linux-gnu.tar.gz"), hashB);
  assert.equal(parseSha256ForAsset(sums, "missing.tar.gz"), null);
});

test("downloadBinary verifies SHA-256, extracts binary, and rejects tampering", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-hub-test-"));
  const fakeScript = path.join(tmpDir, "flock");
  fs.writeFileSync(fakeScript, "#!/bin/sh\necho flock-mock-$1\nexit 0\n");
  fs.chmodSync(fakeScript, 0o755);

  const archive = archiveNameFor("0.3.1", "linux", "x64");
  const archivePath = path.join(tmpDir, archive);
  const tarRes = spawnSync("tar", ["-C", tmpDir, "-czf", archivePath, "flock"]);
  assert.equal(tarRes.status, 0);
  const archiveBytes = fs.readFileSync(archivePath);
  const realHash = crypto.createHash("sha256").update(archiveBytes).digest("hex");

  let serveTampered = false;
  const server = http.createServer((req, res) => {
    if (req.url === `/${archive}`) {
      res.writeHead(200, { "Content-Type": "application/gzip" });
      res.end(archiveBytes);
      return;
    }
    if (req.url === "/SHA256SUMS.txt") {
      const hash = serveTampered ? "0".repeat(64) : realHash;
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${hash}  ${archive}\n`);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  const destBin = path.join(tmpDir, "out", "flock");

  try {
    const installed = await downloadBinary({
      version: "0.3.1",
      platform: "linux",
      arch: "x64",
      destPath: destBin,
      baseUrl,
    });
    assert.equal(installed, destBin);
    assert.ok(fs.existsSync(destBin));

    // Verify bin/flock.js forwards stdout and exit code faithfully via FLOCK_BINARY_PATH.
    const runRes = spawnSync(process.execPath, [BIN_SHIM, "ok"], {
      env: { ...process.env, FLOCK_BINARY_PATH: destBin },
      encoding: "utf8",
    });
    assert.equal(runRes.status, 0);
    assert.equal(runRes.stdout.trim(), "flock-mock-ok");

    // Verify tampered SHA-256 is rejected.
    serveTampered = true;
    await assert.rejects(
      () =>
        downloadBinary({
          version: "0.3.1",
          platform: "linux",
          arch: "x64",
          destPath: path.join(tmpDir, "out2", "flock"),
          baseUrl,
        }),
      /SHA-256 mismatch/
    );
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("keeps pinned downloads on the requested release unless fallback is enabled", async (t) => {
  const previous = process.env.FLOCK_ALLOW_LATEST_FALLBACK;
  t.after(() => {
    if (previous === undefined) delete process.env.FLOCK_ALLOW_LATEST_FALLBACK;
    else process.env.FLOCK_ALLOW_LATEST_FALLBACK = previous;
  });

  const paths = [];
  t.mock.method(globalThis, "fetch", async (url) => {
    paths.push(new URL(url).pathname);
    return new Response(null, { status: 404 });
  });
  const options = { version: "1.2.3", platform: "linux", arch: "x64", baseUrl: "" };
  delete process.env.FLOCK_ALLOW_LATEST_FALLBACK;
  await assert.rejects(downloadBinary(options), { status: 404 });
  assert.equal(paths.length, 1);
  assert.match(paths[0], /\/download\/v1\.2\.3\//);

  process.env.FLOCK_ALLOW_LATEST_FALLBACK = "1";
  paths.length = 0;
  await assert.rejects(downloadBinary(options), { status: 404 });
  assert.equal(paths.length, 2);
  assert.match(paths[1], /\/latest\/download\//);

  paths.length = 0;
  await assert.rejects(downloadBinary({ ...options, baseUrl: "https://example.invalid/mirror" }), { status: 404 });
  assert.equal(paths.length, 1);
  assert.match(paths[0], /^\/mirror\//);
});
