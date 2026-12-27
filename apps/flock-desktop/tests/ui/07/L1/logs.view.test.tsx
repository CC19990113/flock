import { renderToString } from "react-dom/server";
import { describe, expect, test, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { LogsPage, VirtualLogList } from "../../../../src/features/logs";
import { logEntry } from "./cases";

const dataSource = {
  getCommandLogs: vi.fn(),
  clearCommandLogs: vi.fn(),
  getDaemonLogs: vi.fn(),
};

describe("07/L1 logs view", () => {
  test("renders the page tabs and listbox through the public LogsPage export", () => {
    const html = renderToString(
      <PreferencesProvider>
        <LogsPage online={false} dataSource={dataSource} />
      </PreferencesProvider>,
    );
    expect(html).toContain("role=\"tablist\"");
    expect(html).toContain("role=\"tab\"");
    expect(html).toContain("role=\"listbox\"");
  });

  test("renders only a window of a long row list", () => {
    const rows = Array.from({ length: 600 }, (_, index) => logEntry(index + 1));
    const html = renderToString(
      <VirtualLogList
        rows={rows}
        selectedId={rows[0].id}
        onSelect={() => {}}
        renderRow={(entry) => <span>{entry.id}</span>}
        empty="empty"
        hasMore={false}
        loadingMore={false}
        loadMoreLabel="more"
        onLoadMore={() => {}}
        ariaLabel="logs"
      />,
    );
    expect((html.match(/role=\"option\"/g) ?? []).length).toBeLessThan(600);
    expect(html).toContain("log-1");
    expect(html).not.toContain("log-600");
  });
});
