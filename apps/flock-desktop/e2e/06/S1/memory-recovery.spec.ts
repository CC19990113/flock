import { expect, test } from "../../shared/desktop";
import { button, inspect, peerB, rows, sg } from "../../shared/pr7Scenario";

test("a replacement peer requires explicit selection and retains the open draft", async ({ desktop, page }) => {
  const scenario = await inspect(desktop);
  await button(rows(page), sg.sendToCollabBtn).click();
  const dialog = page.getByRole("dialog");
  const send = button(dialog, sg.sendSubmitBtn);
  const draft = dialog.locator("textarea");
  await draft.fill("Review the selected window");
  await expect(send).toBeEnabled();
  scenario.refresh(scenario.rooms, [peerB]);
  const remaining = dialog.locator(".gm-send-peer-chip");
  await expect(remaining).toHaveCount(1);
  await expect(remaining).toHaveAttribute("aria-pressed", "false");
  await expect(send).toBeDisabled();
  await expect(draft).toHaveValue("Review the selected window");
  await remaining.click();
  await expect(send).toBeEnabled();
  expect(scenario.sent).toEqual([]);
  await send.click();
  await expect(dialog).toHaveCount(0);
  expect(scenario.sent).toHaveLength(1);
  expect(scenario.sent[0].body.targets).toEqual([{ peer_id: peerB.id, session_strategy: { kind: "auto" } }]);
  expect(scenario.sent[0].body.content).toContain("Review the selected window");
});
