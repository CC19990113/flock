import type { ChatMessage, DeliveryRecord } from "../../src/types";
import { getTimelineV2Labels } from "../../src/features/rooms/timeline/v2/labels";
import { message, peer, room, status } from "../../tests/ui/shared/data";
import { expect, test } from "../shared/desktop";

const peers = [
  { ...peer, id: "lead", display_name: "Coordinator" },
  { ...peer, id: "engineer", display_name: "Engineer" },
  { ...peer, id: "reviewer", display_name: "Reviewer" },
  { ...peer, id: "tests", display_name: "QA Agent" },
  { ...peer, id: "docs", display_name: "Docs Agent" },
];

function turn(id: string, from_peer: string, content: string, offset: number, reply_to?: string): ChatMessage {
  return { ...message, id, from_peer, content, created_at: message.created_at * 1000 + offset * 1000, reply_to };
}

const messages = [
  turn("request", "human", "Prepare the workspace for release.", 0),
  turn("plan", "lead", "Implement the settings panel and review the release plan.", 1, "request"),
  turn("built", "engineer", "The settings panel is ready for review.", 2, "plan"),
  turn("docs-note", "docs", "The release notes now cover the settings panel.", 3),
  turn("verify", "lead", "Check the empty state before it ships.", 4, "built"),
  turn("checked", "engineer", "The empty state is covered by a regression test.", 5, "verify"),
  turn("wrap", "lead", "Run one final QA pass before release.", 6, "checked"),
];

const deliveries: DeliveryRecord[] = [
  {
    id: "review", room_id: room.id, message_id: "wrap", from_peer: "lead", target_peer: "reviewer",
    status: "queued", attempts: 0, session_strategy: { kind: "auto" },
    created_at: messages[6].created_at, updated_at: messages[6].created_at,
  },
  {
    id: "qa", room_id: room.id, message_id: "wrap", from_peer: "lead", target_peer: "tests",
    status: "failed", attempts: 1, session_strategy: { kind: "auto" }, last_error: "QA session is offline.",
    created_at: messages[6].created_at, updated_at: messages[6].created_at,
  },
];

