import { afterEach, expect, it, vi } from "vitest";
import { createLegacyStreams } from "../../../src/runtime/legacyStreams";
import { startSerialPoll } from "../../../src/runtime/polling";
import { assertMessageParity } from "../../../src/runtime/locale";
import { isSidebarShortcut } from "../../../src/app/shortcuts";
import { navigation, groups } from "../../../src/app/routes";
import { shellMessages } from "../../../src/app/shellMessages";
import { NAV_TABS } from "../../../src/contracts/desktop";
import type { Controller } from "../../../src/app/controller";

afterEach(() => vi.useRealTimers());

it("registers one page per route and retains the update badge in either navigation", () => {
  expect(navigation.map(({ tab }) => tab)).toEqual(NAV_TABS);
  expect(groups.map(group => navigation.filter(item => item.group === group).length)).toEqual([4, 4, 2, 2]);
  expect(new Set(navigation.map(item => item.Page)).size).toBe(12);
  const model = { enabledSchedulesCount: 2, updateInfo: { hasUpdate: true, latestVersion: "1.2.3" } } as Controller;
  expect(navigation.find(item => item.tab === "settings")?.badge?.(model)).toBe("v1.2.3");
  expect(navigation.find(item => item.tab === "schedules")?.badge?.(model)).toBe(2);
  assertMessageParity(shellMessages["zh-CN"], shellMessages.en);
});

it("ignores editing, composition, modal, repeated and consumed keyboard events", () => {
  const event = { key: "b", ctrlKey: true } as KeyboardEvent;
  expect(isSidebarShortcut(event, false)).toBe(true);
  expect(isSidebarShortcut({ ...event, ctrlKey: false, metaKey: true }, false)).toBe(true);
  expect(isSidebarShortcut(event, true)).toBe(false);
  for (const override of [{ repeat: true }, { altKey: true }, { shiftKey: true },
    { isComposing: true }, { defaultPrevented: true }, { target: { isContentEditable: true } },
    { target: { closest: () => ({}) } }]) {
    expect(isSidebarShortcut({ ...event, ...override } as KeyboardEvent, false)).toBe(false);
  }
});

it("retains the legacy stream across page unmounts with no off-page subscriber", () => {
  const streams = createLegacyStreams();
  const changed = vi.fn();
  const unsubscribe = streams.subscribe(changed);
  const delta = { room_id: "a", peer_id: "p", session_id: "s", delta: "1" };
  streams.append(delta);
  unsubscribe();
  streams.append({ ...delta, delta: "2" });
  expect(changed).toHaveBeenCalledTimes(1);
  expect(Object.values(streams.getSnapshot())[0].text).toBe("12");
  expect(streams.getSnapshot()).toBe(streams.getSnapshot());
});

it("serializes slow polls and never reschedules a retired flight", async () => {
  vi.useFakeTimers();
  const pending = Promise.withResolvers<void>();
  const task = vi.fn().mockRejectedValueOnce(new Error("transient")).mockReturnValue(pending.promise);
  const stop = startSerialPoll(task, () => 450);
  await vi.advanceTimersByTimeAsync(5000);
  expect(task).toHaveBeenCalledTimes(2);
  stop();
  pending.resolve();
  await vi.advanceTimersByTimeAsync(5000);
  expect(task).toHaveBeenCalledTimes(2);
});
