import { renderToStaticMarkup } from "react-dom/server";
import { createMobileControl, MobilePanel } from "../../src/features/mobile";
import type { MobileOnline, MobileUpdate, TrustedMobilePort } from "../../src/features/mobile";
import { expect, it, vi } from "vitest";
import { projectMobile, type MobileProject } from "../../src/features/mobile/project";

function sample(): MobileProject {
  const room = { id: "design", title: "Design" };
  const goal = { room_id: room.id, id: "release", title: "Release", status: "needs_attention" } as const;
  const task = {
    goal_id: goal.id, id: "layout", title: "Layout", status: "needs_input",
    question: "Which layout?", updated_at: 12,
  } as const;
  const approval = {
    room_id: room.id, id: "review", peer_id: "editor", title: "Review layout",
    detail: "Update the cover", kind: "file_change", source: "goal", status: "pending", created_at: 10,
  } as const;
  return {
    room,
    goals: [{ goal, tasks: [task, { ...task, id: "sketch", status: "done" }] }],
    approvals: [approval],
  };
}

it("projects progress and open requests only for the selected room", () => {
  const { room, goals: [{ goal, tasks }], approvals: [approval] } = sample();
  const [question, done] = tasks;
  const board = projectMobile({
    room,
    goals: [
      { goal, tasks: [question, done, { ...question, goal_id: "elsewhere" }] },
      { goal: { ...goal, id: "other", room_id: "other" }, tasks },
    ],
    approvals: [approval, { ...approval, room_id: "other" }, { ...approval, status: "approved" }],
  });
  expect(board.title).toBe(room.title);
  expect(board.goals).toEqual([{ id: goal.id, title: goal.title, status: goal.status, done: 1, total: 2 }]);
  expect(board.items).toMatchObject([
    { target: { kind: "answer", roomId: room.id, goalId: goal.id, taskId: question.id, updatedAt: 12 }, question: question.question },
    { target: { kind: "approve", roomId: room.id, approvalId: approval.id, createdAt: 10 }, title: approval.title },
  ]);
});

it("omits closed, already answered, ambiguous or session-wide requests and extra record fields", () => {
  const { room, goals: [{ goal, tasks: [task] }], approvals: [approval] } = sample();
  const closed = { ...goal, id: "closed", status: "completed" } as const;
  const extra = { ...approval, payload_json: "Internal preview", decision_note: "Internal note" };
  const board = projectMobile({
    room,
    goals: [
      { goal, tasks: [{ ...task, pending_answer: "Done" }, { ...task, id: "blank", question: "  " }] },
      { goal: closed, tasks: [{ ...task, goal_id: closed.id }] },
    ],
    approvals: [
      extra, { ...approval, id: "old", resolved_at: 11 }, { ...approval, id: "broad", scope: "session" },
      { ...approval, id: "expired", status: "expired" },
    ],
  });
  expect(board.items).toHaveLength(1);
  expect(JSON.stringify(board)).not.toContain("Internal");
  expect(projectMobile({ ...sample(), room: { ...room, archived: true } }).items).toEqual([]);
});

it("renders a localized read-only phone panel and cannot submit without a trusted port", async () => {
  const control = createMobileControl({ project: sample() });
  for (const [locale, expected] of [["en", "Read only"], ["zh-CN", "只读"]] as const) {
    const html = renderToStaticMarkup(<MobilePanel control={control} locale={locale} />);
    for (const label of [expected, "Design", "Release", "1 / 2", "Which layout?", "Update the cover"]) {
      expect(html).toContain(label);
    }
    expect(html).toContain("<progress");
    expect(html).not.toMatch(/<button|<textarea/);
    expect(html).toContain(locale === "en" ? "Needs attention" : "需要关注");
  }
  const [question, approval] = control.getSnapshot().board!.items;
  expect(await control.answer(question, "Compact")).toBe("denied");
  expect(await control.approve(approval)).toBe("denied");
});

function online(project = sample()): MobileOnline {
  return {
    state: "online", project, revision: 1, expiresAt: Date.now() + 60_000,
    grants: projectMobile(project).items.map(item => ({ target: item.target, expiresAt: Date.now() + 30_000 })),
  };
}

