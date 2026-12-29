import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { PreferencesProvider } from "../../PreferencesContext";
import { api } from "../../api";
import type { Controller } from "../../app/controller";
import { routes } from "../../app/routes";
import * as ui from "../../components/ui";
import * as shadcnButton from "@/components/ui/button";
import { decodeWsEvent } from "../../runtime/decode";
import { assertMessageParity } from "../../runtime/locale";
import type { ScheduledTask, ScheduleRunRecord, SessionRef } from "../../types";
import { cronPresets, formatCron, isValidCron, isValidTimezone, nextRunPreview } from "./cron";
import { scheduleMessages } from "./messages";
import { addTarget, createDraft, filterSessions, formatInterval, formatTarget, mergeRuns, removeTarget,
  sortSchedules, toCreateRequest, toUpdateRequest, updateTarget, validateDraft } from "./model";
import { SchedulesPage, type SchedulesPageProps } from "./SchedulesPage";
import { ScheduleDialog } from "./ScheduleDialog";

const schedule: ScheduledTask = {
  id: "morning", name: "Morning review", prompt: "Review open changes", enabled: true,
  trigger: { kind: "cron", expr: "0 9 * * 1-5", timezone: "+08:00" },
  targets: [
    { peer_id: "alpha", session_strategy: { kind: "existing", session_id: "one", fallback_to_new: true } },
    { peer_id: "alpha", session_strategy: { kind: "existing", session_id: "two" } },
    { peer_id: "beta", session_strategy: { kind: "new", cwd: "/project" } },
  ],
  room_mode: "reuse_bound_room", room_id: "planning", default_cwd: "/project",
  run_count: 1, created_at: 1, updated_at: 2, next_run_at: 86400000, last_run_at: 2,
  last_run_status: "partial", last_error: "Peer unavailable",
};
const run: ScheduleRunRecord = {
  id: "first", schedule_id: schedule.id, triggered_at: 2, manual: true, status: "partial",
  room_id: "archive", target_count: 3, dispatched_count: 2, delivery_ids: ["a", "b"], error: "Delivery failed",
};

describe("schedule wire contract", () => {
  it("accepts schedules on snapshots and pushes and rejects damaged records atomically", () => {
    const snapshot = { paused: false, peers: [], sessions: [], rooms: [], deliveries: [], schedules: [schedule] };
    for (const frame of [
      { type: "snapshot", payload: snapshot },
      { type: "schedule_updated", payload: schedule },
      { type: "schedule_deleted", payload: { id: schedule.id } },
      { type: "schedule_run_recorded", payload: run },
    ]) expect(decodeWsEvent(frame)).toEqual(frame);
    for (const patch of [
      { trigger: { kind: "once" } }, { trigger: { kind: "interval", every_secs: 9 } },
      { trigger: { kind: "unknown" } }, { trigger: { kind: "cron", expr: 5 } },
      { targets: [{}] }, { targets: [{ peer_id: "alpha", session_strategy: { kind: "existing", session_id: "s", fallback_to_new: 1 } }] },
      { run_count: -1 }, { last_run_status: "error" }, { room_mode: "new" }, { updated_at: null },
    ]) {
      const payload = { ...schedule, ...patch };
      expect(decodeWsEvent({ type: "schedule_updated", payload })).toBeNull();
      expect(decodeWsEvent({ type: "snapshot", payload: { ...snapshot, schedules: [schedule, payload] } })).toBeNull();
    }
    for (const patch of [{ manual: 1 }, { status: "ok" }, { delivery_ids: [1] }, { dispatched_count: -1 }]) {
      expect(decodeWsEvent({ type: "schedule_run_recorded", payload: { ...run, ...patch } })).toBeNull();
    }
  });

  it("uses encoded IDs, correct HTTP verbs, and validates both list envelopes", async () => {
    const replies = [{ schedules: [schedule] }, schedule, { schedule, recent_runs: [run] }, schedule,
      { schedule, run }, { runs: [run] }, { deleted: true, id: schedule.id }, { schedules: [run] }, { runs: [schedule] }];
    const calls: [string, string, unknown][] = [];
    vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
      calls.push([init.method ?? "GET", url.slice(url.indexOf("/api/")), init.body && JSON.parse(String(init.body))]);
      return Response.json(replies.shift());
    });
    const id = "one/two";
    const root = "/api/v1/schedules";
    const path = root + "/one%2Ftwo";
    const body = { name: schedule.name, prompt: schedule.prompt, targets: schedule.targets, trigger: schedule.trigger };
    expect(await api.listSchedules()).toEqual([schedule]);
    expect(await api.createSchedule(body)).toEqual(schedule);
    expect(await api.getSchedule(id)).toEqual({ schedule, recent_runs: [run] });
    expect(await api.updateSchedule(id, { enabled: false })).toEqual(schedule);
    expect(await api.runScheduleNow(id)).toEqual({ schedule, run });
    expect(await api.listScheduleRuns(id)).toEqual([run]);
    expect(await api.deleteSchedule(id)).toEqual({ deleted: true, id: schedule.id });
    expect(calls).toEqual([
      ["GET", root, undefined], ["POST", root, body], ["GET", path, undefined],
      ["PATCH", path, { enabled: false }], ["POST", path + "/run", undefined],
      ["GET", path + "/runs?limit=50", undefined], ["DELETE", path, undefined],
    ]);
    await expect(api.listSchedules()).rejects.toThrow("schedules");
    await expect(api.listScheduleRuns(id)).rejects.toThrow("runs");
  });
});

