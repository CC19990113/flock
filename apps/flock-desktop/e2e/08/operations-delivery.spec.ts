import type { Page, TestInfo } from "@playwright/test";
import { getMessages } from "../../src/i18n";
import { command, commandPage } from "../../tests/ui/shared/data";
import { expect, test, type Desktop } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";
import { oldestOf600, operations } from "./operations";

const t = getMessages("en").logs;
const path = "/api/v1/logs/commands";
const get = "GET " + path;
const refresh = (page: Page) => page.getByRole("main").getByRole("button", { name: t.refresh, exact: true });
const rows = (page: Page) => page.getByRole("main").locator(operations ? '[role="option"]' : ".logs-row");
const ids = async (page: Page) => (await rows(page).allTextContents()).map(text => Number(text.match(/#(\d+)/)?.[1]));
const push = (desktop: Desktop, seq: number) => desktop.send({ type: "command_logged", payload: command(seq) });

async function observe(page: Page) {
  await page.addInitScript(() => {
    const input: (number | "clear")[] = [];
    Object.assign(window, { logInput: input });
    window.WebSocket = new Proxy(window.WebSocket, {
      construct(Target, args) {
        const socket = Reflect.construct(Target, args) as WebSocket;
        socket.addEventListener("message", event => {
          const frame = JSON.parse(String(event.data));
          if (frame.type === "command_logged") input.push(frame.payload.seq);
          if (frame.type === "command_logs_cleared") input.push("clear");
        });
        return socket;
      },
    });
  });
}

async function record(desktop: Desktop, info: TestInfo, testName: string, data: object, expectedReads: number) {
  const reads = desktop.requests.filter(key => key === get).length;
  const connections = { opens: desktop.socketOpens, active: desktop.sockets.size, peak: desktop.peakSockets };
  await info.attach(testName, {
    body: JSON.stringify({ ...data, reads, ...connections }), contentType: "application/json",
  });
  expect(connections).toEqual({ opens: 1, active: 1, peak: 1 });
  expect(reads).toBe(expectedReads);
}

test("08c operations delivers all 120 consecutive frames in one burst", async ({ desktop, page }, info) => {
  desktop.http.set(get, url => ({ json: commandPage(url.searchParams, 0) }));
  await observe(page);
  await desktop.open();
  const response = page.waitForResponse(r => r.url().includes(path));
  await visit(page, "logs");
  await (await response).finished();
  await expect(refresh(page)).toBeEnabled();
  await expect(rows(page)).toHaveCount(0);
  const sent = Array.from({ length: 120 }, (_, index) => index + 64);
  for (const seq of sent) push(desktop, seq);
  await expect.poll(() => page.evaluate(() => Reflect.get(window, "logInput").length)).toBe(sent.length);
  const received = await page.evaluate(() => Reflect.get(window, "logInput"));
  const shown: number[] = [];
  if (operations) {
    // Traverse the virtual list using only the actual keyboard selection and rendered rows.
    const list = page.getByRole("main").getByRole("listbox");
    await expect(async () => {
      await list.press("Home");
      await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-183", { timeout: 250 });
    }).toPass({ timeout: 8_000 });
    for (let index = 0; index < sent.length; index++) {
      if (index) await page.keyboard.press("ArrowDown");
      const selected = list.getByRole("option", { selected: true });
      shown.push(Number((await selected.innerText()).match(/#(\d+)/)?.[1]));
    }
    await page.keyboard.press("ArrowDown");
    await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-64");
  } else {
    await expect(rows(page)).toHaveCount(sent.length, { timeout: 8_000 });
    shown.push(...await ids(page));
  }
  await record(desktop, info, "continuous", { sent, received, shown }, 1);
  expect(received).toEqual(sent);
  expect(shown).toEqual(sent.slice().reverse());
});

test("08c operations orders two clears during a delayed first read and deduplicates IDs", async ({ desktop, page }, info) => {
  let release!: () => void;
  const barrier = new Promise<void>(resolve => { release = resolve; });
  desktop.http.set(get, async url => {
    await barrier;
    return { json: commandPage(url.searchParams, 12) };
  });
  await observe(page);
  await desktop.open();
  await visit(page, "logs");
  await expect(refresh(page)).toBeDisabled();
  const sent = [51, 52, "clear", 53, "clear", 54, 55, 54, 56] as const;
  for (const seq of sent) {
    if (seq === "clear") desktop.send({ type: "command_logs_cleared" });
    else push(desktop, seq);
  }
  await expect.poll(() => page.evaluate(() => Reflect.get(window, "logInput"))).toEqual(sent);
  const received = await page.evaluate(() => Reflect.get(window, "logInput"));
  const response = page.waitForResponse(r => r.url().includes(path));
  release();
  await (await response).finished();
  await expect(refresh(page)).toBeEnabled();
  await expect(rows(page).first()).toContainText("#56");
  await settle(page);
  const shown = await ids(page);
  await record(desktop, info, "delayed-clear", { sent, received, shown }, 1);
  expect(shown).toEqual([56, 55, 54]);
});

if (!operations) {
  test("08c operations legacy retry delivers queued frames only after successful history", async ({ desktop, page }, info) => {
    let attempts = 0;
    desktop.http.set(get, url => ++attempts === 1
      ? { status: 500, json: { error: "Synthetic first read failure" } }
      : { json: commandPage(url.searchParams, 2) });
    await observe(page);
    await desktop.open();
    push(desktop, 51);
    const failed = page.waitForResponse(r => r.url().includes(path));
    await visit(page, "logs");
    expect((await failed).status()).toBe(500);
    await expect(refresh(page)).toBeEnabled();
    push(desktop, 52);
    await expect.poll(() => page.evaluate(() => Reflect.get(window, "logInput"))).toEqual([51, 52]);
    await expect(rows(page)).toHaveCount(0);
    expect(attempts).toBe(1);
    await refresh(page).click();
    await expect(rows(page)).toHaveCount(4);
    push(desktop, 53);
    await expect(rows(page)).toHaveCount(5);
    const received = await page.evaluate(() => Reflect.get(window, "logInput"));
    const shown = await ids(page);
    await record(desktop, info, "retry-history", { received, shown, attempts }, 2);
    expect(received).toEqual([51, 52, 53]);
    expect(shown).toEqual([53, 52, 51, 2, 1]);
  });
} else {
  test("08c operations preserves the last visible row and scroll position through daemon navigation", async ({ desktop, page }, info) => {
    desktop.http.set(get, url => ({ json: commandPage(url.searchParams, 600) }));
    await desktop.open();
    await visit(page, "logs");
    const list = await oldestOf600(page);
    const position = () => list.evaluate(node => {
      const selected = node.querySelector('[aria-selected="true"]')!;
      return { id: selected.id, top: node.scrollTop, height: node.scrollHeight,
        y: selected.getBoundingClientRect().top - node.getBoundingClientRect().top };
    });
    const before = await position();
    const commands = page.getByRole("tab", { name: t.tabCommands });
    const daemon = page.getByRole("tab", { name: t.tabDaemon });
    await commands.press("ArrowRight");
    await expect(daemon).toBeFocused();
    await expect(page.getByRole("main")).toContainText(/INFO\s*ready/);
    await daemon.press("ArrowLeft");
    await expect(commands).toBeFocused();
    await expect(list.locator("#log-row-log-1")).toBeInViewport();
    await settle(page);
    const after = await position();
    await record(desktop, info, "daemon-position", { before, after }, 3);
    expect(after).toEqual(before);
  });
}
