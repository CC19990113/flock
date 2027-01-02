import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { MessageSquare, Moon, PauseCircle, PlayCircle, Settings, Sun } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
  CommandShortcut,
} from "@/components/ui/command";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/Tooltip";
import { cn } from "@/lib/utils";
import { usePreferences } from "../PreferencesContext";
import { DesktopProvider } from "../runtime";
import flockLogoUrl from "../assets/flock-logo.png";
import { OpenPull, type PullTarget } from "../features/github/intake";
import { OverlayHost } from "./OverlayHost";
import {
  SETTINGS_SECTIONS,
  SettingsCenter,
  SettingsCenterProvider,
  type SettingsSectionId,
  type SettingsSectionRegistry,
} from "./SettingsCenter";
import { StatusBanners } from "./StatusBanners";
import { TitleBar } from "./TitleBar";
import { routes, type ShellProps } from "./routes";
import { ConnectedRoomsWorkspace } from "../features/rooms/ConnectedRoomsWorkspace";
import type { NavTab } from "../contracts/desktop";
import styles from "./shell.module.css";

function tabToSection(tab: NavTab): SettingsSectionId {
  if (tab === "settings") return "general";
  if (tab === "rooms") return "general";
  return tab;
}

function Unlock({ model }: ShellProps) {
  const { t } = usePreferences();
  const [token, setToken] = useState("");
  return (
    <main className={styles.unlock}>
      <form
        className={`flex w-full max-w-sm flex-col gap-3 rounded-2xl border border-border bg-card p-6 text-card-foreground shadow-xl ${styles.unlockForm}`}
        onSubmit={(event) => {
          event.preventDefault();
          if (!token.trim()) return;
          model.unlock(token.trim());
          setToken("");
        }}
      >
        <div className={styles.unlockTitle}>
          <img src={flockLogoUrl} alt="" width={30} height={30} draggable={false} />
          <div>
            <strong>{t.app.webUnlockTitle}</strong>
            <div className="text-xs text-muted-foreground">{t.app.webUnlockHint}</div>
          </div>
        </div>
        <div className="text-xs leading-relaxed text-muted-foreground">{t.app.webUnlockDesc}</div>
        <Input
          type="password"
          className="font-mono"
          autoFocus
          aria-label={t.app.webUnlockTitle}
          placeholder={t.app.webUnlockPlaceholder}
          value={token}
          onChange={(event) => setToken(event.target.value)}
        />
        <Button type="submit" disabled={!token.trim()}>
          {t.app.webUnlockBtn}
        </Button>
      </form>
    </main>
  );
}

