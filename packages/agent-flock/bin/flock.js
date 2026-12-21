#!/usr/bin/env node
import fs from "node:fs";
import { spawn } from "node:child_process";
import { ensureBinary, getVendorBinaryPath } from "../lib/download.mjs";

async function main() {
  const override = process.env.FLOCK_BINARY_PATH?.trim();
  const binPath = override || getVendorBinaryPath();

  if (!override && !fs.existsSync(binPath)) {
    console.error("[agent-flock] Downloading standalone Flock CLI binary...");
    await ensureBinary({ destPath: binPath });
  }

  const child = spawn(binPath, process.argv.slice(2), {
    stdio: "inherit",
    windowsHide: false,
  });

  for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"]) {
    process.on(sig, () => {
      if (!child.killed) child.kill(sig);
    });
  }

  child.on("error", (err) => {
    console.error(`[agent-flock] Failed to execute ${binPath}: ${err.message}`);
    process.exit(1);
  });

  child.on("exit", (code, signal) => {
    if (signal) {
      process.kill(process.pid, signal);
    } else {
      process.exit(code ?? 1);
    }
  });
}

main().catch((err) => {
  console.error(`[agent-flock] ${err?.message || err}`);
  process.exit(1);
});