describe("schedule timing", () => {
  it("validates all five ranges, lists, ranges with steps and fixed offsets", () => {
    for (const expr of ["* * * * *", "0,30 9-17/2 1-31 1,12 0,7", "*/15 0 1 */3 1-5", "59 23 31 12 7"]) {
      expect(isValidCron(expr), expr).toBe(true);
    }
    for (const expr of ["", "* * * *", "* * * * * *", "60 * * * *", "0 24 * * *", "0 9 0 * *",
      "0 9 1 13 *", "0 9 * * 8", "*/0 0 * * *", "1-0 0 * * *", "0 9 * * 1,", "0 9 * * 2/3",
      "0 9 * * 1-5/0", "0 9 * * mon", "0 9 * * 1..3"]) {
      expect(isValidCron(expr), expr).toBe(false);
    }
    for (const tz of ["local", "UTC", "+08:00", "-05:00", "+05:45"]) expect(isValidTimezone(tz)).toBe(true);
    for (const tz of ["", "utc", "+8", "01:00", "+24:00", "-05:60", "London"]) expect(isValidTimezone(tz)).toBe(false);
  });

  it("describes each preset in both languages and summarizes other schedules", () => {
    expect(cronPresets).toHaveLength(6);
    for (const expr of cronPresets) {
      expect(isValidCron(expr)).toBe(true);
      expect(formatCron(expr, "zh-CN")).not.toEqual(formatCron(expr, "en"));
    }
    expect(formatCron("0 9 * * 1-5", "en")).toMatch(/Weekdays.*09:00/);
    expect(formatCron("0 9 * * 1-5", "zh-CN")).toContain("工作日");
    expect(formatCron("30 4 * * *", "en")).toContain("04:30");
  });

  it("previews strictly after the reference instant across time zones and rare dates", () => {
    const start = Date.UTC(2026, 0, 2, 1);
    const preview = (expr: string, timezone = "UTC") => nextRunPreview({ kind: "cron", expr, timezone }, start);
    expect(preview("0 9 * * 1-5", "+08:00")).toBe(Date.UTC(2026, 0, 5, 1));
    expect(preview("0 9 * * 7", "-05:00")).toBe(Date.UTC(2026, 0, 4, 14));
    expect(preview("0 9 * * 0", "-05:00")).toBe(preview("0 9 * * 7", "-05:00"));
    expect(preview("*/15 * * * *")).toBe(start + 900_000);
    expect(preview("0 0 29 2 *")).toBe(Date.UTC(2028, 1, 29));
    expect(preview("0 0 31 2 *")).toBeNull();
    expect(preview("0 9 15 * 1")).toBe(Date.UTC(2026, 0, 5, 9));
    expect(preview("0 9 * * 1-5", "+05:45")).toBe(Date.UTC(2026, 0, 2, 3, 15));
    expect(preview("invalid")).toBeNull();
    expect(preview("* * * * *", "bad")).toBeNull();
    expect(nextRunPreview({ kind: "once", run_at_ms: start }, start)).toBeNull();
    expect(nextRunPreview({ kind: "interval", every_secs: 10 }, start)).toBe(start + 10000);
  });
});

