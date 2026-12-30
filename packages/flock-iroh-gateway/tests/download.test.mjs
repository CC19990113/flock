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
  assetNameFor,
  downloadBinary,
  parseSha256ForAsset,
  resolvePlatformTarget,
} from "../lib/download.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BIN_SHIM = path.resolve(__dirname, "../bin/flock-iroh-gateway.js");

testModuleInstall(BIN_SHIM, "FLOCK_IROH_GATEWAY_BINARY_PATH", downloadBinary, assetNameFor);

test("resolvePlatformTarget and assetNameFor cover all 5 release targets", () => {
  assert.equal(resolvePlatformTarget("darwin", "arm64").target, "aarch64-apple-darwin");
  assert.equal(resolvePlatformTarget("darwin", "x64").target, "x86_64-apple-darwin");
  assert.equal(resolvePlatformTarget("linux", "x64").target, "x86_64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("linux", "arm64").target, "aarch64-unknown-linux-gnu");
  assert.equal(resolvePlatformTarget("win32", "x64").target, "x86_64-pc-windows-msvc");
  assert.equal(assetNameFor("darwin", "arm64"), "flock-iroh-gateway-aarch64-apple-darwin");
  assert.equal(assetNameFor("win32", "x64"), "flock-iroh-gateway-x86_64-pc-windows-msvc.exe");
  assert.throws(() => resolvePlatformTarget("freebsd", "x64"));
});

test("parseSha256ForAsset parses standard and binary-mode checksum lines", () => {
  const hashA = "a".repeat(64);
  const hashB = "b".repeat(64);
  const sums = [
    "# comment",
    `${hashA}  flock-iroh-gateway-aarch64-apple-darwin`,
    `${hashB} *./flock-iroh-gateway-x86_64-pc-windows-msvc.exe`,
  ].join("\n");
  assert.equal(parseSha256ForAsset(sums, "flock-iroh-gateway-aarch64-apple-darwin"), hashA);
  assert.equal(parseSha256ForAsset(sums, "flock-iroh-gateway-x86_64-pc-windows-msvc.exe"), hashB);
  assert.equal(parseSha256ForAsset(sums, "missing"), null);
});

test("downloadBinary verifies SHA-256 via SHA256SUMS.txt, runs shim, and rejects tampering", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-iroh-test-"));
  const asset = assetNameFor("linux", "x64");
  const scriptBytes = Buffer.from("#!/bin/sh\necho flock-iroh-mock-$1\nexit 0\n");
  const realHash = crypto.createHash("sha256").update(scriptBytes).digest("hex");

  let tampered = false;
  const server = http.createServer((req, res) => {
    if (req.url === `/${asset}`) {
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(scriptBytes);
      return;
    }
    if (req.url === "/SHA256SUMS.txt") {
      const hash = tampered ? "0".repeat(64) : realHash;
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${hash}  ${asset}\n`);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  const destBin = path.join(tmpDir, "out", "flock-iroh-gateway");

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
      env: { ...process.env, FLOCK_IROH_GATEWAY_BIN: destBin },
      encoding: "utf8",
    });
    assert.equal(runRes.status, 0);
    assert.equal(runRes.stdout.trim(), "flock-iroh-mock-ok");

    tampered = true;
    await assert.rejects(
      () =>
        downloadBinary({
          version: "0.4.0-beta.7",
          platform: "linux",
          arch: "x64",
          destPath: path.join(tmpDir, "out2", "flock-iroh-gateway"),
          baseUrl,
        }),
      /SHA-256 mismatch/
    );
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("downloadBinary falls back to SHA256SUMS-macos.txt and SHA256SUMS-windows.txt", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-iroh-sums-test-"));
  const macAsset = assetNameFor("darwin", "arm64");
  const winAsset = assetNameFor("win32", "x64");
  const macBytes = Buffer.from("mac-binary-fixture");
  const winBytes = Buffer.from("win-binary-fixture");
  const macHash = crypto.createHash("sha256").update(macBytes).digest("hex");
  const winHash = crypto.createHash("sha256").update(winBytes).digest("hex");

  const server = http.createServer((req, res) => {
    if (req.url === `/${macAsset}`) {
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(macBytes);
      return;
    }
    if (req.url === `/${winAsset}`) {
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(winBytes);
      return;
    }
    if (req.url === "/SHA256SUMS-macos.txt") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${macHash}  ${macAsset}\n`);
      return;
    }
    if (req.url === "/SHA256SUMS-windows.txt") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${winHash}  ${winAsset}\n`);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;

  try {
    const macDest = path.join(tmpDir, "mac", "flock-iroh-gateway");
    await downloadBinary({
      version: "0.4.0-beta.7",
      platform: "darwin",
      arch: "arm64",
      destPath: macDest,
      baseUrl,
    });
    assert.deepEqual(fs.readFileSync(macDest), macBytes);

    const winDest = path.join(tmpDir, "win", "flock-iroh-gateway.exe");
    await downloadBinary({
      version: "0.4.0-beta.7",
      platform: "win32",
      arch: "x64",
      destPath: winDest,
      baseUrl,
    });
    assert.deepEqual(fs.readFileSync(winDest), winBytes);
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
