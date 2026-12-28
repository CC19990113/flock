import { expect, it } from "vitest";
import type { HarnessDetection } from "../../types";
import { integrationRequests, parseHarnessDetails, unchangedTarget } from "./integration";

const dsh: HarnessDetection = {
  id: "dsh_desktop", name: "DSH", applied: false, installed: true, running: false, phase2: false,
  details: "profile_dir=/a,b (exists=true), symlink_ok=true (pkg=true, host_js=true), cordis_patch_fenced=false, app_bundle=true",
};

it("allows a single DSH cleanup preview without expanding batch rollback", () => {
  const action = "rollbackHarness";
  expect(integrationRequests({ action, id: dsh.id }, [dsh])).toEqual([{ action, target: dsh.id }]);
  expect(integrationRequests({ action }, [dsh])).toEqual([]);
  expect(integrationRequests({ action, id: dsh.id }, [{ ...dsh, details: "" }])).toEqual([]);
});

it("rejects aggregate, alias, placeholder and unknown writes, including after a snapshot changes", () => {
  const list = ["all", "dsh", "future", "chatgpt-copy"].map(id => ({ ...dsh, id }));
  list.push({ ...dsh, phase2: true });
  expect(integrationRequests({ action: "applyHarness" }, list)).toEqual([]);
  expect(unchangedTarget(dsh.id, [dsh], [{ ...dsh, running: true }])).toBe(true);
  for (const change of [{ phase2: true }, { applied: true }, { installed: false }, { details: "/elsewhere" }]) {
    expect(unchangedTarget(dsh.id, [dsh], [{ ...dsh, ...change }])).toBe(false);
  }
  expect(unchangedTarget(dsh.id, [dsh], [])).toBe(false);
});

it("preserves commas in paths and separates named properties", () => {
  const rows = parseHarnessDetails("config=/a,b, c/file, bin=/a,b/tool, active=true",
    { path: "path", binary: "bin", status: "status" });
  expect(rows.map(row => row.value)).toEqual(["/a,b, c/file", "/a,b/tool", "active=true"]);
});

it("only applies new installed targets when requested", () => {
  const changed = { ...dsh, applied: true, id: "chatgpt" };
  const requests = integrationRequests({ action: "applyHarness", onlyNew: true }, [dsh, changed]);
  expect(requests.map(row => row.target)).toEqual([dsh.id]);
});