const sessions: SessionRef[] = [
  { peer_id: "alpha", session_id: "one", title: "Daily chat", workspace_path: "/project", run_state: "idle", updated_at: 2 },
  { peer_id: "alpha", session_id: "two", title: "Past work", workspace_path: "/archive", run_state: "offline", updated_at: 1 },
  { peer_id: "beta", session_id: "one", title: "Unrelated", run_state: "idle", updated_at: 3 },
];

describe("schedule editor", () => {
  it("preserves precise local one-offs and explicitly disabled fallback in outgoing JSON", () => {
    const trigger = { kind: "once" as const, run_at_ms: new Date(2030, 2, 1, 12, 30, 15, 500).getTime() };
    const targets = [{ peer_id: "alpha", session_strategy: { kind: "existing" as const, session_id: "one", fallback_to_new: false } }];
    const draft = createDraft({ ...schedule, trigger, targets });
    expect(toCreateRequest(draft)).toMatchObject({ trigger, targets });
    expect(validateDraft({ ...draft, targets: [] }, 0)).toBe("missingPeer");
    expect(validateDraft(updateTarget(draft, 0, { peer_id: "human" }), 0)).toBe("missingPeer");
    expect(validateDraft({ ...draft, prompt: " " }, 0)).toBe("missingPrompt");
  });

  it("omits a reverted fallback toggle from PATCH while keeping explicit false on the wire", () => {
    const draft = createDraft(schedule);
    const key = draft.targets[1].key;
    const enabled = updateTarget(draft, key, {
      session_strategy: { kind: "existing", session_id: "two", fallback_to_new: true },
    });
    expect(toUpdateRequest(enabled, schedule).targets?.[1].session_strategy).toMatchObject({ fallback_to_new: true });
    const reverted = updateTarget(enabled, key, {
      session_strategy: { kind: "existing", session_id: "two", fallback_to_new: false },
    });
    expect(toUpdateRequest(reverted, schedule)).toEqual({});
    expect(toCreateRequest(reverted).targets[1].session_strategy).toMatchObject({ fallback_to_new: false });
    const originallyEnabled = { ...schedule, targets: toCreateRequest(enabled).targets };
    expect(toUpdateRequest(reverted, originallyEnabled).targets?.[1].session_strategy).toMatchObject({ fallback_to_new: false });
  });

  it("renders independent target selectors, excludes the human and labels live and offline sessions", () => {
    // Radix mounts its portal in a browser. Render only the panel's contents on the server.
    vi.spyOn(ui, "ModalDialog").mockImplementation(({ children }) => <div>{children}</div>);
    const props = pageProps();
    const html = renderToStaticMarkup(
      <PreferencesProvider><ui.UiTooltipProvider>
        <ScheduleDialog {...props} task={schedule} peers={[...props.peers, { id: "human", display_name: "Human" }]}
          onClose={vi.fn()} />
      </ui.UiTooltipProvider></PreferencesProvider>
    );
    expect(html.match(/value="alpha"/g)).toHaveLength(3);
    expect(html).not.toContain('value="human"');
    expect(html.match(/(?:Live|在线) · Daily chat · one · \/project/g)).toHaveLength(2);
    expect(html.match(/(?:Offline|离线) · Past work · two · \/archive/g)).toHaveLength(2);
    expect(html).toMatch(/Will dispatch to 3 targets when triggered|到点将同时发送给 3 个目标/);
    expect(html).toContain('value="/project"');
  });

  it("keeps independent conversation rows for one peer alongside other tools", () => {
    let draft = createDraft();
    draft.name = "  Check in  ";
    draft.prompt = "Review";
    draft = updateTarget(draft, draft.targets[0].key, schedule.targets[0]);
    draft = addTarget(draft, "alpha");
    draft = updateTarget(draft, draft.targets[1].key, schedule.targets[1]);
    draft = addTarget(draft, "beta");
    draft = updateTarget(draft, draft.targets[2].key, schedule.targets[2]);
    expect(validateDraft(draft, Date.now())).toBeNull();
    expect(toCreateRequest(draft)).toMatchObject({ name: "Check in", prompt: "Review", targets: schedule.targets });
    const removed = draft.targets[1].key;
    draft = addTarget(removeTarget(draft, removed), "alpha");
    expect(new Set(draft.targets.map(t => t.key)).size).toBe(3);
    expect(draft.targets[1].peer_id).toBe("beta");
    for (const { key } of draft.targets) draft = removeTarget(draft, key);
    expect(draft.targets).toHaveLength(1);
  });

  it("round trips fallback flags, drops stale conversation IDs and explicitly clears optional fields", () => {
    const draft = createDraft(schedule);
    expect(toCreateRequest(draft).targets).toEqual(schedule.targets);
    expect(toUpdateRequest(draft, schedule)).toEqual({});
    expect(toUpdateRequest({ ...draft, roomId: "", defaultCwd: "  " }, schedule))
      .toEqual({ clear_room_id: true, clear_default_cwd: true });
    expect(toUpdateRequest({ ...draft, roomMode: "new_room_per_run" }, schedule))
      .toEqual({ room_mode: "new_room_per_run", clear_room_id: true });
    const changed = updateTarget(draft, draft.targets[0].key, { peer_id: "beta" });
    expect(changed.targets[0].session_strategy).toEqual({ kind: "existing", session_id: "" });
    expect(validateDraft(changed, Date.now())).toBe("missingSession");
  });

  it("enforces required fields, future one-offs and ten-second intervals after conversion", () => {
    expect(validateDraft(createDraft(), Date.now())).toBe("missingName");
    const draft = createDraft(schedule);
    const interval = { ...draft, kind: "interval" as const, unit: "seconds" as const, value: "9" };
    expect(validateDraft(interval, Date.now())).toBe("invalidInterval");
    expect(toCreateRequest({ ...interval, unit: "minutes" }).trigger).toEqual({ kind: "interval", every_secs: 540 });
    expect(validateDraft({ ...draft, kind: "once", once: "2001-01-01T08:00" }, Date.now())).toBe("invalidOnce");
    expect(validateDraft({ ...draft, expr: "bad" }, Date.now())).toBe("invalidCron");
    expect(validateDraft({ ...draft, timezone: "+25:00" }, Date.now())).toBe("invalidTimezone");
    expect(formatInterval(3600, "en")).toBe("Every hour");
    expect(formatInterval(30, "zh-CN")).toContain("30 秒");
  });

  it("searches live and historical conversations within a peer and identifies each destination", () => {
    expect(filterSessions(sessions, "alpha", "")).toEqual(sessions.slice(0, 2));
    for (const query of ["TWO", "/arch", "past"]) expect(filterSessions(sessions, "alpha", query)).toEqual([sessions[1]]);
    expect(formatTarget(schedule.targets[0], [{ id: "alpha", display_name: "Alpha" }], sessions, "en"))
      .toMatch(/Alpha.*Daily chat.*one.*project/);
    expect(formatTarget(schedule.targets[2], [], sessions, "en")).toMatch(/beta.*New.*project/);
  });
});

