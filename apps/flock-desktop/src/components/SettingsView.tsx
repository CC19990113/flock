import React, { useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  ArrowUpCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Compass,
  Download,
  ExternalLink,
  Moon,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  Sun,
} from "lucide-react";
import { isTauriEnv } from "../api";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/Switch";
import {
  formatUpdateBytes,
  type SettingsPageProps,
} from "../features/settings/model";
import {
  failureKind,
  installTarget,
  progressView,
  versionLabel,
} from "../features/settings/model/update";
import {
  getSettingsMessages,
  updateMessages,
} from "../features/settings/messages";
import { useUpdateActions } from "../features/settings/useUpdateActions";
import { DatabaseSection } from "../features/settings/DatabaseSection";
import { fmt } from "../i18n";
import { cn } from "@/lib/utils";
import { StyleEditor } from "../features/settings/StyleEditor";
import { usePreferences } from "../PreferencesContext";
import {
  FONT_FAMILY_STACKS,
  MONO_FAMILY_STACKS,
  type Density,
  type FontFamilyId,
  type FontSizeId,
  type LocaleMode,
  type MonoFamilyId,
  type ThemeMode,
} from "../preferences";

const THEME_OPTIONS: ThemeMode[] = ["light", "dark", "system"];
const FONT_OPTIONS: FontFamilyId[] = ["system", "humanist", "serif", "mono"];
const MONO_OPTIONS: MonoFamilyId[] = ["sf_mono", "jetbrains", "fira", "menlo"];
const SIZE_OPTIONS: FontSizeId[] = ["sm", "md", "lg", "xl"];
const LOCALE_OPTIONS: LocaleMode[] = ["system", "zh-CN", "en"];
const DENSITY_OPTIONS: Density[] = ["comfortable", "compact"];

type SendKeyMode = "enter" | "mod_enter";

interface LocalDesktopSettings {
  sendKey: SendKeyMode;
  preventSleep: boolean;
  keepInMenuBar: boolean;
  autoCheckUpdates: boolean;
}

const LOCAL_SETTINGS_KEY = "flock.desktop.settings.v1";

const DEFAULT_LOCAL_SETTINGS: LocalDesktopSettings = {
  sendKey: "enter",
  preventSleep: false,
  keepInMenuBar: true,
  autoCheckUpdates: true,
};

function loadLocalDesktopSettings(): LocalDesktopSettings {
  if (typeof window === "undefined") return { ...DEFAULT_LOCAL_SETTINGS };
  try {
    const raw = window.localStorage.getItem(LOCAL_SETTINGS_KEY);
    if (!raw) return { ...DEFAULT_LOCAL_SETTINGS };
    const parsed = JSON.parse(raw) as Partial<LocalDesktopSettings>;
    return {
      sendKey: parsed.sendKey === "mod_enter" ? "mod_enter" : "enter",
      preventSleep: Boolean(parsed.preventSleep),
      keepInMenuBar:
        typeof parsed.keepInMenuBar === "boolean"
          ? parsed.keepInMenuBar
          : DEFAULT_LOCAL_SETTINGS.keepInMenuBar,
      autoCheckUpdates:
        typeof parsed.autoCheckUpdates === "boolean"
          ? parsed.autoCheckUpdates
          : DEFAULT_LOCAL_SETTINGS.autoCheckUpdates,
    };
  } catch {
    return { ...DEFAULT_LOCAL_SETTINGS };
  }
}

function saveLocalDesktopSettings(next: LocalDesktopSettings): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(LOCAL_SETTINGS_KEY, JSON.stringify(next));
  } catch {
    // Ignore storage quota or private-mode failures
  }
}

