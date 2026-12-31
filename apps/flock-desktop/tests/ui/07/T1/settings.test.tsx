import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { renderToStaticMarkup } from "react-dom/server";
import type { ComponentProps } from "react";
import { expect, test, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { SettingsCenter } from "../../../../src/app/SettingsCenter";
import { SettingsView } from "../../../../src/components/SettingsView";
import { SettingsPage, formatUpdateBytes, getSettingsMessages } from "../../../../src/features/settings";
import { getMessages } from "../../../../src/i18n";
import { PREFERENCES_STORAGE_KEY } from "../../../../src/preferences";

function renderPage(props: ComponentProps<typeof SettingsPage> = {}) {
  return renderToStaticMarkup(
    <PreferencesProvider>
      <SettingsPage inDesktop {...props} />
    </PreferencesProvider>
  );
}

test("both desktop settings entries expose the local database without web controls", () => {
  const legacy = (inDesktop: boolean) => renderToStaticMarkup(
    <PreferencesProvider><SettingsView inDesktop={inDesktop} /></PreferencesProvider>
  );
  for (const page of [renderPage(), legacy(true)]) {
    expect(page).toContain('aria-labelledby="settings-database-title"');
    expect(page).toContain("flock.db");
  }
  for (const page of [renderPage({ inDesktop: false }), legacy(false)]) {
    expect(page).not.toContain("settings-database-title");
  }
});

test("legacy settings hide controls without a runtime implementation", () => {
  const html = renderToStaticMarkup(<PreferencesProvider><SettingsView inDesktop /></PreferencesProvider>);
  expect(html).not.toMatch(/settings-(prevent-sleep|keep-menubar|auto-updates)|Cmd\+Enter/);
});

test("formats update sizes without losing the zero or unknown state", () => {
  expect(formatUpdateBytes()).toBe("");
  expect(formatUpdateBytes(0)).toBe("");
  expect(formatUpdateBytes(12 * 1024)).toBe("12.0 KB");
  expect(formatUpdateBytes(2 * 1024 * 1024)).toBe("2.00 MiB");
});

test("settings messages keep a bilingual reset confirmation", () => {
  expect(getSettingsMessages("en").resetConfirm).toBe("Reset settings");
  expect(getSettingsMessages("zh-CN").resetConfirm).toBe("恢复设置");
  expect(getSettingsMessages("en").resetDescription).not.toBe(getSettingsMessages("zh-CN").resetDescription);
});

test("the page exposes exact update and power failures", () => {
  const html = renderPage({
    updateError: "checksum verification failed",
    powerError: "daemon rejected the sleep configuration",
  });
  expect(html).toContain("checksum verification failed");
  expect(html).toContain("daemon rejected the sleep configuration");
  expect(html).toContain('role="alert"');
});

test("a simulated update keeps its version, asset, notes and progress visible", () => {
  const html = renderPage({
    currentVersion: "0.3.7",
    updateInfo: {
      currentVersion: "0.3.7",
      latestVersion: "0.3.8",
      hasUpdate: true,
      releaseUrl: "https://github.com/CC19990113/flock/releases/tag/v0.3.8",
      notes: "Synthetic release notes",
      assetName: "Flock-Desktop-synthetic.msi",
      assetSize: 2 * 1024 * 1024,
      downloadUrl: "https://example.invalid/download",
      sha256Url: "https://example.invalid/SHA256SUMS.txt",
      canInstallInApp: true,
    },
    installingUpdate: true,
    updateProgress: {
      stage: "downloading",
      downloadedBytes: 1,
      totalBytes: 2 * 1024 * 1024,
      percent: 35,
      message: "Synthetic download",
    },
  });
  expect(html).toContain("0.3.8");
  expect(html).toContain("Flock-Desktop-synthetic.msi");
  expect(html).toMatch(/Downloading update|正在下载更新/);
  expect(html).not.toContain("Synthetic download");
  expect(html).toContain("35%");
  expect(html).toMatch(/Show Release Notes|查看更新说明/);
});

test("the reset action is rendered as a button and the preview references live theme tokens", () => {
  const html = renderPage();
  expect(html).toMatch(/Reset to Defaults|恢复默认设置/);
  expect(html).toMatch(/Software Update|应用更新/);
  expect(html).toMatch(/Interface Font|界面字体/);

  const css = readFileSync(resolve("src/features/settings/settings.module.css"), "utf8");
  for (const token of ["--bg-canvas", "--bg-sidebar", "--bg-surface", "--text-primary", "--border-subtle", "--accent-primary"]) {
    expect(css).toContain(`var(${token})`);
  }
  expect(css).not.toMatch(/#[0-9a-f]{3,8}/i);
});

const styleIds = ["graphite"] as const;

test.each(styleIds)("scopes each preview independently with %s selected", uiStyle => {
  const copy = getMessages("en").settings;
  for (const theme of ["light", "dark"] as const) {
    const stored = JSON.stringify({ uiStyle, theme, locale: "en" });
    vi.stubGlobal("window", {
      localStorage: { getItem: (key: string) => key === PREFERENCES_STORAGE_KEY ? stored : null },
    });
    const html = renderPage();
    const buttons = html.match(/<button\b[^>]*>[\s\S]*?<\/button>/g) ?? [];
    const scopes = (label: string) => {
      const option = buttons.find(button => button.includes(`>${label}<`) && button.includes("data-layout="));
      expect(option, label).toBeDefined();
      expect(option).not.toMatch(/^<button\b[^>]*data-(ui-style|theme)=/);
      return Array.from(option!.matchAll(/<div\b[^>]*data-layout=[^>]*>/g), ([tag]) => [
        tag.match(/data-ui-style="([^"]+)"/)?.[1],
        tag.match(/data-theme="([^"]+)"/)?.[1],
      ]);
    };

    for (const candidate of styleIds) {
      expect(scopes(copy.uiStyles[candidate].name)).toEqual([[candidate, theme]]);
    }
    expect(scopes(copy.themeNames.light)).toEqual([[uiStyle, "light"]]);
    expect(scopes(copy.themeNames.dark)).toEqual([[uiStyle, "dark"]]);
    expect(scopes(copy.themeNames.system)).toEqual([[uiStyle, "light"], [uiStyle, "dark"]]);
  }
});