it("orders schedules by most recent change and merges the latest 50 unique runs", () => {
  const newer = { ...schedule, id: "evening", updated_at: 10 };
  expect(sortSchedules([schedule, newer])).toEqual([newer, schedule]);
  const history = Array.from({ length: 55 }, (_, i) => ({ ...run, id: String(i), triggered_at: i }));
  const merged = mergeRuns(history, [{ ...run, triggered_at: 100 }, history[54]]);
  expect(merged).toHaveLength(50);
  expect(merged.slice(0, 3).map(r => r.id)).toEqual(["first", "54", "53"]);
  expect(merged.at(-1)?.triggered_at).toBe(6);
});

function pageProps(): SchedulesPageProps {
  return {
    schedules: [schedule], schedulesLoading: false, schedulesError: null,
    selectedScheduleId: schedule.id, scheduleRunsById: { [schedule.id]: [run] },
    peers: [{ id: "alpha", display_name: "Alpha" }, { id: "beta", display_name: "Beta" }],
    sessions, rooms: [], onSelectSchedule: vi.fn(), onOpenRoom: vi.fn(), onRefresh: vi.fn(),
    onCreateSchedule: vi.fn(), onUpdateSchedule: vi.fn(), onDeleteSchedule: vi.fn(),
    onToggleScheduleEnabled: vi.fn(), onRunScheduleNow: vi.fn(), onLoadScheduleRuns: vi.fn(),
  };
}

