import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { PreferencesProvider } from "../../src/PreferencesContext";
import { getMessages } from "../../src/i18n";
import { NAV_TABS } from "../../src/contracts/desktop";
import {
  buildSigningSecretPatch,
  copyTextToClipboard,
  formatHeadersText,
  parseHeadersText,
  WebhooksView,
} from "../../src/components/WebhooksView";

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

  it("rejects malformed custom header lines instead of dropping them", () => {
    expect(() => parseHeadersText("X-Env=ci\n\ninvalid-line\nX-Team=core=1\n")).toThrow(
      /must contain an equals sign/i
    );
  });

  it("parses and formats valid custom header key=value lines cleanly", () => {
    const parsed = parseHeadersText("X-Env=ci\nX-Team=core=1\n");
    expect(parsed).toEqual({ "X-Env": "ci", "X-Team": "core=1" });
    expect(formatHeadersText({ "X-Env": "ci", "X-Source": "flock" })).toBe(
      "X-Env=ci\nX-Source=flock"
    );
  });

  it("matches backend custom header validation rules", () => {
    expect(() => parseHeadersText(" X-Demo=alpha")).toThrow(/surrounding whitespace/i);
    expect(() => parseHeadersText("X-Demo =alpha")).toThrow(/surrounding whitespace/i);
    expect(() => parseHeadersText("X Demo=alpha")).toThrow(/invalid custom header name/i);
    expect(() => parseHeadersText("X-Demo=bad\0value")).toThrow(/control characters/i);
    expect(() => parseHeadersText("X-Demo=alpha\nx-demo=beta")).toThrow(/duplicate/i);
    expect(() => parseHeadersText("user-agent=demo")).toThrow(/reserved header/i);

    const tooManyHeaders = Array.from({ length: 33 }, (_, index) => `X-Demo-${index}=alpha`).join("\n");
    expect(() => parseHeadersText(tooManyHeaders)).toThrow(/max 32/i);
  });

  it("encodes signing material keep, replace, and clear states safely", () => {
    expect(buildSigningSecretPatch(undefined, "replace", " demo-hmac-phrase ")).toEqual({
      signing_secret: "demo-hmac-phrase",
    });
    expect(buildSigningSecretPatch(undefined, "replace", "  ")).toEqual({});
    expect(buildSigningSecretPatch("hook-1", "keep", "")).toEqual({});
    expect(buildSigningSecretPatch("hook-1", "clear", "")).toEqual({ signing_secret: "" });
    expect(buildSigningSecretPatch("hook-1", "replace", " demo-hmac-phrase ")).toEqual({
      signing_secret: "demo-hmac-phrase",
    });
    expect(() => buildSigningSecretPatch("hook-1", "replace", "  ")).toThrow(/cannot be empty/i);
  });

  it("reports clipboard success, missing API, and rejected writes", async () => {
    const writes: string[] = [];
    await expect(
      copyTextToClipboard("demo-hmac-phrase", { writeText: async (value) => writes.push(value) })
    ).resolves.toBeUndefined();
    expect(writes).toEqual(["demo-hmac-phrase"]);
    await expect(copyTextToClipboard("demo-hmac-phrase", null)).rejects.toThrow(/unavailable/i);
    await expect(
      copyTextToClipboard("demo-hmac-phrase", {
        writeText: async () => {
          throw new Error("write rejected");
        },
      })
    ).rejects.toThrow("write rejected");
  });
});