const LOCAL_COPY = {
  "zh-CN": {
    pageTitle: "常规",
    pageSubtitle: "配置外观主题、对话输入、应用行为、字体排版与版本更新。",
    groupGeneral: "常规",
    groupAppearance: "外观",
    groupComposer: "输入框",
    groupApp: "应用",
    groupPower: "电源与休眠",
    groupVersion: "版本与更新",
    groupTypography: "字体与字号",
    groupMaintenance: "隐私与维护",
    densityLabel: "界面密度",
    densityDesc: "控制列表、卡片和控件的留白节奏。",
    densityComfortable: "舒适",
    densityCompact: "紧凑",
    motionLabel: "减少动态效果",
    motionDesc: "降低视图切换与状态过渡动画强度。",
    sendMessageLabel: "发送消息",
    sendMessageDesc: "选择在对话输入框中用于发送消息的快捷键。",
    sendEnter: "Enter",
    sendModEnter: "Cmd+Enter",
    preventSleepLabel: "防止休眠",
    preventSleepDesc: "在应用运行期间偏好保持计算机唤醒。",
    keepMenuBarLabel: "保留在菜单栏中",
    keepMenuBarDesc: "关闭所有窗口后，让应用保持在后台运行并可通过菜单栏访问。",
    autoCheckUpdatesLabel: "自动检查更新",
    autoCheckUpdatesDesc: "有新版本可用时，自动提示您重启应用。",
    powerIdleLabel: "空闲自动休眠",
    previewUser: "帮我检查一下 Rooms 界面的深色对比度",
    previewCode: "contrast(muted, card) >= 5.5:1",
    themeLight: "浅色",
    themeDark: "深色",
    themeSystem: "跟随系统",
    versionLabel: "当前版本",
  },
  en: {
    pageTitle: "General",
    pageSubtitle:
      "Configure appearance, composer input, app behavior, typography, and updates.",
    groupGeneral: "General",
    groupAppearance: "Appearance",
    groupComposer: "Composer",
    groupApp: "Application",
    groupPower: "Power & Hibernation",
    groupVersion: "Version & Updates",
    groupTypography: "Typography",
    groupMaintenance: "Privacy & Maintenance",
    densityLabel: "Density",
    densityDesc: "Adjust spacing across lists, cards, and controls.",
    densityComfortable: "Comfortable",
    densityCompact: "Compact",
    motionLabel: "Reduce motion",
    motionDesc: "Minimize transitions and animated state changes.",
    sendMessageLabel: "Send message",
    sendMessageDesc:
      "Choose which keyboard shortcut sends a message in the composer.",
    sendEnter: "Enter",
    sendModEnter: "Cmd+Enter",
    preventSleepLabel: "Prevent sleep",
    preventSleepDesc:
      "Prefer keeping the computer awake while Flock Desktop is running.",
    keepMenuBarLabel: "Keep in menu bar",
    keepMenuBarDesc:
      "Keep running in the background and accessible from the menu bar after closing windows.",
    autoCheckUpdatesLabel: "Automatically check for updates",
    autoCheckUpdatesDesc:
      "Prompt you to restart when a new desktop release is available.",
    powerIdleLabel: "Idle hibernation",
    previewUser: "Check dark-mode contrast on the Rooms view",
    previewCode: "contrast(muted, card) >= 5.5:1",
    themeLight: "Light",
    themeDark: "Dark",
    themeSystem: "System",
    versionLabel: "Current version",
  },
} as const;

const PREVIEW_PALETTES = {
  light: {
    bg: "#f6f7fb",
    sidebar: "#eef0f8",
    card: "#ffffff",
    line: "rgba(30,41,90,0.14)",
    lineSoft: "rgba(30,41,90,0.08)",
    accent: "#4353dd",
    accentSoft: "rgba(67,83,221,0.14)",
    dot: "#22c55e",
  },
  dark: {
    bg: "#090b14",
    sidebar: "#0f1324",
    card: "#151a30",
    line: "rgba(148,163,255,0.22)",
    lineSoft: "rgba(148,163,255,0.12)",
    accent: "#4f5ee8",
    accentSoft: "rgba(79,94,232,0.24)",
    dot: "#4ade80",
  },
} as const;

const MiniThemeCanvas: React.FC<{ variant: "light" | "dark" }> = ({
  variant,
}) => {
  const p = PREVIEW_PALETTES[variant];
  return (
    <div
      className="flex h-full w-full overflow-hidden"
      data-style-preview=""
      data-ui-style="flock"
      data-theme={variant}
      style={{ backgroundColor: `var(--preview-canvas, ${p.bg})` }}
      aria-hidden="true"
    >
      <div
        className="flex w-[32%] flex-col gap-1.5 p-2"
        style={{
          backgroundColor: `var(--preview-sidebar, ${p.sidebar})`,
          borderRight: `1px solid ${p.lineSoft}`,
        }}
      >
        <div
          className="h-1.5 w-3/4 rounded-full"
          style={{ backgroundColor: p.accentSoft }}
        />
        <div
          className="h-1.5 w-5/6 rounded-full"
          style={{ backgroundColor: p.line }}
        />
        <div
          className="h-1.5 w-2/3 rounded-full"
          style={{ backgroundColor: p.lineSoft }}
        />
        <div
          className="mt-auto h-1.5 w-1/2 rounded-full"
          style={{ backgroundColor: p.lineSoft }}
        />
      </div>
      <div className="flex flex-1 flex-col gap-1.5 p-2">
        <div className="flex items-center justify-between">
          <div
            className="h-1.5 w-2/5 rounded-full"
            style={{ backgroundColor: p.line }}
          />
          <span
            className="h-1.5 w-1.5 rounded-full"
            style={{ backgroundColor: p.dot }}
          />
        </div>
        <div
          className="mt-0.5 rounded-md p-1.5"
          style={{
            backgroundColor: `var(--preview-card, ${p.card})`,
            border: `1px solid ${p.lineSoft}`,
          }}
        >
          <div
            className="h-1.5 w-4/5 rounded-full"
            style={{ backgroundColor: p.line }}
          />
          <div
            className="mt-1 h-1.5 w-1/2 rounded-full"
            style={{ backgroundColor: p.lineSoft }}
          />
        </div>
        <div
          className="ml-auto h-3 w-3/5 rounded-md"
          style={{ backgroundColor: p.accentSoft }}
        />
        <div
          className="mt-auto flex items-center justify-end rounded-md px-1.5 py-1"
          style={{
            backgroundColor: `var(--preview-card, ${p.card})`,
            border: `1px solid ${p.lineSoft}`,
          }}
        >
          <span
            className="h-2 w-5 rounded-sm"
            style={{ backgroundColor: `var(--preview-accent, ${p.accent})` }}
          />
        </div>
      </div>
    </div>
  );
};

