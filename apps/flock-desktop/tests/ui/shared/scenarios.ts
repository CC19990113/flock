export const tabs = [
  "rooms", "goals", "schedules", "sessiongraph", "roster", "federation",
  "harnesses", "mcp", "skills", "logs", "settings",
] as const;

export type Tab = typeof tabs[number];

const windows = [{ width: 900, height: 620 }, { width: 1180, height: 780 }];
export const scenarios = (["zh-CN", "en"] as const).flatMap(locale =>
  (["graphite", "instrument", "ledger"] as const).flatMap(uiStyle =>
    (["light", "dark"] as const).flatMap(theme =>
      windows.map(viewport => ({
        id: [locale, uiStyle, theme, viewport.width].join("-"),
        viewport,
        preferences: { locale, uiStyle, theme, fontSize: "md", density: "comfortable" } as const,
      }))
    )
  )
);
