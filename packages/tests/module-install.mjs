import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";

export function testModuleInstall(shim, override, download, assetNameFor) {
  test("only explicitly opted-in installs can use latest and its Linux checksums", async (t) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-pin-"));
    const flag = process.env.FLOCK_ALLOW_LATEST_FALLBACK;
    t.after(() => {
      if (flag === undefined) delete process.env.FLOCK_ALLOW_LATEST_FALLBACK;
      else process.env.FLOCK_ALLOW_LATEST_FALLBACK = flag;
      fs.rmSync(dir, { recursive: true, force: true });
    });
    delete process.env.FLOCK_ALLOW_LATEST_FALLBACK;
    const options = {
      version: "0.4.0-beta.7", platform: "linux", arch: "arm64",
      destPath: path.join(dir, "binary"), baseUrl: "",
    };
    const asset = assetNameFor(options.platform, options.arch);
    const payload = "other release";
    const hash = crypto.createHash("sha256").update(payload).digest("hex");
    const urls = [];
    t.mock.method(globalThis, "fetch", async (url) => {
      urls.push(url);
      if (url.endsWith("/latest/download/" + asset)) return new Response(payload);
      if (url.endsWith("/latest/download/SHA256SUMS-linux.txt")) {
        return new Response(`${hash}  ${asset}\n`);
      }
      return new Response(null, { status: 404 });
    });
    await assert.rejects(download(options), /404/);
    assert.ok(urls.length > 0 && urls.every((url) => url.includes("/download/v0.4.0-beta.7/")));
    assert.ok(!fs.existsSync(options.destPath));
    process.env.FLOCK_ALLOW_LATEST_FALLBACK = "1";
    await download(options);
    assert.equal(fs.readFileSync(options.destPath, "utf8"), payload);
  });

  test("only strict postinstall fails when the release cannot be downloaded", (t) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "flock-install-"));
    t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
    const pkg = path.dirname(path.dirname(shim));
    for (const entry of ["lib", "scripts", "package.json"]) {
      fs.cpSync(path.join(pkg, entry), path.join(dir, entry), { recursive: true });
    }
    for (const strict of ["0", "1"]) {
      const result = spawnSync(process.execPath, [
        "--input-type=module", "-e",
        'globalThis.fetch = async () => new Response(null, { status: 404 }); await import("./scripts/postinstall.mjs");',
      ], { cwd: dir, env: { FLOCK_STRICT_POSTINSTALL: strict }, encoding: "utf8" });
      assert.equal(result.status, Number(strict), result.stderr);
      assert.match(result.stderr, strict === "1" ? /download failed/ : /retry automatically/);
    }
  });

  test("child termination signal is preserved", { skip: process.platform === "win32" }, () => {
    const result = spawnSync(process.execPath, [shim, "-e", 'process.kill(process.pid, "SIGTERM")'], {
      env: { [override]: process.execPath }, timeout: 60000,
    });
    assert.equal(result.error, undefined);
    assert.equal(result.signal, "SIGTERM");
    assert.equal(result.status, null);
  });
}