const ThemePreview: React.FC<{ mode: ThemeMode }> = ({ mode }) => {
  if (mode === "system") {
    return (
      <div className="grid h-20 w-full grid-cols-2 overflow-hidden rounded-lg border border-border/80">
        <div className="h-full w-full overflow-hidden border-r border-border/60">
          <MiniThemeCanvas variant="light" />
        </div>
        <div className="h-full w-full overflow-hidden">
          <MiniThemeCanvas variant="dark" />
        </div>
      </div>
    );
  }
  return (
    <div className="h-20 w-full overflow-hidden rounded-lg border border-border/80">
      <MiniThemeCanvas variant={mode} />
    </div>
  );
};

function SegmentedPill<T extends string | number>({
  ariaLabel,
  value,
  options,
  onChange,
  disabled = false,
}: {
  ariaLabel: string;
  value: T;
  options: Array<{ value: T; label: React.ReactNode }>;
  onChange: (next: T) => void;
  disabled?: boolean;
}) {
  return (
    <div
      role="group"
      aria-label={ariaLabel}
      className="inline-flex shrink-0 items-center gap-0.5 rounded-full border border-border bg-muted p-0.5"
    >
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={String(opt.value)}
            type="button"
            disabled={disabled}
            aria-pressed={active}
            onClick={() => onChange(opt.value)}
            className={cn(
              "inline-flex h-7 items-center gap-1 rounded-full px-3 text-xs font-medium whitespace-nowrap transition-all duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50",
              active
                ? "bg-card text-foreground shadow-sm"
                : "text-muted-foreground hover:text-foreground"
            )}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );
}

const SettingsGroup: React.FC<{
  title: string;
  trailing?: React.ReactNode;
  children: React.ReactNode;
}> = ({ title, trailing, children }) => (
  <section className="space-y-2.5">
    <div className="flex items-center justify-between gap-3">
      <h2 className="text-sm font-semibold tracking-tight text-foreground">
        {title}
      </h2>
      {trailing}
    </div>
    <div className="overflow-hidden rounded-xl border border-border bg-card divide-y divide-border">
      {children}
    </div>
  </section>
);

const SettingsRow: React.FC<{
  label: React.ReactNode;
  description?: React.ReactNode;
  children?: React.ReactNode;
  htmlFor?: string;
  stacked?: boolean;
}> = ({ label, description, children, htmlFor, stacked = false }) => {
  if (stacked) {
    return (
      <div className="space-y-3 px-4 py-3.5">
        <div>
          <div className="text-sm font-medium text-foreground">{label}</div>
          {description && (
            <div className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
              {description}
            </div>
          )}
        </div>
        {children}
      </div>
    );
  }
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-3 px-4 py-3.5 sm:flex-nowrap">
      <div className="min-w-0 flex-1">
        {htmlFor ? (
          <label
            htmlFor={htmlFor}
            className="block cursor-pointer text-sm font-medium text-foreground"
          >
            {label}
          </label>
        ) : (
          <div className="text-sm font-medium text-foreground">{label}</div>
        )}
        {description && (
          <div className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
            {description}
          </div>
        )}
      </div>
      {children && <div className="shrink-0">{children}</div>}
    </div>
  );
};