for (const { theme, locale } of [
  { theme: "light", locale: "en" },
  { theme: "dark", locale: "zh-CN" },
] as const) {
  test("room flow shows branches and opens the selected message in " + theme, async ({ desktop, page }, testInfo) => {
    const labels = getTimelineV2Labels(locale);
    desktop.http.set("GET /api/v1/status", () => ({ json: { ...status, peers, peers_online: peers.length } }));
    desktop.http.set("GET /api/v1/peers", () => ({ json: peers }));
    desktop.http.set("GET /api/v1/rooms/room-a/messages", () => ({ json: { messages: [...messages].reverse() } }));
    desktop.http.set("GET /api/v1/deliveries", () => ({ json: deliveries }));
    for (const endpoint of ["schedules", "approvals", "modules"]) {
      desktop.http.set("GET /api/v1/" + endpoint, () => ({ json: [] }));
    }
    desktop.http.set("GET /api/v1/github/reminders", () => ({ json: { items: [] } }));
    desktop.http.set("GET /api/v1/rooms/room-a/usage", () => ({ json: {
      room_id: room.id, message_count: messages.length, input_tokens: 0, output_tokens: 0,
      cache_read_tokens: 0, cache_write_tokens: 0, total_tokens: 0, estimated_count: 0, by_peer: {},
    } }));
    for (const agent of peers) {
      desktop.http.set("GET /api/v1/peers/" + agent.id + "/sessions", () => ({ json: [] }));
      desktop.http.set("GET /api/v1/peers/" + agent.id + "/models", () => ({ json: {
        peer_id: agent.id, harness_kind: agent.harness_kind, supports_model_override: false, models: [],
      } }));
    }
    desktop.native.set("report_frontend", () => null);
    await page.setViewportSize({ width: 1480, height: 940 });
    await desktop.open({ preferences: { theme, locale } });
    await page.locator('[data-view-mode="board"]').click();

    const board = page.locator("[data-room-flow-board]");
    const canvas = board.getByRole("region", { name: labels.board.canvasAria });
    const lead = canvas.getByRole("button", { name: /Coordinator/ });
    const engineer = canvas.getByRole("button", { name: /Engineer/ });
    const first = canvas.getByRole("button", { name: new RegExp(labels.board.firstSpeaker) });
    await expect(canvas.locator("[data-flow-node-id]")).toHaveCount(6);
    await expect(first).toBeInViewport();
    expect((await first.boundingBox())!.x).toBeLessThan((await lead.boundingBox())!.x);
    expect((await lead.boundingBox())!.x).toBeLessThan((await engineer.boundingBox())!.x);
    const review = canvas.getByRole("button", { name: /Reviewer/ });
    const qa = canvas.getByRole("button", { name: /QA Agent/ });
    expect((await review.boundingBox())!.x).toBeCloseTo((await engineer.boundingBox())!.x);
    expect((await qa.boundingBox())!.y).toBeGreaterThan((await review.boundingBox())!.y);
    await expect(review).toHaveAttribute("data-status", "delivering");
    await expect(qa).toHaveAttribute("data-status", "failed");
    const avatar = engineer.locator(".peer-avatar");
    await expect(avatar).toBeVisible();
    expect((await avatar.boundingBox())!.width).toBeGreaterThan(16);

    const leadIndex = await lead.getAttribute("data-node-index");
    const engineerIndex = await engineer.getAttribute("data-node-index");
    const links = [
      canvas.locator('[data-edge-key="' + leadIndex + '->' + engineerIndex + '"] path'),
      canvas.locator('[data-edge-key="' + engineerIndex + '->' + leadIndex + '"] path'),
    ];
    for (const link of links) await expect(link).toHaveAttribute("marker-end", /^url\(/);
    expect(await links[0].getAttribute("d")).not.toBe(await links[1].getAttribute("d"));
    await expect(canvas.locator("[data-edge-count]")).toHaveCount(2);
    await expect(canvas.locator('[data-edge-inferred="true"] path')).toHaveAttribute("stroke-dasharray", "3 5");
    await expect(board.getByText(labels.board.inferredLink, { exact: true })).toBeVisible();

    const screenshot = testInfo.outputPath("room-flow-" + theme + ".png");
    await board.screenshot({ path: screenshot });
    await testInfo.attach("room-flow-" + theme, { path: screenshot, contentType: "image/png" });

    await engineer.focus();
    await expect(board.getByText(new RegExp(labels.board.upstream))).toBeVisible();
    await expect(board.getByText(new RegExp(labels.board.downstream))).toBeVisible();

    await page.setViewportSize({ width: 900, height: 620 });
    const zoom = board.locator("[data-zoom-percent]");
    await board.getByRole("button", { name: labels.board.zoomReset }).click();
    await expect(zoom).toHaveText("100%");
    await board.getByRole("button", { name: labels.board.zoomIn }).click();
    await expect(zoom).toHaveText("115%");
    await board.getByRole("button", { name: labels.board.zoomOut }).click();
    await expect(zoom).toHaveText("100%");
    const bounds = (await canvas.boundingBox())!;
    await page.mouse.move(bounds.x + 12, bounds.y + bounds.height / 2);
    await page.mouse.wheel(0, -90);
    await expect.poll(async () => Number(await zoom.getAttribute("data-zoom-percent"))).toBeGreaterThan(100);
    const beforePan = await canvas.evaluate((el) => el.scrollLeft);
    await page.mouse.move(bounds.x + 38, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.mouse.move(bounds.x + 12, bounds.y + bounds.height / 2, { steps: 4 });
    await page.mouse.up();
    await expect.poll(() => canvas.evaluate((el) => el.scrollLeft)).toBeGreaterThan(beforePan);
    await board.getByRole("button", { name: labels.board.zoomFit }).click();
    await expect.poll(async () => Number(await zoom.getAttribute("data-zoom-percent"))).toBeLessThan(100);

    await engineer.click();
    await expect(page.locator('[data-view-mode="chat"]')).toHaveAttribute("aria-pressed", "true");
    const target = page.locator('[data-message-id="checked"]');
    await expect(target).toHaveAttribute("data-highlighted", "true");
    await expect(target).toBeInViewport();
  });
}
