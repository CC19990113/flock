import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { PreferencesProvider } from "../../src/PreferencesContext";
import { getMessages } from "../../src/i18n";
import { NAV_TABS } from "../../src/contracts/desktop";
import { formatHeadersText, parseHeadersText, WebhooksView } from "../../src/components/WebhooksView";

describe("WebhooksView", () => {
  it("registers webhooks in desktop navigation and i18n bundles", () => {
    expect(NAV_TABS).toContain("webhooks");
    const en = getMessages("en");
    const zh = getMessages("zh-CN");
    expect(en.app.tabs.webhooks.nav).toBe("Webhooks");
    expect(zh.app.tabs.webhooks.nav).toBe("Webhooks");
    expect(en.webhooks.tabOutbound).toBeTruthy();
    expect(zh.webhooks.tabInbound).toBeTruthy();
    expect(en.webhooks.tokenOnceDesc).toMatch(/SHA-256/i);
  });

  it("renders outbound and inbound tabs and delivery log section", () => {
    const html = renderToStaticMarkup(
      <PreferencesProvider>
        <WebhooksView online={false} peers={[]} rooms={[]} />
      </PreferencesProvider>
    );
    expect(html).toContain('role="tablist"');
    expect(html).toMatch(/Outbound|出站推送/);
    expect(html).toMatch(/Inbound|入站触发/);
    expect(html).toMatch(/Recent Deliveries|最近投递记录/);
    expect(html).toMatch(/New Outbound|新建出站 Webhook/);
  });

  it("parses and formats custom header key=value lines cleanly", () => {
    const parsed = parseHeadersText("X-Env=ci\n\ninvalid-line\nX-Team=core=1\n");
    expect(parsed).toEqual({ "X-Env": "ci", "X-Team": "core=1" });
    expect(formatHeadersText({ "X-Env": "ci", "X-Source": "flock" })).toBe(
      "X-Env=ci\nX-Source=flock"
    );
  });
});
