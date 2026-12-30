#!/usr/bin/env node
import fs from "node:fs";
import { spawn } from "node:child_process";
import { ensureBinary, getVendorBinaryPath } from "../lib/download.mjs";

async function main() {
  const override = (
    process.env.FLOCK_IROH_GATEWAY_BIN ||
    process.env.FLOCK_IROH_GATEWAY_BINARY_PATH ||
    ""
  ).trim();
  const binPath = override || getVendorBinaryPath();

  if (!override && !fs.existsSync(binPath)) {
    console.error("[flock-iroh-gateway] Downloading standalone flock-iroh-gateway binary...");
    await ensureBinary({ destPath: binPath });
  }

  const child = spawn(binPath, process.argv.slice(2), {
    stdio: "inherit",
    windowsHide: false,
  });

  const forward = (sig) => {
    if (!child.killed) child.kill(sig);
  };
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"];
  for (const sig of signals) process.on(sig, forward);

  child.on("error", (err) => {
    console.error(`[flock-iroh-gateway] Failed to execute ${binPath}: ${err.message}`);
    process.exit(1);
  });

  child.on("exit", (code, signal) => {
    for (const sig of signals) process.off(sig, forward);
    if (signal) {
      process.kill(process.pid, signal);
    } else {
      process.exit(code ?? 1);
    }
  });
}

main().catch((err) => {
  console.error(`[flock-iroh-gateway] ${err?.message || err}`);
  process.exit(1);
});
