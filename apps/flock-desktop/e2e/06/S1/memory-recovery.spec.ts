import { expect, test } from "../../shared/desktop";
import { button, inspect, peerB, rows, sg } from "../../shared/pr7Scenario";
import { peer } from "../../../tests/ui/shared/data";

test("a replacement peer requires explicit selection and retains the open draft", async ({ desktop, page }) => {
  const scenario = await inspect(desktop);
  await button(rows(page), sg.sendToCollabBtn).click();
  const dialog = page.getByRole("dialog", { name: sg.sendDialogTitle });
  const send = button(dialog, sg.sendSubmitBtn);
  const draft = dialog.locator("textarea");
  await draft.fill("Review the selected window");
  await expect(send).toBeEnabled();
  scenario.refresh(scenario.rooms, [peerB]);
  const remaining = dialog.getByRole("group", { name: sg.sendSelectPeersLabel }).getByRole("button");
  await expect(remaining).toHaveCount(1);
  await expect(remaining).toHaveAttribute("aria-pressed", "false");
  await expect(send).toBeDisabled();
  await expect(draft).toHaveValue("Review the selected window");
  await remaining.click();
  await expect(remaining).toHaveAttribute("aria-pressed", "true");
  // The removed recipient remains selected until explicitly dismissed.
  const missing = dialog.getByRole("status").getByRole("button", { name: peer.id + " ×" });
  await expect(missing).toHaveAttribute("aria-pressed", "true");
  await expect(send).toBeDisabled();
  await missing.click();
  await expect(missing).toHaveCount(0);
  await expect(draft).toHaveValue("Review the selected window");
  await expect(send).toBeEnabled();
  expect(scenario.sent).toEqual([]);
  await send.click();
  await expect(dialog).toHaveCount(0);
  expect(scenario.sent).toHaveLength(1);
  expect(scenario.sent[0].body.targets).toEqual([{ peer_id: peerB.id, session_strategy: { kind: "auto" } }]);
  expect(scenario.sent[0].body.content).toContain("Review the selected window");
});
