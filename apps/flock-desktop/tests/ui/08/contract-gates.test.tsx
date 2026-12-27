import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { getMessages } from "../../../src/i18n";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { shellMessages } from "../../../src/app/shellMessages";
import { readMessages } from "../../../src/app/messages";
import { uiMessages } from "../../../src/components/ui/messages";
import { RosterPage } from "../../../src/features/roster";
import { settingsMessages } from "../../../src/features/settings";
import { peer } from "../shared/data";
import { assertMessageParity, messageParams } from "../../../src/runtime/locale";
import { AsyncState, DataTable, ProgressBar, Toolbar } from "../../../src/components/ui";

test("all shipped bilingual dictionaries keep identical keys and parameters", () => {
  assertMessageParity(getMessages("zh-CN"), getMessages("en"));
  assertMessageParity(readMessages["zh-CN"], readMessages.en);
  assertMessageParity(shellMessages["zh-CN"], shellMessages.en);
  assertMessageParity(uiMessages["zh-CN"], uiMessages.en);
  assertMessageParity(settingsMessages["zh-CN"], settingsMessages.en);
  expect(messageParams("{count} / {count} {name}")).toEqual(["count", "name"]);
});

test("the public roster entry renders identities from the supplied local snapshot", () => {
  const displayName = "合成节点 " + "Example desktop ".repeat(6).trim();
  const html = renderToStaticMarkup(
    <PreferencesProvider>
      <RosterPage peers={[{ ...peer, display_name: displayName }]}
        onSavePeer={async () => {}} onDeletePeer={async () => {}} />
    </PreferencesProvider>
  );
  expect(html).toContain(displayName);
  expect(html).toContain("@" + peer.id);
});

test("theme layers expose the shared semantic CSS variables", () => {
  const root = resolve("src");
  const tokens = readFileSync(resolve(root, "styles/tokens.css"), "utf8");
  const themes = readFileSync(resolve(root, "styles/themes.css"), "utf8");
  const entry = readFileSync(resolve(root, "styles.css"), "utf8");
  expect(entry).toContain("@layer tokens, themes, base, legacy, primitives;");
  for (const token of [
    "space-4", "space-8", "space-12", "space-16", "space-24",
    "control-height-compact", "control-height-comfortable", "focus-ring",
    "duration-fast", "duration-normal", "duration-reduced",
  ]) expect(tokens + themes).toMatch(new RegExp(`--${token}\\s*:`));
  for (const token of [
    "bg-canvas", "bg-surface", "bg-elevated", "text-primary", "text-secondary",
    "border-subtle", "accent", "accent-primary", "status-success-fg", "status-danger-bg",
  ]) expect(themes).toMatch(new RegExp(`--${token}\\s*:`));
  expect(themes).toContain(":root,");
  for (const style of ["instrument", "ledger"]) {
    for (const theme of ["light", "dark"]) {
      expect(themes).toContain(`[data-ui-style="${style}"][data-theme="${theme}"]`);
    }
  }
});

test("runtime states and common controls expose screen-reader semantics", () => {
  const retry = async () => {};
  const markup = renderToStaticMarkup(
    <PreferencesProvider>
      <Toolbar aria-label="Actions"><button type="button">Retry</button></Toolbar>
      <AsyncState resource={{ status: "error", data: ["kept"], refreshing: false,
          error: new Error("offline"), retry }}>
          {items => <span>{items.join(",")}</span>}
        </AsyncState>
        <ProgressBar aria-label="Sync progress" value={null} />
        <DataTable caption="Peers" columns={[{ id: "id", header: "ID", cell: row => row.id }]}
          rows={[{ id: "observer" }]} rowKey={row => row.id} />
    </PreferencesProvider>
  );
  expect(markup).toContain('role="toolbar"');
  expect(markup).toContain('role="alert"');
  expect(markup).toContain('role="progressbar"');
  expect(markup).not.toContain("aria-valuenow");
  expect(markup).toContain('<table');
  expect(markup).toContain('scope="col"');
  expect(markup).toContain("kept");
  expect(markup).toContain("offline");
});
