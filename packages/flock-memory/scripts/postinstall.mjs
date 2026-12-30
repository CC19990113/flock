import fs from "node:fs";
import { ensureBinary, getVendorBinaryPath } from "../lib/download.mjs";

if (
  process.env.FLOCK_MEMORY_SKIP_DOWNLOAD === "1" ||
  process.env.FLOCK_SKIP_DOWNLOAD === "1" ||
  process.env.FLOCK_MEMORY_BINARY_PATH
) {
  process.exit(0);
}

const dest = getVendorBinaryPath();
if (fs.existsSync(dest)) {
  process.exit(0);
}

try {
  await ensureBinary({ destPath: dest });
} catch (err) {
  if (process.env.FLOCK_STRICT_POSTINSTALL === "1") {
    console.error(`[flock-memory] Binary download failed: ${err?.message || err}`);
    process.exit(1);
  }
  console.warn(
    `[flock-memory] Binary download skipped during install (${err?.message || err}). ` +
      `It will retry automatically on first run of \`flock-memory\`.`
  );
}