export const SettingsView: React.FC<SettingsPageProps> = (props) => {
  const {
    currentVersion,
    updateInfo: info,
    updateProgress: progress,
    installingUpdate,
    powerError,
    onReplayOnboarding,
    sleeping = false,
    idleSleepMinutes = 30,
    sleepBusy = false,
    onChangeIdleSleepMinutes,
    onSleepDaemon,
    onWakeDaemon,
  } = props;

  const {
    preferences,
    resolvedTheme,
    resolvedLocale,
    t,
    updatePreferences,
    setThemeWithTransition,
    resetPreferences,
  } = usePreferences();

  const copy = LOCAL_COPY[resolvedLocale];
  const resetCopy = getSettingsMessages(resolvedLocale);
  const updateCopy = updateMessages[resolvedLocale];
  const updateLabels = t.settings.update;

  const [localSettings, setLocalSettings] = useState<LocalDesktopSettings>(() =>
    loadLocalDesktopSettings()
  );
  const [resetOpen, setResetOpen] = useState(false);
  const [notesOpen, setNotesOpen] = useState(false);
  const resetButtonRef = useRef<HTMLButtonElement>(null);
  const installButtonRef = useRef<HTMLButtonElement>(null);

  const desktop = props.inDesktop ?? isTauriEnv();
  const actions = useUpdateActions(props, desktop);
  const { error: updateErr, pending, outcome } = actions;

  const checking = props.checkingUpdate || pending === "check";
  const installing =
    installingUpdate || pending === "install" || outcome === "restarting";
  const stage = progressView(outcome ?? progress?.stage ?? "", progress?.percent);
  const manual = stage.stage === "opened_installer";
  const target = installTarget(info);
  const mac = info?.assetName?.toLowerCase().endsWith(".dmg");
  const stale = !!info && (!!updateErr || actions.unconfirmed);
  const asset = useMemo(() => {
    if (!info?.assetName) return "";
    const size = info.assetSize ? ` (${formatUpdateBytes(info.assetSize)})` : "";
    return `${info.assetName}${size}`;
  }, [info?.assetName, info?.assetSize]);

  const updateLocal = (patch: Partial<LocalDesktopSettings>) => {
    setLocalSettings((prev) => {
      const next = { ...prev, ...patch };
      saveLocalDesktopSettings(next);
      return next;
    });
  };

  const resolvedThemeLabel =
    resolvedTheme === "dark" ? copy.themeDark : copy.themeLight;

  const resolvedLanguageLabel =
    resolvedLocale === "zh-CN"
      ? t.settings.languageResolvedZh
      : t.settings.languageResolvedEn;

  const themeLabels: Record<ThemeMode, string> = {
    light: copy.themeLight,
    dark: copy.themeDark,
    system: copy.themeSystem,
  };

  return (
    <div className="h-full overflow-y-auto bg-background">
      <div className="mx-auto w-full max-w-[740px] space-y-8 px-6 py-8 md:px-10 md:py-10">
        {/* Header */}
        <header className="space-y-1.5">
          <h1 className="text-2xl font-semibold tracking-tight text-foreground">
            {copy.pageTitle}
          </h1>
          <p className="text-sm text-muted-foreground">{copy.pageSubtitle}</p>
        </header>

        {/* Appearance (Light / Dark / System only) */}
        <section className="space-y-2.5">
          <div className="flex items-center justify-between gap-3">
            <h2 className="text-sm font-semibold tracking-tight text-foreground">
              {copy.groupAppearance}
            </h2>
            {preferences.theme === "system" && (
              <Badge variant="secondary" className="font-normal">
                {t.settings.currentResolvedPrefix} {resolvedThemeLabel}
              </Badge>
            )}
          </div>

          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            {THEME_OPTIONS.map((mode) => {
              const active = preferences.theme === mode;
              return (
                <button
                  key={mode}
                  type="button"
                  aria-pressed={active}
                  onClick={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect();
                    setThemeWithTransition(mode, {
                      x: rect.left + rect.width / 2,
                      y: rect.top + rect.height / 2,
                    });
                  }}
                  className={cn(
                    "group flex flex-col gap-2.5 rounded-xl border bg-card p-2.5 text-left transition-all duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                    active
                      ? "border-primary bg-primary/[0.05] ring-1 ring-primary/30"
                      : "border-border hover:border-border hover:bg-secondary/50"
                  )}
                >
                  <ThemePreview mode={mode} />
                  <div className="flex items-center justify-between gap-2 px-0.5">
                    <div className="min-w-0">
                      <div className="text-sm font-medium text-foreground">
                        {themeLabels[mode]}
                      </div>
                      <div className="truncate text-[11px] text-muted-foreground">
                        {t.settings.themeDescs[mode]}
                      </div>
                    </div>
                    {active && (
                      <span className="inline-flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded-full bg-primary text-primary-foreground">
                        <Check className="h-3 w-3" />
                      </span>
                    )}
                  </div>
                </button>
              );
            })}
          </div>
        </section>

        <StyleEditor />

        {/* General */}
        <SettingsGroup title={copy.groupGeneral}>
          <SettingsRow
            label={t.settings.languageTitle}
            description={`${t.settings.languageActiveHint} ${resolvedLanguageLabel}`}
          >
            <SegmentedPill
              ariaLabel={t.settings.languageTitle}
              value={preferences.locale}
              options={LOCALE_OPTIONS.map((loc) => ({
                value: loc,
                label:
                  loc === "system"
                    ? t.settings.languageSystem
                    : loc === "zh-CN"
                    ? t.settings.languageZh
                    : t.settings.languageEn,
              }))}
              onChange={(locale) => updatePreferences({ locale })}
            />
          </SettingsRow>

          <SettingsRow label={copy.densityLabel} description={copy.densityDesc}>
            <SegmentedPill
              ariaLabel={copy.densityLabel}
              value={preferences.density}
              options={DENSITY_OPTIONS.map((d) => ({
                value: d,
                label:
                  d === "comfortable"
                    ? copy.densityComfortable
                    : copy.densityCompact,
              }))}
              onChange={(density) => updatePreferences({ density })}
            />
          </SettingsRow>

          <SettingsRow
            htmlFor="settings-reduce-motion"
            label={copy.motionLabel}
            description={copy.motionDesc}
          >
            <Switch
              id="settings-reduce-motion"
              checked={preferences.motion === "reduce"}
              onCheckedChange={(checked) =>
                updatePreferences({ motion: checked ? "reduce" : "system" })
              }
            />
          </SettingsRow>
        </SettingsGroup>

        {/* Composer */}
        <SettingsGroup title={copy.groupComposer}>
          <SettingsRow
            label={copy.sendMessageLabel}
            description={copy.sendMessageDesc}
          >
            <SegmentedPill
              ariaLabel={copy.sendMessageLabel}
              value={localSettings.sendKey}
              options={[
                { value: "enter" as const, label: copy.sendEnter },
                { value: "mod_enter" as const, label: copy.sendModEnter },
              ]}
              onChange={(sendKey) => updateLocal({ sendKey })}
            />
          </SettingsRow>
        </SettingsGroup>

        {/* Application */}
        <SettingsGroup title={copy.groupApp}>
          <SettingsRow
            htmlFor="settings-prevent-sleep"
            label={copy.preventSleepLabel}
            description={copy.preventSleepDesc}
          >
            <Switch
              id="settings-prevent-sleep"
              checked={localSettings.preventSleep}
              onCheckedChange={(preventSleep) => updateLocal({ preventSleep })}
            />
          </SettingsRow>

          <SettingsRow
            htmlFor="settings-keep-menubar"
            label={copy.keepMenuBarLabel}
            description={copy.keepMenuBarDesc}
          >
            <Switch
              id="settings-keep-menubar"
              checked={localSettings.keepInMenuBar}
              onCheckedChange={(keepInMenuBar) =>
                updateLocal({ keepInMenuBar })
              }
            />
          </SettingsRow>

          <SettingsRow
            htmlFor="settings-auto-updates"
            label={copy.autoCheckUpdatesLabel}
            description={copy.autoCheckUpdatesDesc}
          >
            <Switch
              id="settings-auto-updates"
              checked={localSettings.autoCheckUpdates}
              onCheckedChange={(autoCheckUpdates) =>
                updateLocal({ autoCheckUpdates })
              }
            />
          </SettingsRow>
        </SettingsGroup>

        {/* Daemon Power & Hibernation */}
        <SettingsGroup
          title={copy.groupPower}
          trailing={
            <Badge
              variant="secondary"
              className={cn(
                "font-medium",
                sleeping
                  ? "bg-amber-500/12 text-amber-600 dark:text-amber-400"
                  : "bg-emerald-500/12 text-emerald-700 dark:text-emerald-400"
              )}
            >
              <span
                className={cn(
                  "mr-1.5 inline-block h-1.5 w-1.5 rounded-full",
                  sleeping ? "bg-amber-500" : "bg-emerald-500"
                )}
              />
              {sleeping
                ? t.settings.powerStatusSleeping
                : t.settings.powerStatusAwake}
            </Badge>
          }
        >
          {powerError && (
            <div
              role="alert"
              className="flex items-start gap-2.5 bg-destructive/10 px-4 py-3 text-xs text-destructive"
            >
              <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
              <span className="break-words [overflow-wrap:anywhere]">
                {powerError}
              </span>
            </div>
          )}

          <SettingsRow
            label={copy.powerIdleLabel}
            description={t.settings.powerHint}
          >
            <SegmentedPill
              ariaLabel={t.settings.powerTitle}
              value={idleSleepMinutes}
              disabled={sleepBusy || !onChangeIdleSleepMinutes}
              options={[
                { value: 0, label: t.settings.powerOff },
                { value: 30, label: t.settings.power30m },
                { value: 60, label: t.settings.power60m },
              ]}
              onChange={(minutes) => {
                void onChangeIdleSleepMinutes?.(minutes);
              }}
            />
          </SettingsRow>

          <SettingsRow
            label={t.settings.powerTitle}
            description={t.settings.powerDesc}
          >
            {sleeping ? (
              <Button
                size="sm"
                disabled={sleepBusy || !onWakeDaemon}
                onClick={() => void onWakeDaemon?.()}
              >
                <Sun className="h-3.5 w-3.5" />
                {t.settings.powerWakeNow}
              </Button>
            ) : (
              <Button
                variant="outline"
                size="sm"
                disabled={sleepBusy || !onSleepDaemon}
                onClick={() => void onSleepDaemon?.()}
              >
                <Moon className="h-3.5 w-3.5" />
                {t.settings.powerSleepNow}
              </Button>
            )}
          </SettingsRow>
        </SettingsGroup>

        <DatabaseSection inDesktop={desktop} />

        {/* Version & Updates */}
        <SettingsGroup
          title={copy.groupVersion}
          trailing={
            info && !stale && !checking ? (
              <Badge
                variant="secondary"
                className={cn(
                  "font-medium",
                  info.hasUpdate
                    ? "bg-primary/12 text-primary"
                    : "bg-emerald-500/12 text-emerald-700 dark:text-emerald-400"
                )}
              >
                {info.hasUpdate
                  ? fmt(updateLabels.availableBadge, {
                      version: info.latestVersion,
                    })
                  : updateLabels.upToDateBadge}
              </Badge>
            ) : null
          }
        >
          {updateErr && (
            <div
              role="alert"
              className="flex items-start gap-2.5 bg-destructive/10 px-4 py-3 text-xs text-destructive"
            >
              <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
              <div className="space-y-0.5">
                <div className="font-medium">
                  {updateCopy.recovery[failureKind(updateErr)]}
                </div>
                <div className="break-words [overflow-wrap:anywhere] opacity-90">
                  {updateErr}
                </div>
                {stale && <div className="opacity-85">{updateCopy.stale}</div>}
              </div>
            </div>
          )}

          {actions.unconfirmed && !updateErr && (
            <div
              role="alert"
              className="bg-amber-500/10 px-4 py-2.5 text-xs text-amber-700 dark:text-amber-300"
            >
              {stale ? updateCopy.stale : updateCopy.unconfirmed}
            </div>
          )}

          {actions.changed && (
            <div
              role="status"
              className="bg-muted/60 px-4 py-2.5 text-xs text-muted-foreground"
            >
              {updateCopy.changed}
            </div>
          )}

          <SettingsRow
            label={
              <span className="inline-flex items-center gap-2">
                <ArrowUpCircle className="h-4 w-4 text-primary" />
                <span>{updateLabels.title}</span>
              </span>
            }
            description={
              <span className="inline-flex flex-wrap items-center gap-x-3 gap-y-1">
                <span>
                  {copy.versionLabel}:{" "}
                  <strong className="font-mono font-medium text-foreground">
                    {versionLabel(info?.currentVersion || currentVersion)}
                  </strong>
                </span>
                {info && !stale && (
                  <span>
                    {updateLabels.latestVersionLabel}{" "}
                    <strong className="font-mono font-medium text-foreground">
                      {versionLabel(info.latestVersion)}
                    </strong>
                  </span>
                )}
              </span>
            }
          >
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                disabled={!actions.canCheck || installing}
                onClick={() => void actions.run("check")}
              >
                <RefreshCw
                  className={cn("h-3.5 w-3.5", checking && "animate-spin")}
                />
                {checking ? updateLabels.checkingBtn : updateLabels.checkBtn}
              </Button>
              {target && !stale && !manual && (
                <Button
                  ref={installButtonRef}
                  size="sm"
                  disabled={!actions.canInstall}
                  onClick={actions.review}
                >
                  <Download className="h-3.5 w-3.5" />
                  {installing
                    ? updateLabels.installingBtn
                    : updateLabels.installBtn}
                </Button>
              )}
              {actions.release && (
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={
                    !props.onOpenReleaseUrl ||
                    !!pending ||
                    installing ||
                    checking
                  }
                  onClick={() => void actions.run("release")}
                >
                  <ExternalLink className="h-3.5 w-3.5" />
                  {updateLabels.openGithubBtn}
                </Button>
              )}
            </div>
          </SettingsRow>

          <div className="px-4 py-2.5 text-xs text-muted-foreground">
            {!desktop
              ? updateLabels.desktopOnlyHint
              : checking
              ? updateLabels.checkingBtn
              : stale
              ? updateCopy.stale
              : !info
              ? updateLabels.uncheckedHint
              : !info.hasUpdate
              ? updateLabels.upToDateHint
              : target
              ? asset
              : updateCopy.unavailable}
            {mac && info?.hasUpdate && (
              <p className="mt-1.5 text-[11px] leading-relaxed text-muted-foreground">
                {updateCopy.mac}
              </p>
            )}
            {info?.releaseUrl && !actions.release && (
              <p role="alert" className="mt-1.5 text-destructive">
                {updateCopy.invalidLink}
              </p>
            )}
            {actions.linkError && (
              <p role="alert" className="mt-1.5 text-destructive">
                {actions.linkError}
              </p>
            )}
          </div>

          {(installing || manual) && !updateErr && (
            <div
              role="status"
              aria-live="polite"
              className="space-y-2 px-4 py-3"
            >
              <div className="flex items-center justify-between text-xs">
                <span className="text-foreground">
                  {updateCopy.progress[stage.stage]}
                </span>
                {stage.percent !== null && (
                  <span className="font-mono text-muted-foreground">
                    {stage.percent}%
                  </span>
                )}
              </div>
              {!manual && (
                <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                  <div
                    className={cn(
                      "h-full rounded-full bg-primary transition-all duration-300",
                      stage.percent === null && "w-1/3 animate-pulse"
                    )}
                    style={
                      stage.percent !== null
                        ? { width: `${stage.percent}%` }
                        : undefined
                    }
                  />
                </div>
              )}
            </div>
          )}

          {info?.hasUpdate && info.notes && !stale && (
            <div className="px-4 py-3 space-y-2">
              <Button
                variant="ghost"
                size="sm"
                aria-expanded={notesOpen}
                onClick={() => setNotesOpen((v) => !v)}
                className="-ml-2 h-7 text-xs"
              >
                {notesOpen ? (
                  <ChevronDown className="h-3.5 w-3.5" />
                ) : (
                  <ChevronRight className="h-3.5 w-3.5" />
                )}
                {notesOpen
                  ? updateLabels.notesToggleHide
                  : updateLabels.notesToggleShow}
              </Button>
              {notesOpen && (
                <pre className="max-h-60 overflow-auto rounded-lg bg-muted/50 p-3 font-mono text-xs leading-relaxed text-foreground whitespace-pre-wrap break-words">
                  {info.notes}
                </pre>
              )}
            </div>
          )}
        </SettingsGroup>

        {/* Typography */}
        <SettingsGroup title={copy.groupTypography}>
          <SettingsRow
            label={t.settings.interfaceFontLabel}
            description={t.settings.fontFamilies[preferences.fontFamily].desc}
          >
            <SegmentedPill
              ariaLabel={t.settings.interfaceFontLabel}
              value={preferences.fontFamily}
              options={FONT_OPTIONS.map((fontId) => ({
                value: fontId,
                label: (
                  <span style={{ fontFamily: FONT_FAMILY_STACKS[fontId] }}>
                    {t.settings.fontFamilies[fontId].name}
                  </span>
                ),
              }))}
              onChange={(fontFamily) => updatePreferences({ fontFamily })}
            />
          </SettingsRow>

          <SettingsRow
            label={t.settings.monoFontLabel}
            description={t.settings.monoFamilies[preferences.monoFamily].desc}
          >
            <SegmentedPill
              ariaLabel={t.settings.monoFontLabel}
              value={preferences.monoFamily}
              options={MONO_OPTIONS.map((monoId) => ({
                value: monoId,
                label: (
                  <span style={{ fontFamily: MONO_FAMILY_STACKS[monoId] }}>
                    {t.settings.monoFamilies[monoId].name}
                  </span>
                ),
              }))}
              onChange={(monoFamily) => updatePreferences({ monoFamily })}
            />
          </SettingsRow>

          <SettingsRow
            label={t.settings.fontSizeLabel}
            description={t.settings.typographyDesc}
          >
            <SegmentedPill
              ariaLabel={t.settings.fontSizeLabel}
              value={preferences.fontSize}
              options={SIZE_OPTIONS.map((sizeId) => ({
                value: sizeId,
                label: (
                  <>
                    <span>{t.settings.fontSizes[sizeId].label}</span>
                    <span className="font-mono text-[10px] opacity-65">
                      {t.settings.fontSizes[sizeId].px}
                    </span>
                  </>
                ),
              }))}
              onChange={(fontSize) => updatePreferences({ fontSize })}
            />
          </SettingsRow>

          {/* Clean blue-violet live preview */}
          <SettingsRow label={t.settings.livePreviewLabel} stacked>
            <div className="space-y-3 rounded-xl bg-muted/40 p-4">
              <div className="flex justify-end">
                <div className="max-w-[82%] rounded-2xl rounded-tr-sm bg-primary/12 px-3.5 py-2 text-sm text-foreground">
                  {copy.previewUser}
                </div>
              </div>
              <div className="space-y-1.5">
                <div className="flex items-center gap-2 text-xs">
                  <span className="inline-flex h-5 w-5 items-center justify-center rounded-full bg-primary text-[10px] font-semibold text-primary-foreground">
                    F
                  </span>
                  <span className="font-medium text-foreground">
                    {t.settings.previewSender}
                  </span>
                  <Badge
                    variant="secondary"
                    className="h-4.5 px-1.5 font-mono text-[10px]"
                  >
                    {t.settings.previewSession}
                  </Badge>
                  <span className="ml-auto font-mono text-[11px] text-muted-foreground">
                    {t.settings.previewTime}
                  </span>
                </div>
                <p className="pl-7 text-sm leading-relaxed text-foreground">
                  {t.settings.previewBody}
                </p>
                <div className="flex flex-wrap items-center gap-2 pl-7">
                  <code className="rounded-md bg-background/80 px-2 py-0.5 font-mono text-xs text-muted-foreground">
                    {copy.previewCode}
                  </code>
                  <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-400">
                    <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
                    {t.settings.previewDelivery}
                  </span>
                </div>
              </div>
            </div>
          </SettingsRow>
        </SettingsGroup>

        {/* Privacy & Maintenance */}
        <SettingsGroup title={copy.groupMaintenance}>
          <SettingsRow
            label={
              <span className="inline-flex items-center gap-2">
                <ShieldCheck className="h-4 w-4 text-emerald-600 dark:text-emerald-400" />
                <span>{t.settings.zeroInterferenceTitle}</span>
              </span>
            }
            description={t.settings.zeroInterferenceDesc}
          />

          <SettingsRow
            label={t.settings.resetDefaults}
            description={resetCopy.resetDescription}
          >
            <div className="flex flex-wrap items-center gap-2">
              {onReplayOnboarding && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={onReplayOnboarding}
                >
                  <Compass className="h-3.5 w-3.5" />
                  {t.settings.replayOnboarding}
                </Button>
              )}
              <Button
                ref={resetButtonRef}
                variant="outline"
                size="sm"
                onClick={() => setResetOpen(true)}
                className="text-destructive hover:bg-destructive/10 hover:text-destructive"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                {t.settings.resetDefaults}
              </Button>
            </div>
          </SettingsRow>
        </SettingsGroup>

      </div>

      {/* Confirm Install Update Dialog */}
      <AlertDialog
        open={actions.reviewing}
        onOpenChange={(open) => {
          if (!open) actions.cancel();
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{updateCopy.confirm}</AlertDialogTitle>
            <AlertDialogDescription asChild>
              <div className="space-y-2 text-sm text-muted-foreground">
                <p className="font-mono text-foreground">
                  {versionLabel(info?.latestVersion)} · {asset}
                </p>
                <p>{updateCopy.impact}</p>
                {mac && <p className="text-xs">{updateCopy.mac}</p>}
              </div>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{updateCopy.cancel}</AlertDialogCancel>
            <AlertDialogAction onClick={() => void actions.run("install")}>
              {updateLabels.installBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {/* Confirm Reset Defaults Dialog */}
      <AlertDialog open={resetOpen} onOpenChange={setResetOpen}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{resetCopy.resetTitle}</AlertDialogTitle>
            <AlertDialogDescription>
              {resetCopy.resetDescription}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel onClick={() => resetButtonRef.current?.focus()}>
              {resetCopy.resetCancel}
            </AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                resetPreferences();
                setLocalSettings({ ...DEFAULT_LOCAL_SETTINGS });
                saveLocalDesktopSettings(DEFAULT_LOCAL_SETTINGS);
                setResetOpen(false);
              }}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
            >
              {resetCopy.resetConfirm}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
};