function Frame({
  model,
  settingsRegistry,
}: ShellProps & { settingsRegistry?: SettingsSectionRegistry }) {
  const { resolvedLocale, resolvedTheme, setThemeWithTransition } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const [pull, setPull] = useState<PullTarget>();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsSection, setSettingsSection] = useState<SettingsSectionId>("general");
  const [commandOpen, setCommandOpen] = useState(false);
  const [commandQuery, setCommandQuery] = useState("");
  const prevTabRef = useRef<NavTab>(model.activeTab);

  const openSettings = useCallback((section: SettingsSectionId = "general") => {
    setPull(undefined);
    setSettingsSection(section);
    setSettingsOpen(true);
  }, []);

  const openPull = useCallback((target: PullTarget) => {
    setPull(target);
    setSettingsSection("projects");
    setSettingsOpen(true);
  }, []);
  const closeSettings = useCallback(() => {
    setPull(undefined);
    setSettingsOpen(false);
    if (model.activeTab !== "rooms") {
      model.navigate({ tab: "rooms" });
    }
  }, [model]);

  // Open SettingsCenter when navigating away from "rooms"; close it automatically when returning (e.g. Goal -> Open Room).
  useEffect(() => {
    if (model.activeTab !== "rooms") {
      setSettingsSection(tabToSection(model.activeTab));
      setSettingsOpen(true);
    } else if (prevTabRef.current !== "rooms") {
      setSettingsOpen(false);
    }
    prevTabRef.current = model.activeTab;
  }, [model.activeTab]);

  useEffect(() => {
    if (!commandOpen) setCommandQuery("");
  }, [commandOpen]);

  // Global ⌘, shortcut to toggle SettingsCenter.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        (event.metaKey || event.ctrlKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key === ","
      ) {
        event.preventDefault();
        if (settingsOpen) {
          closeSettings();
        } else {
          openSettings(settingsSection);
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [settingsOpen, settingsSection, openSettings, closeSettings]);

  const settingsCtx = useMemo(
    () => ({
      isOpen: settingsOpen,
      activeSection: settingsSection,
      openSettings,
      closeSettings,
      setSection: setSettingsSection,
    }),
    [settingsOpen, settingsSection, openSettings, closeSettings]
  );

  const isApple =
    model.isMacTauri ||
    (typeof navigator !== "undefined" &&
      /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent));
  const settingsShortcut = isApple ? "⌘," : "Ctrl+,";

  const RoomsHome = routes.rooms.Page;
  const usesSidebarGear = RoomsHome === ConnectedRoomsWorkspace;
  const hasUpdate = Boolean(model.updateInfo?.hasUpdate);

  // Filter all rooms (213+) before slicing so CommandDialog finds every room.
  const filteredCommandRooms = useMemo(() => {
    const q = commandQuery.trim().toLowerCase();
    const matched = q
      ? model.rooms.filter((room) =>
          [room.title, room.id, room.default_cwd]
            .filter(Boolean)
            .join(" ")
            .toLowerCase()
            .includes(q)
        )
      : model.rooms;
    return matched.slice(0, 12);
  }, [model.rooms, commandQuery]);

  return (
    <SettingsCenterProvider value={settingsCtx}>
      <TooltipProvider>
        <div
          data-slot="app-shell"
          className={cn(
            "fixed inset-0 flex h-full w-full flex-col overflow-hidden bg-background text-foreground",
            model.isMacTauri && "tauri-overlay"
          )}
        >
          <OpenPull.Provider value={openPull}>
            <TitleBar
              model={model}
              workspace
              onOpenCommand={() => setCommandOpen(true)}
              onOpenProjects={() => openSettings("projects")}
            />
          </OpenPull.Provider>

          <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
            <StatusBanners model={model} />
            <main
              id="desktop-content"
              className="relative flex min-h-0 flex-1 flex-col overflow-hidden"
            >
              <RoomsHome model={model} />
            </main>

            {/* Clean bottom-left Settings entry (hidden when RoomsWorkspace sidebar renders its own gear) */}
            {!usesSidebarGear && (
              <Tooltip>
                <TooltipTrigger asChild>
                  <button
                    type="button"
                    data-slot="settings-launcher"
                    aria-label={zh ? `打开设置中心 (${settingsShortcut})` : `Open Settings (${settingsShortcut})`}
                    onClick={() => openSettings("general")}
                    className={cn(
                      "fixed bottom-3 left-3 z-40 inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-full border border-border bg-card/90 px-2.5 text-xs font-medium text-muted-foreground shadow-sm backdrop-blur-md transition-all outline-none",
                      "hover:border-border/80 hover:bg-secondary hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
                    )}
                  >
                    <span className="relative inline-flex items-center justify-center">
                      <Settings className="size-3.5" />
                      {hasUpdate && (
                        <span
                          aria-hidden="true"
                          className="absolute -top-0.5 -right-0.5 size-1.5 rounded-full bg-primary"
                        />
                      )}
                    </span>
                    <span>{zh ? "设置" : "Settings"}</span>
                  </button>
                </TooltipTrigger>
                <TooltipContent side="right">
                  {zh ? `设置中心 ${settingsShortcut}` : `Settings ${settingsShortcut}`}
                </TooltipContent>
              </Tooltip>
            )}
          </div>

          <SettingsCenter
            model={model}
            open={settingsOpen}
            section={settingsSection}
            pull={pull}
            onSectionChange={openSettings}
            onClose={closeSettings}
            registry={settingsRegistry}
          />

          <CommandDialog
            open={commandOpen}
            onOpenChange={setCommandOpen}
            enableGlobalShortcut
            query={commandQuery}
            onQueryChange={setCommandQuery}
            title={zh ? "Flock 命令面板" : "Flock Command Palette"}
          >
            <CommandInput
              placeholder={
                zh
                  ? "搜索房间、设置项或快捷操作..."
                  : "Search rooms, settings, or actions..."
              }
            />
            <CommandList>
              <CommandEmpty>{zh ? "无匹配结果" : "No results found."}</CommandEmpty>

              {filteredCommandRooms.length > 0 && (
                <CommandGroup heading={zh ? "房间" : "Rooms"}>
                  {filteredCommandRooms.map((room) => (
                    <CommandItem
                      key={room.id}
                      value={room.title || room.id}
                      keywords={["room", room.id, room.default_cwd ?? ""]}
                      onSelect={() => {
                        model.navigate({ tab: "rooms", roomId: room.id });
                        setSettingsOpen(false);
                        setCommandOpen(false);
                      }}
                    >
                      <MessageSquare />
                      <span className="truncate">{room.title || room.id}</span>
                    </CommandItem>
                  ))}
                </CommandGroup>
              )}

              <CommandSeparator />

              <CommandGroup heading={zh ? "设置中心" : "Settings Center"}>
                {SETTINGS_SECTIONS.map((item) => {
                  const Icon = item.icon;
                  return (
                    <CommandItem
                      key={item.id}
                      value={item.label[resolvedLocale]}
                      keywords={item.keywords}
                      onSelect={() => {
                        openSettings(item.id);
                        setCommandOpen(false);
                      }}
                    >
                      <Icon />
                      <span>{item.label[resolvedLocale]}</span>
                      {item.id === "general" && <CommandShortcut>{settingsShortcut}</CommandShortcut>}
                    </CommandItem>
                  );
                })}
              </CommandGroup>

              <CommandSeparator />

              <CommandGroup heading={zh ? "快捷操作" : "Actions"}>
                <CommandItem
                  value={resolvedTheme === "dark" ? "Light theme 浅色模式" : "Dark theme 深色模式"}
                  onSelect={() => {
                    setThemeWithTransition(resolvedTheme === "dark" ? "light" : "dark");
                    setCommandOpen(false);
                  }}
                >
                  {resolvedTheme === "dark" ? <Sun /> : <Moon />}
                  <span>
                    {resolvedTheme === "dark"
                      ? zh ? "切换到浅色模式" : "Switch to light mode"
                      : zh ? "切换到深色模式" : "Switch to dark mode"}
                  </span>
                </CommandItem>
                <CommandItem
                  value={model.paused ? "Resume deliveries 恢复投递" : "Pause deliveries 暂停投递"}
                  onSelect={() => {
                    void model.handleTogglePause();
                    setCommandOpen(false);
                  }}
                >
                  {model.paused ? <PlayCircle /> : <PauseCircle />}
                  <span>
                    {model.paused
                      ? zh ? "恢复消息投递" : "Resume deliveries"
                      : zh ? "暂停消息投递" : "Pause deliveries"}
                  </span>
                </CommandItem>
              </CommandGroup>
            </CommandList>
          </CommandDialog>

          <OverlayHost model={model} />
        </div>
      </TooltipProvider>
    </SettingsCenterProvider>
  );
}

export function AppShell({
  model,
  settingsRegistry,
}: ShellProps & {
  workspace?: boolean;
  settingsRegistry?: SettingsSectionRegistry;
}) {
  return (
    <DesktopProvider value={model.desktop}>
      {model.showWebUnlockCard ? (
        <Unlock model={model} />
      ) : (
        <Frame model={model} settingsRegistry={settingsRegistry} />
      )}
    </DesktopProvider>
  );
}
