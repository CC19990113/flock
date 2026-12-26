import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { resolve } from "node:path";

const repo = resolve(import.meta.dirname, "../../../..");
const runGit = (...args) => execFileSync("git", ["-C", repo, ...args], { encoding: "utf8" }).trim();
const head = runGit("rev-parse", "HEAD");

const gates = [
  {
    name: "G4",
    commit: "d8a3802",
    required: [
      "apps/flock-desktop/src/components/GoalDagMinimap.tsx",
      "apps/flock-desktop/src/components/GoalDagView.tsx",
      "apps/flock-desktop/src/components/GoalDagView.css",
      "apps/flock-desktop/src/goalDag.ts",
      "apps/flock-desktop/tests/goalDag.test.mjs",
    ],
  },
  {
    name: "G5",
    commit: "4775313",
    required: [
      "apps/flock-desktop/src-tauri/src/updater.rs",
      "apps/flock-desktop/src-tauri/tests/windows-updater.ps1",
      "scripts/tests/windows-signing.ps1",
      "scripts/tests/macos-update.sh",
    ],
  },
];

for (const gate of gates) {
  const commitExists = (() => {
    try { runGit("cat-file", "-e", `${gate.commit}^{commit}`); return true; } catch { return false; }
  })();
  const ancestor = commitExists && (() => {
    try { runGit("merge-base", "--is-ancestor", gate.commit, "HEAD"); return true; } catch { return false; }
  })();
  const missing = gate.required.filter(file => !existsSync(resolve(repo, file)));
  const status = ancestor && missing.length === 0 ? "PASS" : "BLOCKED";
  console.log(`${gate.name} ${status} head=${head} reference=${commitExists ? gate.commit : "missing"}`);
  if (missing.length) console.log(`  missing at HEAD: ${missing.join(", ")}`);
  if (!ancestor && commitExists) console.log(`  reference ${gate.commit} is not an ancestor of HEAD`);
}