function renderPage(overrides: Partial<SchedulesPageProps> = {}) {
  return renderToStaticMarkup(
    <PreferencesProvider>
      <ui.UiTooltipProvider>
        <SchedulesPage {...pageProps()} {...overrides} />
      </ui.UiTooltipProvider>
    </PreferencesProvider>,
  );
}

describe("schedules page", () => {
  it("keeps the two locales in sync and shows every conversation, trigger, last error and history", () => {
    assertMessageParity(scheduleMessages["zh-CN"], scheduleMessages.en);
    const html = renderPage();
    for (const value of [schedule.name, schedule.prompt, "+08:00", "0 9 * * 1-5", "Daily chat", "Past work",
      "Alpha", "Beta", "/project", "Peer unavailable", "Delivery failed"]) expect(html).toContain(value);
    expect(html).not.toContain("Unrelated");
    expect(html).toMatch(/共 3 个目标|3 targets/);
    expect(html).toMatch(/部分成功|Partial/);
    expect(html).toMatch(/手动|Manual/);
    expect(html).toContain("2 / 3");
    expect(html).toContain('role="switch"');
    expect(renderPage({ schedules: [{ ...schedule, last_run_status: "skipped_paused" }] })).toMatch(/暂停跳过|Skipped/);
    expect(renderPage({ schedules: [{ ...schedule, last_run_status: "succeeded" }] })).toMatch(/成功|Succeeded/);
    expect(renderPage({ schedules: [{ ...schedule, last_run_status: "failed" }] })).toMatch(/失败|Failed/);
  });

  it("distinguishes empty, loading, and retryable errors and keeps stale content available", () => {
    expect(renderPage({ schedules: [] })).toMatch(/暂无定时任务|No scheduled tasks/);
    const loading = renderPage({ schedules: [], schedulesLoading: true });
    expect(loading).toMatch(/正在加载|Loading/);
    expect(loading).not.toMatch(/暂无定时任务|No scheduled tasks/);
    const error = renderPage({ schedules: [], schedulesError: "HTTP 404" });
    expect(error).toContain("HTTP 404");
    expect(error).toMatch(/重试|Retry/);
    expect(renderPage({ schedulesError: "HTTP 404" })).toContain(schedule.prompt);
  });

  it("jumps to the latest room for a per-run task even when it still carries an old binding", () => {
    const onOpenRoom = vi.fn();
    const buttons = vi.spyOn(shadcnButton, "Button");
    renderPage({ schedules: [{ ...schedule, room_mode: "new_room_per_run", last_room_id: "latest" }],
      onOpenRoom, scheduleRunsById: {} });
    const open = buttons.mock.calls.find(([props]) => /打开房间|Open room/.test(String(props.children)));
    open?.[0].onClick?.({} as React.MouseEvent<HTMLButtonElement>);
    expect(onOpenRoom).toHaveBeenCalledWith("latest");
  });

  it("wires the selected task and both room jumps through the registered route", () => {
    const buttons = vi.spyOn(shadcnButton, "Button");
    const navigate = vi.fn();
    const handleRunScheduleNow = vi.fn().mockResolvedValue(undefined);
    const model = { ...pageProps(), navigate, handleRunScheduleNow } as unknown as Controller;
    const Page = routes.schedules.Page;
    renderToStaticMarkup(<PreferencesProvider><ui.UiTooltipProvider><Page model={model} /></ui.UiTooltipProvider></PreferencesProvider>);
    const click = (label: RegExp) => {
      const matches = buttons.mock.calls.filter(([props]) => label.test(String(props.children)));
      expect(matches.length).toBeGreaterThan(0);
      for (const [props] of matches) props.onClick?.({} as React.MouseEvent<HTMLButtonElement>);
    };
    click(/立即运行|Run now/i);
    click(/打开房间|Open room/i);
    expect(handleRunScheduleNow).toHaveBeenCalledWith(schedule.id);
    expect(navigate.mock.calls).toEqual([[{ tab: "rooms", roomId: "planning" }], [{ tab: "rooms", roomId: "archive" }]]);
  });
});