function desktop(initial: MobileUpdate = online()) {
  let current = initial;
  const listeners = new Set<() => void>();
  const commit = vi.fn<TrustedMobilePort["commit"]>().mockResolvedValue("applied");
  const port: TrustedMobilePort = {
    read: () => current,
    subscribe(listener) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    commit,
  };
  return {
    port, commit,
    publish(next: MobileUpdate) {
      current = next;
      listeners.forEach(listener => listener());
    },
    connect: () => createMobileControl({ roomId: "design", port }),
  };
}

it("hides the board without live read access and clears it when desktop revokes access", async () => {
  const remote = desktop({ state: "unauthorized" });
  const control = remote.connect();
  const notify = vi.fn();
  const unsubscribe = control.subscribe(notify);
  expect(control.getSnapshot().board).toBeNull();
  remote.publish(online());
  const [question, approval] = control.getSnapshot().board!.items;
  remote.publish({ state: "revoked" });
  expect(control.getSnapshot()).toMatchObject({ board: null, status: "revoked" });
  expect(notify).toHaveBeenCalledTimes(2);
  expect(await control.answer(question, "Compact")).toBe("denied");
  expect(await control.approve(approval)).toBe("denied");
  expect(renderToStaticMarkup(<MobilePanel control={control} locale="zh-CN" />)).not.toContain("Design");
  expect(remote.commit).not.toHaveBeenCalled();
  unsubscribe();
});

