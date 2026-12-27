import { getMessages } from "../../src/i18n";
import { command, commandPage } from "../../tests/ui/shared/data";
import { expect, test } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";
import { oldestOf600, operations } from "./operations";

const t = getMessages("en").logs;
const path = "/api/v1/logs/commands";
const get = "GET " + path;

test.describe("08c operations LogsPage", () => {
  test.skip(!operations, "Requires the operations build and shell gate");

  test("keeps the reading anchor when one new command arrives above 600 loaded rows", async ({ desktop, page }, info) => {
    desktop.http.set(get, url => ({ json: commandPage(url.searchParams, 600) }));
    await desktop.open();
    await visit(page, "logs");
    const list = await oldestOf600(page);
    const position = () => list.evaluate(node => {
      const selected = node.querySelector('[aria-selected="true"]')!;
      return { height: node.scrollHeight, top: node.scrollTop, id: selected.id,
        y: selected.getBoundingClientRect().top - node.getBoundingClientRect().top };
    });
    const before = await position();
    desktop.send({ type: "command_logged", payload: command(601) });
    await expect.poll(async () => (await position()).height).toBeGreaterThan(before.height);
    await settle(page);
    const after = await position();
    await info.attach("anchor", { body: JSON.stringify({ before, after }), contentType: "application/json" });
    expect(desktop.requests.filter(r => r === get)).toHaveLength(3);
    expect(desktop.socketOpens).toBe(1);
    expect(after.id).toBe(before.id);
    expect(Math.abs(after.y - before.y)).toBeLessThanOrEqual(1);
  });

  test("returns to the selected command after a daemon tab round trip", async ({ desktop, page }) => {
    desktop.http.set(get, url => ({ json: commandPage(url.searchParams, 600) }));
    await desktop.open();
    await visit(page, "logs");
    const list = await oldestOf600(page);
    const commands = page.getByRole("tab", { name: t.tabCommands });
    const daemon = page.getByRole("tab", { name: t.tabDaemon });
    await commands.press("ArrowRight");
    await expect(daemon).toBeFocused();
    await expect(page.getByRole("main")).toContainText(/INFO\s*ready/);
    await daemon.press("ArrowLeft");
    await expect(commands).toBeFocused();
    await expect(page.getByRole("button", { name: t.refresh, exact: true })).toBeEnabled();
    await settle(page);
    await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-1");
  });

  test("combines a source and an outcome in the same results", async ({ desktop, page }, info) => {
    const calls: string[] = [];
    desktop.http.set(get, url => {
      calls.push(url.search);
      const { searchParams: p } = url;
      const rows = commandPage(p, 4).entries.map(e => ({ ...e, source: e.seq > 2 ? "mcp" : "cli",
        ok: e.seq % 2 === 0, exit_code: e.seq % 2 }));
      const entries = rows.filter(e => (!p.has("source") || p.get("source") === e.source) &&
        (!p.has("ok") || p.get("ok") === String(e.ok)));
      return { json: { ...commandPage(p, 4), entries, filtered_count: entries.length } };
    });
    await desktop.open();
    await visit(page, "logs");
    const main = page.getByRole("main");
    const cli = main.getByRole("button", { name: t.filterCli, exact: true });
    const fail = main.getByRole("button", { name: t.filterFailed, exact: true });
    const ids = () => main.getByRole("option").evaluateAll(rows => rows.map(e => e.id));
    await expect.poll(ids).toHaveLength(4);
    await cli.click();
    await expect.poll(ids).toEqual(["log-row-log-2", "log-row-log-1"]);
    await expect(main.getByRole("button", { name: t.refresh, exact: true })).toBeEnabled();
    await fail.click();
    await expect(fail).toHaveAttribute("aria-pressed", "true");
    await expect(main.getByRole("button", { name: t.refresh, exact: true })).toBeEnabled();
    await settle(page);
    const observed = { calls, rows: await ids(), cli: await cli.getAttribute("aria-pressed"),
      failed: await fail.getAttribute("aria-pressed") };
    await info.attach("intersection", { body: JSON.stringify(observed), contentType: "application/json" });
    expect(observed).toMatchObject({ cli: "true", failed: "true", rows: ["log-row-log-1"] });
  });

  test("copies only the active command and output and navigates by keyboard", async ({ desktop, page }) => {
    const copied: string[] = [];
    await page.exposeFunction("recordCopy", (value: string) => { copied.push(value); });
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "clipboard", { value: { writeText: Reflect.get(window, "recordCopy") } });
    });
    await desktop.open();
    await visit(page, "logs");
    const main = page.getByRole("main");
    const list = main.getByRole("listbox");
    await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-12");
    await list.press("ArrowDown");
    await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-11");
    await main.getByRole("button", { name: t.copyCommand, exact: true }).press("Enter");
    await main.getByRole("button", { name: t.copyOutput, exact: true }).press("Space");
    await expect.poll(() => copied).toEqual(["flock status #11", "Result 11"]);
    await list.press("Home");
    await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-12");
    await page.getByRole("tab", { name: t.tabCommands }).press("End");
    await expect(page.getByRole("tab", { name: t.tabDaemon })).toBeFocused();
    await expect(main).toContainText(/INFO\s*ready/);
    await page.getByRole("tab", { name: t.tabDaemon }).press("Home");
    await expect(page.getByRole("tab", { name: t.tabCommands })).toBeFocused();
    expect(desktop.socketOpens).toBe(1);
  });

  test("cancels without writing, clears once and ignores a late second page", async ({ desktop, page }) => {
    let cleared = false;
    let release!: () => void;
    const barrier = new Promise<void>(resolve => { release = resolve; });
    desktop.http.set(get, async url => {
      const rows = commandPage(url.searchParams, cleared ? 0 : 600);
      if (url.searchParams.has("before_seq")) await barrier;
      return { json: rows };
    });
    const del = "DELETE " + path;
    desktop.http.set(del, () => { cleared = true; return { json: { cleared: true } }; });
    await desktop.open();
    await visit(page, "logs");
    const main = page.getByRole("main");
    const list = main.getByRole("listbox");
    const clear = main.getByRole("button", { name: t.clearLogs, exact: true });
    await clear.click();
    await main.getByRole("button", { name: t.cancel, exact: true }).click();
    expect(desktop.requests).not.toContain(del);
    await list.getByRole("button").click();
    await expect.poll(() => desktop.requests.filter(key => key === get).length).toBe(2);
    await clear.click();
    await expect(main).toContainText(t.confirmClearPrompt);
    await main.getByRole("button", { name: t.confirmClearYes, exact: true }).click();
    await expect(page.getByText(t.clearedToast, { exact: true })).toBeVisible();
    await expect.poll(() => desktop.requests.filter(key => key === get).length).toBe(3);
    await expect(list).toContainText(t.emptyCommands);
    const late = page.waitForResponse(r => r.url().includes("before_seq="));
    release();
    await (await late).finished();
    await settle(page);
    await expect(list.getByRole("option")).toHaveCount(0);
    await expect(main.getByRole("tab", { name: t.tabCommands, exact: true })).toHaveAttribute("aria-selected", "true");
    expect(desktop.requests.filter(key => key === del)).toHaveLength(1);
    desktop.send({ type: "command_logged", payload: command(601) });
    await expect(list.getByRole("option")).toHaveCount(1);
    await expect(list.getByRole("option")).toHaveAttribute("id", "log-row-log-601");
  });

  test("consumes one live item once across navigation and drops an off-page response", async ({ desktop, page }) => {
    let release!: () => void;
    const barrier = new Promise<void>(resolve => { release = resolve; });
    let reads = 0;
    desktop.http.set(get, async url => {
      const first = ++reads === 1;
      if (first) await barrier;
      return { json: commandPage(url.searchParams, first ? 12 : 0) };
    });
    await desktop.open();
    await visit(page, "logs");
    await expect.poll(() => reads).toBe(1);
    await visit(page, "rooms");
    await expect(page.getByRole("listbox", { name: t.tabCommands })).toHaveCount(0);
    desktop.send({ type: "command_logged", payload: command(51) });
    await settle(page);
    expect(reads).toBe(1);
    await visit(page, "logs");
    const list = page.getByRole("listbox", { name: t.tabCommands });
    await expect(list.locator("#log-row-log-51")).toHaveCount(1);
    await expect.poll(() => reads).toBe(2);
    await expect(page.getByRole("main").getByRole("button", { name: t.refresh, exact: true })).toBeEnabled();
    const late = page.waitForResponse(r => r.url().includes(path));
    release();
    await (await late).finished();
    await settle(page);
    await expect(list.getByRole("option")).toHaveCount(1);
    desktop.send({ type: "command_logged", payload: { ...command(51), output: "updated" } });
    await expect(list.getByRole("option")).toHaveCount(1);
    await expect(list).toContainText("updated");
    expect([reads, desktop.socketOpens, desktop.peakSockets]).toEqual([2, 1, 1]);
  });

  test("keeps every distinct id delivered in one live burst", async ({ desktop, page }, info) => {
    desktop.http.set(get, url => ({ json: commandPage(url.searchParams, 0) }));
    await desktop.open();
    await visit(page, "logs");
    const list = page.getByRole("listbox", { name: t.tabCommands });
    await expect(list).toContainText(t.emptyCommands);
    await expect(page.getByRole("main").getByRole("button", { name: t.refresh, exact: true })).toBeEnabled();
    const sent = [51, 52, 53, 54, 55, 56];
    for (const seq of sent) desktop.send({ type: "command_logged", payload: command(seq) });
    await expect(list.locator("#log-row-log-56")).toHaveCount(1);
    await settle(page);
    const ids = await list.getByRole("option").evaluateAll(rows => rows.map(row => row.id));
    await info.attach("burst", { body: JSON.stringify({ sent, ids }), contentType: "application/json" });
    expect(desktop.requests.filter(key => key === get)).toHaveLength(1);
    expect([desktop.socketOpens, desktop.peakSockets]).toEqual([1, 1]);
    expect(ids).toEqual(sent.slice().reverse().map(seq => "log-row-log-" + seq));
  });

  test("after a WS clear, remount reads newer history and accepts later pushes", async ({ desktop, page }) => {
    await desktop.open();
    await visit(page, "logs");
    const list = page.getByRole("listbox", { name: t.tabCommands });
    await expect(list.locator("#log-row-log-12")).toBeVisible();
    desktop.send({ type: "command_logs_cleared" });
    await expect(list).toContainText(t.emptyCommands);
    await visit(page, "rooms");
    desktop.http.set(get, url => ({ json: { ...commandPage(url.searchParams, 1), entries: [command(51)] } }));
    const fresh = page.waitForResponse(r => r.url().includes(path));
    await visit(page, "logs");
    await (await fresh).finished();
    await settle(page);
    expect(desktop.requests.filter(key => key === get)).toHaveLength(2);
    await expect(list.locator("#log-row-log-51")).toBeVisible();
    desktop.send({ type: "command_logged", payload: command(52) });
    await expect(list.getByRole("option")).toHaveCount(2);
    expect(desktop.socketOpens).toBe(1);
  });
});
