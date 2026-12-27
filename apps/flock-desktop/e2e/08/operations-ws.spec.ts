import { command, commandPage } from "../../tests/ui/shared/data";
import { expect, test } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";
import { operations } from "./operations";

// Diagnostic for the shared controller. The additional listener observes only synthetic ids.
// The application still opens and handles the only socket. No messages are injected in the page.
for (const pace of ["paced", "burst"]) {
  test("08c operations WS " + pace + " preserves all six received log ids", async ({ desktop, page }, info) => {
    const get = "GET /api/v1/logs/commands";
    desktop.http.set(get, url => ({ json: commandPage(url.searchParams, 0) }));
    await page.addInitScript(() => {
      const received: number[] = [];
      Object.assign(window, { observedLogSequences: received });
      window.WebSocket = new Proxy(window.WebSocket, {
        construct(Target, args) {
          const socket = Reflect.construct(Target, args) as WebSocket;
          socket.addEventListener("message", frame => {
            const event = JSON.parse(String(frame.data));
            if (event.type === "command_logged") received.push(event.payload.seq);
          });
          return socket;
        },
      });
    });
    await desktop.open();
    const ready = page.waitForResponse(r => r.url().includes("/api/v1/logs/commands"));
    await visit(page, "logs");
    await (await ready).finished();
    await settle(page);
    const rows = page.getByRole("main").locator(operations ? '[role="option"]' : ".logs-row");
    await expect(rows).toHaveCount(0);
    const sent = [51, 52, 53, 54, 55, 56];
    for (const seq of sent) {
      desktop.send({ type: "command_logged", payload: command(seq) });
      if (pace === "paced") await expect(rows.first()).toContainText("#" + seq);
    }
    await expect(rows.first()).toContainText("#56");
    await settle(page);
    const received = await page.evaluate(() => Reflect.get(window, "observedLogSequences"));
    const shown = (await rows.allTextContents()).map(s => Number(s.match(/#(\d+)/)?.[1]));
    const reads = desktop.requests.filter(key => key === get).length;
    await info.attach("wire-" + pace, { body: JSON.stringify({ sent, received, shown, reads,
      opens: desktop.socketOpens, peak: desktop.peakSockets }), contentType: "application/json" });
    expect(received).toEqual(sent);
    expect([reads, desktop.socketOpens, desktop.peakSockets]).toEqual([1, 1, 1]);
    expect(shown).toEqual(sent.slice().reverse());
  });
}
