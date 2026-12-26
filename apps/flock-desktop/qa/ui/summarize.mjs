import { readFileSync, readdirSync, existsSync } from "node:fs";
import { join } from "node:path";
import { scenarios, tabs } from "../../tests/ui/shared/scenarios.ts";

// Strictly count the root report for each group. Playwright attachments are copies.
const directory = process.argv[2] ?? "qa/ui/output/matrix";
const groups = new Map();
for (const item of readdirSync(directory, { withFileTypes: true })) {
  const path = join(directory, item.name, "findings.json");
  if (!item.isDirectory() || !existsSync(path)) continue;
  const { id, pages } = JSON.parse(readFileSync(path, "utf8"));
  if (groups.has(id)) throw new Error("Duplicate matrix group " + id);
  groups.set(id, pages);
}

const totals = { checked: 0, affected: 0, critical: 0, serious: 0, layout: 0 };
const pages = {};
for (const tab of tabs) {
  const issues = new Map();
  let affected = 0;
  for (const { id } of scenarios) {
    const findings = groups.get(id)?.[tab];
    if (!Array.isArray(findings)) throw new Error("Missing " + id + "/" + tab);
    totals.checked++;
    if (findings.length) affected++;
    for (const finding of findings) {
      if (finding.startsWith("critical:")) totals.critical++;
      else if (finding.startsWith("serious:")) totals.serious++;
      else totals.layout++;
      if (!issues.has(finding)) issues.set(finding, []);
      issues.get(finding).push(id);
    }
  }
  totals.affected += affected;
  pages[tab] = { affected, findings: Object.fromEntries([...issues].sort()) };
}
if (groups.size !== scenarios.length) throw new Error("Unexpected matrix group count");
console.log(JSON.stringify({ totals, pages }, null, 2));