test("legacy settings entry stays inside the shell landmark", () => {
  const html = renderToStaticMarkup(
    <main id="desktop-content">
      <PreferencesProvider><SettingsView /></PreferencesProvider>
    </main>
  );
  expect((html.match(/<main\b/g) ?? [])).toHaveLength(1);
  expect(html).toContain("overflow-y-auto");
  expect(renderPage()).not.toMatch(/<main\b/);
});

test("both settings pages expose the same localized style editor", () => {
  for (const [locale, title] of [["en", "Custom styles"], ["zh-CN", "自定义样式"]]) {
    vi.stubGlobal("window", {
      localStorage: { getItem: (key: string) => key === PREFERENCES_STORAGE_KEY ? JSON.stringify({ locale }) : null },
    });
    for (const html of [renderPage(), renderToStaticMarkup(<PreferencesProvider><SettingsView /></PreferencesProvider>)]) {
      expect(html.includes(title)).toBe(true);
      expect(html.includes("JSON")).toBe(true);
    }
  }
});

test.each([[false, false], [true, true]])("settings center guards sleep and unavailable installation (online %s, busy %s)", (online, sleepBusy) => {
  const model = {
    tauriEnv: true, online, sleepBusy, visiblePeers: [], powerError: "Power settings unavailable",
    updateInfo: {
      hasUpdate: true, currentVersion: "1.0", latestVersion: "1.1",
      canInstallInApp: false, releaseUrl: "https://github.com/CC19990113/flock/releases",
    },
    handleOpenExternalUrl: vi.fn(),
  } as unknown as ComponentProps<typeof SettingsCenter>["model"];
  const html = renderToStaticMarkup(
    <PreferencesProvider>
      <SettingsCenter model={model} open section="general" onSectionChange={vi.fn()} onClose={vi.fn()} />
    </PreferencesProvider>,
  );
  expect(html).toContain("Power settings unavailable");
  const sleep = html.match(/role="radiogroup" aria-label="(?:Idle sleep|自动休眠)"[^>]*>(.*?)<\/div>/)?.[1];
  expect(sleep).toContain("disabled");
  expect(sleep).not.toMatch(/<button(?![^>]*disabled)/);
  expect(html).not.toMatch(/Install update|立即更新/);
  expect(html).toContain("GitHub");
});
