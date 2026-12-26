import type { Page } from "@playwright/test";
import { getMessages } from "../../../src/i18n";
import { harness, peer } from "../../../tests/ui/shared/data";
import { expect, test, type Desktop } from "../../shared/desktop";
import { settle, visit } from "../../shared/navigation";

const operations = process.env.VITE_FLOCK_UI_OPERATIONS === "1";
const t = getMessages("en").harnesses;
const getList = "GET /api/v1/harnesses";
type Payload = { target: string; dry_run: boolean };

async function openSingle(desktop: Desktop, page: Page) {
  await desktop.open();
  await visit(page, "harnesses");
  if (operations) await page.locator('[data-asset-key="harness:chatgpt"]').click();
}

async function doubleSubmit(page: Page, name: string) {
  await page.getByRole("dialog").getByRole("button", { name, exact: true }).evaluate(button => {
    (button as HTMLButtonElement).click();
    (button as HTMLButtonElement).click();
  });
}

for (const action of ["apply", "rollback"] as const) {
  const applying = action === "apply";
  const endpoint = "POST /api/v1/harnesses/" + action;
  const confirm = applying ? t.confirmApply : t.confirmRollback;

  test(`H1 single ${action} requires review, cancels without writing, submits only once`, async ({ desktop, page }) => {
    const calls: Payload[] = [];
    desktop.http.set(getList, () => ({ json: [{ ...harness, applied: !applying }] }));
    desktop.http.set(endpoint, (_, body) => {
      const params: Payload = JSON.parse(body!);
      calls.push(params);
      return { json: { ...params, changed: true, diff_preview: "diff:chatgpt", needs_restart: false,
        message: params.dry_run ? "review only" : "write complete" } };
    });
    await openSingle(desktop, page);
    const trigger = page.getByRole("button", { name: t[action], exact: true });
    const dialog = page.getByRole("dialog");
    await trigger.click();
    await expect(dialog).toContainText("diff:chatgpt");
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(trigger).toBeFocused();
    const preview = { target: harness.id, dry_run: true };
    expect(calls).toEqual([preview]);
    await trigger.click();
    await doubleSubmit(page, confirm);
    await expect(dialog).toContainText("write complete");
    expect(calls).toEqual([preview, preview, { ...preview, dry_run: false }]);
  });

  test(`H1 batch ${action} keeps each target and failure separate`, async ({ desktop, page }) => {
    const calls: Payload[] = [];
    const inputs = ["chatgpt", "claude", "grok"].map(id => ({ ...harness, id, name: id, applied: !applying }));
    desktop.http.set(getList, () => ({ json: [...inputs, { ...harness, id: "external:claude", applied: !applying }] }));
    desktop.http.set(endpoint, (_, body) => {
      const params: Payload = JSON.parse(body!);
      calls.push(params);
      if (!params.dry_run && params.target === "claude") return { status: 500, json: { error: "blocked fixture" } };
      return { json: { ...params, changed: params.target !== "grok", needs_restart: false,
        diff_preview: "diff:" + params.target, message: params.dry_run ? "preview" : "saved:" + params.target } };
    });
    await desktop.open();
    await visit(page, "harnesses");
    await page.getByRole("button", { name: applying ? t.applyAll : t.rollbackAll, exact: true }).click();
    const dialog = page.getByRole("dialog");
    for (const input of inputs) await expect(dialog).toContainText("diff:" + input.id);
    const previews = inputs.map(({ id }) => ({ target: id, dry_run: true }));
    expect(calls).toEqual(previews);
    await doubleSubmit(page, confirm);
    await expect(dialog).toContainText("Some operations failed");
    await expect(dialog).toContainText("saved:chatgpt");
    await expect(dialog.getByRole("listitem").filter({ hasText: "claude" })).toContainText("blocked fixture");
    expect(calls).toEqual([...previews, { target: "chatgpt", dry_run: false }, { target: "claude", dry_run: false }]);
  });
}

