import "../../tests/ui/shared/reactInputHost";
import { renderToStaticMarkup } from "react-dom/server";
import { act } from "react";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../api";
import { PreferencesProvider } from "../PreferencesContext";
import { buildRoomSchedulePrefill } from "../features/rooms/schedulePrefill";
import { ScheduleDialog } from "../features/schedules/ScheduleDialog";
import { RoomsPage, type RoomsPageProps } from "../features/rooms/timeline/view/RoomsPage";
import { createRoomStore } from "../features/rooms/stream/view";
import { DesktopProvider } from "../runtime";
import type { CreateScheduleRequest, ScheduledTask } from "../types";
import { UiTooltipProvider } from "./ui/Tooltip";
import { RoomsView, type RoomsViewProps } from "./RoomsView";
import { keyboardHost } from "../../tests/ui/shared/keyboardHost";

afterEach(() => {
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

vi.mock("./ui/Dialog", async () => {
  const ReactModule = await import("react");
  return {
    ModalDialog: ({ children, footer, title }: {
      children: React.ReactNode;
      footer?: React.ReactNode;
      title?: React.ReactNode;
    }) => ReactModule.createElement("div", { role: "dialog" }, title, children, footer),
    Dialog: () => null,
    Drawer: () => null,
  };
});

vi.mock("./ui/Switch", async () => {
  const ReactModule = await import("react");
  return {
    UiSwitch: ({ checked, id, ariaLabel }: { checked: boolean; id?: string; ariaLabel?: string }) =>
      ReactModule.createElement("button", {
        type: "button", id, role: "switch", "aria-checked": checked, "aria-label": ariaLabel,
      }),
  };
});

const room = {
  id: "planning",
  title: "Planning",
  created_at: 1,
  updated_at: 2,
  members: ["alice"],
  default_cwd: "/workspace/plan",
};

function renderRooms(props: Partial<RoomsViewProps> = {}) {
  return renderToStaticMarkup(
    <PreferencesProvider>
      <UiTooltipProvider>
        <RoomsView
          rooms={[]}
          selectedRoomId=""
          onSelectRoom={() => {}}
          messages={[]}
          deliveries={[]}
          peers={[]}
          sessions={[]}
          liveStreams={{}}
          recentWorkRecords={{}}
          approvalAlerts={[]}
          paused={false}
          onUpdateRoom={async () => {}}
          onDeleteRoom={async () => {}}
          {...props}
        />
      </UiTooltipProvider>
    </PreferencesProvider>
  );
}

function renderRoomsPage(
  props: Partial<RoomsPageProps> = {},
  navigate: () => void = () => {},
  availability: { online?: boolean; sleeping?: boolean } = {},
) {
  return renderToStaticMarkup(
    <PreferencesProvider>
      <DesktopProvider value={{
        scopeId: 1,
        route: { tab: "rooms" },
        navigate,
        subscribeWs: () => () => {},
        online: availability.online ?? true,
        paused: false,
        sleeping: availability.sleeping ?? false,
      }}>
        <RoomsPage
          rooms={[]}
          selectedRoomId=""
          onSelectRoom={() => {}}
          store={createRoomStore()}
          messages={[]}
          deliveries={[]}
          peers={[]}
          sessions={[]}
          peerAvatars={{}}
          approvalAlerts={[]}
          paused={false}
          onUpdateRoom={async () => {}}
          onDeleteRoom={async () => {}}
          {...props}
        />
      </DesktopProvider>
    </PreferencesProvider>
  );
}

async function fillAndSubmitSchedule(ui: Awaited<ReturnType<typeof keyboardHost>>, name: string, prompt: string) {
  await ui.change("Task name", name);
  await ui.change("Prompt", prompt);
  await ui.change("AI tool", "alice");
  await ui.fire(ui.nodes("form").at(-1)!, "submit");
  await act(async () => { await Promise.resolve(); });
}

function prepareScheduleDialogHost(ui: Awaited<ReturnType<typeof keyboardHost>>) {
  const elementConstructor = ui.container.constructor;
  vi.stubGlobal("HTMLFormElement", elementConstructor);
  vi.stubGlobal("HTMLInputElement", elementConstructor);
  Object.defineProperty(elementConstructor.prototype, "checked", {
    configurable: true,
    get(this: { checkedValue?: boolean }) { return this.checkedValue ?? false; },
    set(this: { checkedValue?: boolean }, value: boolean) { this.checkedValue = Boolean(value); },
  });
  Object.assign(globalThis.window, {
    HTMLFormElement: elementConstructor,
    HTMLInputElement: elementConstructor,
  });
}

describe("room schedule prefill", () => {
  it("maps room members and pinned sessions into schedule targets", () => {
    const prefill = buildRoomSchedulePrefill({
      id: "planning",
      title: "Planning",
      created_at: 1,
      updated_at: 2,
      members: ["alice", "human", "alice", " bob "],
      peer_sessions: { alice: " pinned-session ", bob: "" },
      default_cwd: " /workspace/plan ",
    });

    expect(prefill).toEqual({
      room_mode: "reuse_bound_room",
      room_id: "planning",
      default_cwd: "/workspace/plan",
      targets: [
        {
          peer_id: "alice",
          session_strategy: { kind: "existing", session_id: "pinned-session", fallback_to_new: true },
        },
        { peer_id: "bob", session_strategy: { kind: "auto" } },
      ],
    });
  });

  it("uses peer session keys only when members are undefined and leaves empty rooms empty", () => {
    expect(buildRoomSchedulePrefill({
      id: "fallback",
      title: "Fallback",
      created_at: 1,
      updated_at: 2,
      peer_sessions: { human: "ignored", alice: "", bob: " pinned" },
    }).targets).toEqual([
      { peer_id: "alice", session_strategy: { kind: "auto" } },
      { peer_id: "bob", session_strategy: { kind: "existing", session_id: "pinned", fallback_to_new: true } },
    ]);
    expect(buildRoomSchedulePrefill({
      id: "empty",
      title: "Empty",
      created_at: 1,
      updated_at: 2,
      members: ["", " HUMAN ", ""],
      peer_sessions: { alice: "pinned" },
    }).targets).toEqual([]);
  });

  it("renders the real ScheduleDialog prefill and ignores it for task editing", async () => {
    const dialogProps = {
      peers: [{ id: "alice", display_name: "Alice" }],
      sessions: [{
        peer_id: "alice", session_id: "pinned-session", run_state: "idle" as const, updated_at: 1,
      }],
      rooms: [room],
      prefill: buildRoomSchedulePrefill({
        ...room,
        members: ["alice", "human"],
        peer_sessions: { alice: "pinned-session" },
      }),
      onCreateSchedule: async () => {},
      onUpdateSchedule: async () => {},
      onClose: () => {},
    };
    const markup = renderToStaticMarkup(
      <PreferencesProvider><ScheduleDialog {...dialogProps} /></PreferencesProvider>,
    );
    expect(markup).toMatch(/<option value="planning" selected(?:="")?>/);
    expect(markup).toContain('value="/workspace/plan"');
    expect(markup).toContain('value="pinned-session"');
    expect(markup).toContain('aria-checked="true"');
    expect(markup).not.toContain(">human<");

    const taskMarkup = renderToStaticMarkup(
      <PreferencesProvider>
        <ScheduleDialog
          {...dialogProps}
          prefill={{ room_mode: "reuse_bound_room", room_id: "prefill-room", default_cwd: "/prefill" }}
          rooms={[room, { ...room, id: "task-room", title: "Task room" }]}
          task={{
            id: "task-1", name: "Existing task", prompt: "Use task values", enabled: true,
            trigger: { kind: "cron", expr: "0 9 * * *", timezone: "local" },
            targets: [{ peer_id: "alice", session_strategy: { kind: "existing", session_id: "task-session" } }],
            room_mode: "reuse_bound_room", room_id: "task-room", default_cwd: "/task",
            run_count: 0, created_at: 1, updated_at: 1,
          }}
        />
      </PreferencesProvider>,
    );
    expect(taskMarkup).toMatch(/<option value="task-room" selected(?:="")?>/);
    expect(taskMarkup).not.toMatch(/<option value="prefill-room" selected(?:="")?>/);
    expect(taskMarkup).toContain('value="/task"');
    expect(taskMarkup).toContain('value="task-session"');
    expect(taskMarkup).not.toContain('value="/prefill"');
  });

  it("shows the quick schedule action only for the selected room", () => {
    expect(renderRooms()).not.toMatch(/Schedule from room|定时发送/);
    expect(renderRoomsPage()).not.toMatch(/Schedule from room|定时发送/);
    expect(renderRooms({ rooms: [room], selectedRoomId: room.id }))
      .toMatch(/Schedule from room|定时发送/);
    expect(renderRoomsPage({ rooms: [room], selectedRoomId: room.id }))
      .toMatch(/Schedule from room|定时发送/);
  });

  it("renders the Chinese quick action label", () => {
    vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify({ locale: "zh-CN" }) } });
    vi.stubGlobal("navigator", { language: "zh-CN" });
    try {
      expect(renderRooms({ rooms: [room], selectedRoomId: room.id })).toContain("定时发送");
      expect(renderRoomsPage({ rooms: [room], selectedRoomId: room.id })).toContain("定时发送");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("disables the redesigned quick action while offline", () => {
    vi.stubGlobal("navigator", { language: "en-US" });
    try {
      const html = renderRoomsPage({ rooms: [room], selectedRoomId: room.id }, () => {}, { online: false });
      expect(html).toMatch(/<button[^>]*title="Room changes are unavailable while the hub is offline or asleep\."[^>]*disabled=""[^>]*>.*Schedule from room/s);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("closes the legacy schedule dialog when the selected room changes", async () => {
    const ui = await keyboardHost();
    prepareScheduleDialogHost(ui);
    const rooms = [room, { ...room, id: "review", title: "Review" }];
    const props: RoomsViewProps = {
      rooms,
      selectedRoomId: room.id,
      onSelectRoom: () => {},
      messages: [],
      deliveries: [],
      peers: [],
      sessions: [],
      liveStreams: {},
      recentWorkRecords: {},
      approvalAlerts: [],
      paused: false,
      onUpdateRoom: async () => {},
      onDeleteRoom: async () => {},
    };
    await ui.render(<PreferencesProvider><UiTooltipProvider><RoomsView {...props} /></UiTooltipProvider></PreferencesProvider>);
    await ui.click("Schedule from room");
    expect(ui.role("dialog")).toHaveLength(1);
    await ui.render(<PreferencesProvider><UiTooltipProvider>
      <RoomsView {...props} selectedRoomId="review" />
    </UiTooltipProvider></PreferencesProvider>);
    expect(ui.role("dialog")).toHaveLength(0);
  });

  it("opens the dialog with the selected room prefilled", async () => {
    const ui = await keyboardHost();
    prepareScheduleDialogHost(ui);
    await ui.render(
      <PreferencesProvider>
        <UiTooltipProvider>
          <RoomsView
            {...({
              rooms: [{ ...room, members: ["alice", "bob"], peer_sessions: { alice: "pinned-session" } }],
              selectedRoomId: room.id,
              onSelectRoom: () => {},
              messages: [],
              deliveries: [],
              peers: [],
              sessions: [],
              liveStreams: {},
              recentWorkRecords: {},
              approvalAlerts: [],
              paused: false,
              onUpdateRoom: async () => {},
              onDeleteRoom: async () => {},
            } satisfies RoomsViewProps)}
          />
        </UiTooltipProvider>
      </PreferencesProvider>,
    );

    await ui.click("Schedule from room");
    expect(ui.role("dialog")).toHaveLength(1);
    expect(ui.container.textContent).not.toContain("human");
  });

  it("passes the schedule payload through and offers a schedules action after creation", async () => {
    const ui = await keyboardHost();
    prepareScheduleDialogHost(ui);
    const onCreateSchedule = vi.fn(async (_body: CreateScheduleRequest) => ({ id: "schedule-1" } as ScheduledTask));
    const onOpenSchedule = vi.fn();
    await ui.render(
      <PreferencesProvider>
        <UiTooltipProvider>
          <RoomsView
            {...({
              rooms: [room],
              selectedRoomId: room.id,
              onSelectRoom: () => {},
              messages: [],
              deliveries: [],
              peers: [],
              sessions: [],
              liveStreams: {},
              recentWorkRecords: {},
              approvalAlerts: [],
              paused: false,
              onUpdateRoom: async () => {},
              onDeleteRoom: async () => {},
              onCreateSchedule,
              onOpenSchedule,
            } satisfies RoomsViewProps)}
          />
        </UiTooltipProvider>
      </PreferencesProvider>,
    );
    await ui.click("Schedule from room");
    await fillAndSubmitSchedule(ui, "Planning follow-up", "Review the planning room");
    expect(onCreateSchedule).toHaveBeenCalledWith({
      name: "Planning follow-up",
      prompt: "Review the planning room",
      enabled: true,
      trigger: { kind: "cron", expr: "0 9 * * *", timezone: "local" },
      room_mode: "reuse_bound_room",
      room_id: room.id,
      default_cwd: room.default_cwd,
      targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
    });
    expect(ui.container.textContent).toContain("Scheduled task created.");
    await ui.click("View schedules");
    expect(onOpenSchedule).toHaveBeenCalledWith("schedule-1");
  });

  it("uses api.createSchedule when no creation callback is supplied", async () => {
    const ui = await keyboardHost();
    prepareScheduleDialogHost(ui);
    const createSchedule = vi.spyOn(api, "createSchedule").mockResolvedValue({ id: "schedule-2" } as ScheduledTask);
    await ui.render(
      <PreferencesProvider>
        <UiTooltipProvider>
          <RoomsView
            {...({
              rooms: [room],
              selectedRoomId: room.id,
              onSelectRoom: () => {},
              messages: [],
              deliveries: [],
              peers: [],
              sessions: [],
              liveStreams: {},
              recentWorkRecords: {},
              approvalAlerts: [],
              paused: false,
              onUpdateRoom: async () => {},
              onDeleteRoom: async () => {},
            } satisfies RoomsViewProps)}
          />
        </UiTooltipProvider>
      </PreferencesProvider>,
    );
    await ui.click("Schedule from room");
    await fillAndSubmitSchedule(ui, "Default path", "Use the API");
    expect(createSchedule).toHaveBeenCalledWith({
      name: "Default path",
      prompt: "Use the API",
      enabled: true,
      trigger: { kind: "cron", expr: "0 9 * * *", timezone: "local" },
      targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
      room_mode: "reuse_bound_room",
      room_id: room.id,
      default_cwd: room.default_cwd,
    });
    expect(ui.container.textContent).toContain("Scheduled task created.");
    expect(ui.button("View schedules")).toBeUndefined();
  });

  it("creates from the redesigned room page and navigates to the created schedule", async () => {
    const ui = await keyboardHost();
    prepareScheduleDialogHost(ui);
    const navigate = vi.fn();
    const onCreateSchedule = vi.fn(async (_body: CreateScheduleRequest) => ({ id: "schedule-page" } as ScheduledTask));
    await ui.render(
      <PreferencesProvider>
        <DesktopProvider value={{
          scopeId: 2,
          route: { tab: "rooms" },
          navigate,
          subscribeWs: () => () => {},
          online: true,
          paused: false,
          sleeping: false,
        }}>
          <RoomsPage
            rooms={[room]}
            selectedRoomId={room.id}
            onSelectRoom={() => {}}
            store={createRoomStore()}
            messages={[]}
            deliveries={[]}
            peers={[]}
            sessions={[]}
            peerAvatars={{}}
            approvalAlerts={[]}
            paused={false}
            onUpdateRoom={async () => {}}
            onDeleteRoom={async () => {}}
            onCreateSchedule={onCreateSchedule}
          />
        </DesktopProvider>
      </PreferencesProvider>,
    );
    await ui.click("Schedule from room");
    await fillAndSubmitSchedule(ui, "Page task", "Send from the room page");
    expect(onCreateSchedule).toHaveBeenCalledWith({
      name: "Page task",
      prompt: "Send from the room page",
      enabled: true,
      trigger: { kind: "cron", expr: "0 9 * * *", timezone: "local" },
      targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
      room_mode: "reuse_bound_room",
      room_id: room.id,
      default_cwd: room.default_cwd,
    });
    await ui.click("View schedules");
    expect(navigate).toHaveBeenCalledWith({ tab: "schedules", scheduleId: "schedule-page" });
  });
});