it("rejects the wrong room and expires read access even when the desktop sends no events", () => {
  const other = desktop(online({ ...sample(), room: { id: "other", title: "Other" } }));
  expect(other.connect().getSnapshot().board).toBeNull();
  vi.useFakeTimers();
  try {
    const remote = desktop({ ...online(), expiresAt: Date.now() + 20 });
    const control = remote.connect();
    const stop = control.subscribe(() => {});
    expect(control.getSnapshot().board).not.toBeNull();
    vi.advanceTimersByTime(20);
    expect(control.getSnapshot()).toMatchObject({ status: "expired", board: null });
    stop();
    expect(vi.getTimerCount()).toBe(0);
    const malformed = desktop({ ...online(), expiresAt: NaN });
    expect(malformed.connect().getSnapshot().board).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it("only replies to the granted task, trims the text and bounds a single answer to 500 characters", async () => {
  const update = online();
  const remote = desktop({ ...update, grants: update.grants.slice(0, 1) });
  const control = remote.connect();
  const [question, approval] = control.getSnapshot().board!.items;
  expect(await control.answer(approval, "Compact")).toBe("denied");
  expect(await control.approve(question)).toBe("denied");
  expect(await control.approve(approval)).toBe("denied");
  for (const text of ["   ", "a".repeat(501)]) expect(await control.answer(question, text)).toBe("invalid");
  expect(remote.commit).not.toHaveBeenCalled();
  const reply = "好".repeat(500);
  expect(await control.answer(question, " " + reply + " ")).toBe("applied");
  expect(remote.commit.mock.calls).toEqual([[{
    revision: 1, target: question.target, request: { action: "answer", task_id: "layout", text: reply },
  }]]);
});

it("binds approval to the exact displayed request and emits only an approve-once decision", async () => {
  const update = online();
  const remote = desktop({ ...update, grants: update.grants.slice(1) });
  const control = remote.connect();
  const [question, approval] = control.getSnapshot().board!.items;
  expect(await control.answer(question, "Compact")).toBe("denied");
  expect(await control.approve({ ...approval, title: "Different request" })).toBe("denied");
  expect(await control.approve(approval)).toBe("applied");
  expect(remote.commit.mock.calls).toEqual([[{
    revision: 1, target: { kind: "approve", roomId: "design", approvalId: "review", createdAt: 10 },
    request: { decision: "approve", scope: "once" },
  }]]);
});

it("checks exact grants, trusted deadlines and request freshness again at the point of use", async () => {
  const update = online();
  const [question, approval] = update.grants;
  const wrongScope = [
    { ...question, target: { ...question.target, roomId: "other" } },
    { ...question, target: { ...question.target, goalId: "other" } },
    { ...question, target: { ...question.target, updatedAt: 13 } },
    { ...approval, target: { ...approval.target, approvalId: "other" } },
    { ...approval, target: { ...approval.target, createdAt: 11 } },
    { ...approval, expiresAt: NaN },
  ];
  const remote = desktop({ ...update, grants: wrongScope });
  const control = remote.connect();
  const [task, review] = control.getSnapshot().board!.items;
  expect(await control.answer(task, "Compact")).toBe("denied");
  expect(await control.approve(review)).toBe("denied");
  remote.publish(update);
  const live = remote.connect();
  const item = live.getSnapshot().board!.items[1];
  const { project } = update;
  // A changed instruction cannot use the old confirmation, even on a broken revision feed.
  remote.publish({
    ...update, project: { ...project, approvals: [{ ...project.approvals[0], detail: "Different change" }] },
  });
  expect(await live.approve(item)).toBe("stale");
  expect(live.getSnapshot().board).toBeNull();
  remote.publish({ ...update, revision: 2 });
  expect(await live.approve(item)).toBe("denied");
  expect(remote.commit).not.toHaveBeenCalled();
});

it("removes only the expired actions while read access is still valid", async () => {
  vi.useFakeTimers();
  try {
    const update = online();
    const remote = desktop(update);
    const control = remote.connect();
    const stop = control.subscribe(() => {});
    expect(control.getSnapshot().allowed?.size).toBe(2);
    vi.advanceTimersByTime(30_000);
    const { board, status, allowed } = control.getSnapshot();
    expect(status).toBe("online");
    expect(allowed?.size).toBe(0);
    expect(await control.approve(board!.items[1])).toBe("denied");
    expect(remote.commit).not.toHaveBeenCalled();
    stop();
  } finally {
    vi.useRealTimers();
  }
});

it("blocks concurrent and repeated decisions until authoritative desktop state replaces the request", async () => {
  const remote = desktop();
  const control = remote.connect();
  const stop = control.subscribe(() => {});
  let finish!: (result: "applied") => void;
  remote.commit.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  const item = control.getSnapshot().board!.items[1];
  const first = control.approve(item);
  const second = control.approve(item);
  expect(remote.commit).toHaveBeenCalledTimes(1);
  expect(await second).toBe("duplicate");
  expect(control.getSnapshot().outcomes?.get(control.getSnapshot().board!.items[1])).toBe("sending");
  finish("applied");
  expect(await first).toBe("applied");
  const confirmed = control.getSnapshot().board!.items[1];
  expect(control.getSnapshot().outcomes?.get(confirmed)).toBe("applied");
  expect(await control.approve(confirmed)).toBe("duplicate");
  remote.publish({ ...online(), revision: 2 });
  expect(await control.approve(control.getSnapshot().board!.items[1])).toBe("duplicate");
  expect(remote.commit).toHaveBeenCalledTimes(1);
  stop();
});

it("never queues offline work or restores access from a stale reconnect or post-revocation snapshot", async () => {
  const initial = online();
  const remote = desktop(initial);
  const control = remote.connect();
  const stop = control.subscribe(() => {});
  const old = control.getSnapshot().board!.items[0];
  remote.publish({ state: "offline" });
  expect(control.getSnapshot().status).toBe("offline");
  expect(await control.answer(old, "Compact")).toBe("denied");
  remote.publish({ ...online(), revision: 3 });
  expect(control.getSnapshot().board).not.toBeNull();
  expect(await control.answer(old, "Compact")).toBe("denied");
  remote.publish(initial);
  expect(control.getSnapshot().board).toBeNull();
  remote.publish({ ...online(), revision: 4 });
  remote.publish({ state: "revoked" });
  remote.publish({ ...online(), revision: 4 });
  expect(control.getSnapshot().board).toBeNull();
  remote.publish({ ...online(), revision: 5 });
  expect(control.getSnapshot().status).toBe("online");
  expect(remote.commit).not.toHaveBeenCalled();
  stop();
});

it("keeps a lost receipt indeterminate across reconnect, then takes the desktop result without replay", async () => {
  const remote = desktop();
  const control = remote.connect();
  const stop = control.subscribe(() => {});
  remote.commit.mockImplementationOnce(async () => {
    remote.publish({ state: "offline" });
    throw new Error("Disconnected");
  });
  const [question] = control.getSnapshot().board!.items;
  expect(await control.answer(question, "Compact")).toBe("unknown");
  expect(control.getSnapshot().board).toBeNull();
  const update = online();
  remote.publish({ ...update, revision: 2 });
  const retry = control.getSnapshot().board!.items[0];
  expect(control.getSnapshot().outcomes?.get(retry)).toBe("unknown");
  expect(await control.answer(retry, "Compact")).toBe("duplicate");
  const { project } = update;
  const [{ goal, tasks }] = project.goals;
  remote.publish({
    ...update, revision: 3,
    project: { ...project, goals: [{ goal, tasks: tasks.map(task => ({ ...task, status: "done" })) }] },
  });
  expect(control.getSnapshot().board!.goals[0].done).toBe(2);
  expect(control.getSnapshot().board!.items).toHaveLength(1);
  expect(remote.commit).toHaveBeenCalledTimes(1);
  stop();
});

it("fails closed on a broken port and never displays transport errors", async () => {
  const remote = desktop();
  const control = remote.connect();
  const stop = control.subscribe(() => {});
  const approval = control.getSnapshot().board!.items[1];
  remote.port.read = () => { throw new Error("Internal details"); };
  expect(await control.approve(approval)).toBe("denied");
  expect(control.getSnapshot().board).toBeNull();
  expect(remote.commit).not.toHaveBeenCalled();
  const html = renderToStaticMarkup(<MobilePanel control={control} locale="en" />);
  expect(html).toContain("Offline");
  expect(html).not.toContain("Internal details");
  stop();
});

it("only shows granted controls, with a bounded reply and a separate one-time confirmation", async () => {
  const remote = desktop();
  const control = remote.connect();
  const stop = control.subscribe(() => {});
  const render = (locale: "en" | "zh-CN") => renderToStaticMarkup(<MobilePanel control={control} locale={locale} />);
  const html = render("en");
  expect(html).toMatch(/<textarea[^>]*maxLength="500"/i);
  expect(html).toContain("Send reply");
  expect(html).toMatch(/<details>.*<summary>Review approval<\/summary>.*Confirm once.*<\/details>/s);
  expect(html).not.toMatch(/approve session|always allow/i);
  expect(render("zh-CN")).toContain("仅批准本次");
  const update = online();
  remote.publish({ ...update, grants: update.grants.slice(1), revision: 2 });
  expect(render("en")).not.toContain("<textarea");
  expect(render("en")).toContain("Review approval");
  remote.commit.mockResolvedValueOnce("denied");
  expect(await control.approve(control.getSnapshot().board!.items[1])).toBe("denied");
  expect(render("en")).toContain("Desktop denied this request");
  expect(render("en")).not.toContain("Review approval");
  remote.publish({ ...update, revision: 3, grants: [] });
  expect(render("zh-CN")).not.toMatch(/<button|<textarea/);
  stop();
});

it("fails closed for duplicate request identities, duplicate grants and missing approval details", async () => {
  const { approvals: [approval], ...rest } = sample();
  const base = online();
  const [answer, approve] = base.grants;
  const duplicate = desktop({
    ...base,
    project: { ...rest, approvals: [approval, { ...approval, title: "Another change" }] },
    grants: [answer, answer, approve],
  });
  const control = duplicate.connect();
  expect(control.getSnapshot().allowed?.size).toBe(0);
  for (const item of control.getSnapshot().board!.items) {
    expect(await control.approve(item)).toBe("denied");
  }
  expect(duplicate.commit).not.toHaveBeenCalled();
  const blank = desktop({ ...base, project: { ...rest, approvals: [{ ...approval, detail: " " }] } });
  expect(blank.connect().getSnapshot().allowed?.size).toBe(1);
});

it("refreshes immediately on a missed update and discards expired controls before the next click", async () => {
  const remote = desktop();
  const control = remote.connect();
  const first = control.getSnapshot().board!.items[1];
  const next = { ...online(), revision: 2 };
  remote.publish(next);
  expect(await control.approve(first)).toBe("stale");
  expect(control.getSnapshot().revision).toBe(2);
  const second = control.getSnapshot().board!.items[1];
  remote.publish({ ...next, grants: next.grants.map(grant => ({ ...grant, expiresAt: Date.now() - 1 })) });
  expect(await control.approve(second)).toBe("denied");
  expect(control.getSnapshot().allowed?.size).toBe(0);
  expect(remote.commit).not.toHaveBeenCalled();
});

it("syncs one authoritative resolution across two racing clients and reports each receipt", async () => {
  let state = online();
  const remote = desktop(state);
  const left = remote.connect();
  const right = remote.connect();
  const stopLeft = left.subscribe(() => {});
  const stopRight = right.subscribe(() => {});
  let resolutions = 0;
  // Isolated desktop model. Compare and consume in one turn, after both submissions arrive.
  remote.commit.mockImplementation(async command => {
    await Promise.resolve();
    if (state.revision !== command.revision) return "stale";
    const [pending] = state.project.approvals;
    if (command.target.kind !== "approve" || pending.id !== command.target.approvalId ||
        pending.status !== "pending") return "denied";
    resolutions++;
    state = {
      ...state, revision: state.revision + 1,
      project: { ...state.project, approvals: [{ ...pending, status: "approved", resolved_at: 14 }] },
      grants: state.grants.slice(0, 1),
    };
    remote.publish(state);
    return "applied";
  });
  const receipts = await Promise.all([left, right].map(c => c.approve(c.getSnapshot().board!.items[1])));
  expect(receipts).toEqual(["applied", "stale"]);
  expect(resolutions).toBe(1);
  for (const client of [left, right]) {
    expect(client.getSnapshot().board!.items.map(item => item.target.kind)).toEqual(["answer"]);
  }
  expect(renderToStaticMarkup(<MobilePanel control={left} locale="en" />)).toContain("Confirmed by desktop");
  expect(renderToStaticMarkup(<MobilePanel control={right} locale="en" />)).toContain("Request changed");
  stopLeft();
  stopRight();
});

it("does not let an old in-flight receipt overwrite the new connection after revocation", async () => {
  const remote = desktop();
  const control = remote.connect();
  const stop = control.subscribe(() => {});
  let finish!: (result: "applied") => void;
  remote.commit.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  const sent = control.approve(control.getSnapshot().board!.items[1]);
  remote.publish({ state: "revoked" });
  remote.publish({ ...online(), revision: 2 });
  finish("applied");
  await sent;
  const { board, outcomes, notice } = control.getSnapshot();
  expect(notice).toBeUndefined();
  expect(outcomes?.get(board!.items[1])).toBe("unknown");
  expect(await control.approve(board!.items[1])).toBe("duplicate");
  expect(remote.commit).toHaveBeenCalledTimes(1);
  stop();
});

it("does not expose a cached room on remount after silent expiry or loss of access", () => {
  vi.useFakeTimers();
  try {
    const remote = desktop(online());
    const control = remote.connect();
    const stop = control.subscribe(() => {});
    stop();
    const render = () => renderToStaticMarkup(<MobilePanel control={control} locale="en" />);
    vi.advanceTimersByTime(30_000);
    expect(render()).not.toContain("<textarea");
    vi.advanceTimersByTime(30_000);
    expect(render()).not.toContain("Design");
    remote.publish({ ...online(), revision: 2 });
    expect(render()).toContain("Design");
    remote.publish({ state: "revoked" });
    expect(render()).not.toContain("Design");
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});

it("identifies an expired initial read consistently without exposing cached content", () => {
  const remote = desktop({ ...online(), expiresAt: Date.now() - 1 });
  const control = remote.connect();
  expect(control.getSnapshot().status).toBe("expired");
  const stop = control.subscribe(() => {});
  const html = renderToStaticMarkup(<MobilePanel control={control} locale="zh-CN" />);
  expect(html).toContain("授权已过期");
  expect(html).not.toContain("Design");
  stop();
});
