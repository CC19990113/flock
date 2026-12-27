import { expect, test } from "../../shared/desktop";
import { message } from "../../../tests/ui/shared/data";
import { callA, resultA, text } from "../../../tests/ui/03/R3/cases";

const historyPath = "GET /api/v1/rooms/room-a/messages";
const recordPath = historyPath + "/message-a/work-record";
const fromSession = "source-session";

test.describe("R3 work records", () => {
  test.skip(process.env.VITE_FLOCK_UI_ROOMS !== "1", "Requires the 02c rooms build and the matching test flag");
  test.use({ viewport: { width: 1180, height: 780 } });

  test("history loads on demand, retries, and exposes full length tool output by keyboard", async ({ desktop, page }) => {
    desktop.http.set(historyPath, () => ({ json: { messages: [{ ...message, from_session: fromSession }] } }));
    let attempts = 0;
    const output = "a long line of output\n".repeat(500) + "end of output";
    desktop.http.set(recordPath, () => {
      if (++attempts === 1) return { status: 500, json: { error: "source temporarily offline" } };
      const result = { ...resultA, tool_output: output };
      return { json: { available: true, steps: [text, callA, result, result] } };
    });
    await desktop.open();

    const toggle = page.getByRole("button", { name: /^Work log/ });
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(attempts).toBe(0);
    await toggle.press("Enter");
    await expect(page.getByRole("alert").filter({ hasText: "source temporarily offline" })).toBeVisible();
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    await expect(toggle).toHaveAccessibleName("Work log 2 steps");
    await expect(page.getByText("结果 第二行", { exact: true })).toBeVisible();
    const tool = page.getByRole("button", { name: "read Completed", exact: true });
    await expect(tool).toHaveAttribute("aria-expanded", "false");
    await tool.press("Space");
    const region = page.getByRole("region", { name: "Output", exact: true });
    await expect(region).toHaveText(output);
    expect(await region.evaluate(node => node.scrollHeight > node.clientHeight)).toBe(true);
    await region.focus();
    await expect(region).toBeFocused();
    await toggle.click();
    await expect(region).toBeHidden();
    await toggle.click();
    await expect(region).toBeVisible();
    expect(attempts).toBe(2);
  });

  test("a live step collapses on its first click and keeps its choice through completion", async ({ desktop, page }) => {
    await desktop.open();
    await expect(page.getByText(message.content, { exact: true })).toBeVisible();
    const stream = {
      room_id: message.room_id, peer_id: message.from_peer,
      session_id: fromSession, message_id: "request", delta: "",
    };
    desktop.send({ type: "stream_delta", payload: {
      ...stream, kind: "tool_call", call_id: "a", tool_name: "read", tool_input: "a.txt",
    } });
    const tool = page.getByRole("button", { name: /^read / });
    const input = page.getByRole("region", { name: "Input", exact: true });
    await expect(tool).toHaveAttribute("aria-expanded", "true");
    await expect(input).toHaveText("a.txt");
    await tool.click();
    await expect(tool).toHaveAttribute("aria-expanded", "false");
    await expect(input).toBeHidden();
    desktop.send({ type: "stream_delta", payload: {
      ...stream, kind: "tool_result", call_id: "a", tool_output: "done",
    } });
    await expect(tool).toHaveAccessibleName("read Completed");
    await expect(tool).toHaveAttribute("aria-expanded", "false");
    await tool.press("Enter");
    desktop.send({ type: "message_created", payload: {
      ...message, id: "final", from_session: fromSession, reply_to: "request",
      created_at: Date.now(), content: "Review finished",
    } });
    await expect(page.getByRole("button", { name: "Work log 1 step" })).toHaveAttribute("aria-expanded", "true");
    await expect(page.getByRole("button", { name: /^Working trace/ })).toHaveCount(0);
    await expect(tool).toHaveAttribute("aria-expanded", "true");
    await expect(page.getByRole("region", { name: "Output", exact: true })).toHaveText("done");
    expect(desktop.requests.some(request => request.endsWith("/work-record"))).toBe(false);
  });
});