test("H1 late diff cannot replace a newer review after cancellation", async ({ desktop, page }) => {
  const calls: Payload[] = [];
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  desktop.http.set("POST /api/v1/harnesses/apply", async (_, body) => {
    const params: Payload = JSON.parse(body!);
    calls.push(params);
    const first = calls.length === 1;
    if (first) await pending;
    return { json: { ...params, changed: true, needs_restart: false, message: "preview",
      diff_preview: first ? "stale diff" : "current diff" } };
  });
  await openSingle(desktop, page);
  const trigger = page.getByRole("button", { name: t.viewConfig, exact: true });
  const dialog = page.getByRole("dialog");
  await trigger.click();
  await expect.poll(() => calls.length).toBe(1);
  await dialog.getByRole("button", { name: t.cancel }).click();
  await trigger.click();
  await expect(dialog).toContainText("current diff");
  const late = page.waitForResponse(r => r.url().endsWith("/harnesses/apply"));
  release();
  await (await late).finished();
  await settle(page);
  await expect(dialog).toContainText("current diff");
  await expect(dialog).not.toContainText("stale diff");
  expect(calls.every(c => c.dry_run)).toBe(true);
});

test("H1 auto-approval cancels, invalidates after a peer edit, then saves the reviewed profile once", async ({ desktop, page }) => {
  const saved: unknown[] = [];
  desktop.http.set("PUT /api/v1/peers/observer", (_, body) => {
    const profile = JSON.parse(body!);
    saved.push(profile);
    return { json: profile };
  });
  await openSingle(desktop, page);
  const toggle = page.getByRole("switch", { name: t.skipPermissionsLabel });
  const dialog = page.getByRole("dialog");
  await toggle.click();
  await expect(dialog).toContainText("observer");
  await expect(dialog.getByRole("alert")).toContainText("File changes");
  await page.keyboard.press("Escape");
  await expect(toggle).toBeFocused();
  await expect(toggle).not.toBeChecked();
  await toggle.click();
  await expect(dialog).toContainText("observer");
  const permissions = { ...peer.permissions, allow_new_session: false };
  desktop.send({ type: "peer_updated", payload: { ...peer, permissions } });
  await expect(dialog).toHaveCount(0);
  expect(saved).toHaveLength(0);
  await toggle.click();
  await doubleSubmit(page, "Enable auto-approval");
  await expect(dialog).toContainText("Completed");
  expect(saved).toHaveLength(1);
  expect(saved[0]).toMatchObject({ id: peer.id, permissions: { ...permissions, skip_permissions: true } });
  expect(saved[0]).not.toHaveProperty("online");
});

test("H1 slow reads lock writes, failures preserve the last catalog and retry accepts an empty result", async ({ desktop, page }) => {
  test.skip(!operations, "Pending 02c operations build with VITE_FLOCK_UI_OPERATIONS=1");
  await desktop.open();
  await visit(page, "harnesses");
  const main = page.getByRole("main");
  const row = main.locator('[data-asset-key="harness:chatgpt"]');
  await expect(row).toBeVisible();
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  desktop.http.set(getList, async () => {
    await pending;
    return { status: 500, json: { error: "synthetic read failure" } };
  });
  await main.getByRole("button", { name: t.refresh, exact: true }).click();
  await expect(main.getByRole("status").filter({ hasText: "Refreshing" })).toBeVisible();
  await expect(main.getByRole("button", { name: t.previewDiffAll })).toBeDisabled();
  release();
  await expect(main.getByRole("alert")).toContainText("synthetic read failure");
  await expect(row).toBeVisible();
  await expect(main.getByRole("button", { name: t.previewDiffAll })).toBeDisabled();
  desktop.http.set(getList, () => ({ json: [] }));
  await main.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(main).toContainText(t.emptyTitle);
  await expect(row).toHaveCount(0);
});

test("H1 diagnostics retain each check and close back to Doctor", async ({ desktop, page }) => {
  test.skip(!operations, "Pending 02c operations build with VITE_FLOCK_UI_OPERATIONS=1");
  desktop.http.set("GET /api/v1/harnesses/doctor", () => ({ json: { checks: [
    { name: "demo config", target: "chatgpt", ok: false, message: "missing fixture" },
    { name: "demo process", target: "claude", ok: true, message: "running fixture" },
  ] } }));
  await desktop.open();
  await visit(page, "harnesses");
  const doctor = page.getByRole("button", { name: t.doctor, exact: true });
  await doctor.press("Enter");
  const report = page.getByRole("dialog", { name: t.doctorReportTitle });
  await expect(report.getByRole("row").filter({ hasText: "missing fixture" })).toContainText(t.fail);
  await expect(report.getByRole("row").filter({ hasText: "running fixture" })).toContainText(t.pass);
  await page.keyboard.press("Escape");
  await expect(doctor).toBeFocused();
});
