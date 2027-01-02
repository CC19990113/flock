import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  ArrowLeft,
  Brain,
  CalendarClock,
  Check,
  Compass,
  FolderGit2,
  Globe,
  Monitor,
  Moon,
  Package,
  Palette,
  Plug,
  RotateCcw,
  Search,
  Server,
  Settings2,
  Sparkles,
  Sun,
  Target,
  Terminal,
  Users,
  Webhook,
  X,
  type LucideIcon,
} from "lucide-react";
import flockLogoUrl from "../assets/flock-logo.png";
import { api, formatUptime } from "../api";
import { fmt } from "../i18n";
import { cn } from "@/lib/utils";
import { Button as HeroButton } from "@heroui/react";
import { Switch } from "@/components/ui/Switch";
import { Separator } from "@/components/ui/separator";
import { UpdateSection } from "../features/settings/UpdateSection";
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
import { routes, type ShellProps } from "./routes";
import { ModulesPage } from "../features/modules";
import { PullRequests } from "../features/github/PullRequests";
import type { PullTarget } from "../features/github/intake";
import { ProjectsPage } from "../features/projects/ProjectsPage";
import type { ProjectLocation } from "../features/projects/ProjectBrowser";
import { action as projectAction, SessionButton } from "../features/projects/ProjectActions";
import type { Controller } from "./controller";
import type { NavTab } from "../contracts/desktop";

export type SettingsGroupId =
  | "preferences"
  | "workspace"
  | "connections"
  | "capabilities";

export type SettingsSectionId =
  | "general"
  | "appearance"
  | "projects"
  | "goals"
  | "schedules"
  | "sessiongraph"
  | "logs"
  | "roster"
  | "federation"
  | "harnesses"
  | "webhooks"
  | "mcp"
  | "skills"
  | "modules";

export interface SettingsSectionMeta {
  id: SettingsSectionId;
  group: SettingsGroupId;
  icon: LucideIcon;
  routeTab?: Exclude<NavTab, "rooms" | "settings">;
  label: { "zh-CN": string; en: string };
  description: { "zh-CN": string; en: string };
  keywords: string[];
  badge?: (model: Controller) => number | string | null;
}

export const SETTINGS_GROUPS: readonly {
  id: SettingsGroupId;
  label: { "zh-CN": string; en: string };
}[] = [
  { id: "preferences", label: { "zh-CN": "偏好设置", en: "Preferences" } },
  { id: "workspace", label: { "zh-CN": "工作与协作", en: "Workspace" } },
  { id: "connections", label: { "zh-CN": "连接与节点", en: "Connections" } },
  { id: "capabilities", label: { "zh-CN": "能力扩展", en: "Capabilities" } },
];

export const SETTINGS_SECTIONS: readonly SettingsSectionMeta[] = [
  {
    id: "general",
    group: "preferences",
    icon: Settings2,
    label: { "zh-CN": "常规", en: "General" },
    description: {
      "zh-CN": "配置语言、字体排版、应用行为、电源策略与版本更新。",
      en: "Configure language, typography, app behavior, power policy, and updates.",
    },
    keywords: [
      "general", "language", "locale", "font", "size", "mono", "update", "version",
      "sleep", "power", "onboarding", "guide", "reset",
      "常规", "语言", "字体", "字号", "更新", "版本", "休眠", "电源", "引导", "重置",
    ],
  },
  {
    id: "appearance",
    group: "preferences",
    icon: Palette,
    label: { "zh-CN": "外观", en: "Appearance" },
    description: {
      "zh-CN": "选择浅色、深色或跟随系统的 Flock 蓝紫双主题，以及显示密度与动效。",
      en: "Choose Light, Dark, or System appearance, display density, and motion.",
    },
    keywords: [
      "appearance", "theme", "dark", "light", "system", "density", "compact",
      "comfortable", "motion", "animation", "color", "midnight", "cloud", "css", "json", "custom styles", "自定义样式",
      "外观", "主题", "深色", "浅色", "跟随系统", "密度", "紧凑", "舒适", "动效",
    ],
  },
  {
    id: "projects",
    group: "workspace",
    icon: FolderGit2,
    label: { "zh-CN": "项目中心", en: "Projects" },
    description: {
      "zh-CN": "按仓库跟进任务、工作树、Agent 和 PR。",
      en: "Follow tasks, worktrees, agents and pull requests by repository.",
    },
    keywords: ["projects", "repository", "worktrees", "branches", "PR", "项目", "仓库", "工作树", "分支"],
  },
  {
    id: "goals",
    group: "workspace",
    icon: Target,
    routeTab: "goals",
    label: { "zh-CN": "长期目标", en: "Goals" },
    description: {
      "zh-CN": "管理多智能体协作目标、DAG 任务拆解与进度跟踪。",
      en: "Manage multi-agent goals, task DAGs, and execution status.",
    },
    keywords: ["goals", "dag", "tasks", "target", "长期目标", "目标", "任务"],
    badge: (c) => c.goalsAttentionCount || null,
  },
  {
    id: "schedules",
    group: "workspace",
    icon: CalendarClock,
    routeTab: "schedules",
    label: { "zh-CN": "定时任务", en: "Schedules" },
    description: {
      "zh-CN": "配置一次性、固定间隔或 Cron 定时消息任务并查看运行记录。",
      en: "Manage one-time, interval, and cron room schedules and inspect run history.",
    },
    keywords: ["schedule", "schedules", "cron", "timer", "recurring", "定时任务", "定时", "计划任务"],
    badge: (c) => c.enabledSchedulesCount || null,
  },
  {
    id: "sessiongraph",
    group: "workspace",
    icon: Brain,
    routeTab: "sessiongraph",
    label: { "zh-CN": "全局记忆", en: "Memory" },
    description: {
      "zh-CN": "检索跨终端历史会话，管理 SessionGraph 索引与同步。",
      en: "Search cross-harness conversation history and manage SessionGraph sync.",
    },
    keywords: ["memory", "sessiongraph", "search", "sync", "index", "全局记忆", "记忆", "索引", "同步"],
  },
  {
    id: "logs",
    group: "workspace",
    icon: Terminal,
    routeTab: "logs",
    label: { "zh-CN": "运行日志", en: "Logs" },
    description: {
      "zh-CN": "查看命令调用记录与 flockd 守护进程实时日志。",
      en: "Inspect command invocations and live flockd daemon logs.",
    },
    keywords: ["logs", "daemon", "command", "debug", "运行日志", "日志", "调试"],
  },
  {
    id: "roster",
    group: "connections",
    icon: Users,
    routeTab: "roster",
    label: { "zh-CN": "节点名录", en: "Roster" },
    description: {
      "zh-CN": "查看与配置本地及远端智能体节点、头像与默认工作区。",
      en: "View and configure local and remote agent peers, avatars, and roles.",
    },
    keywords: ["roster", "peers", "agents", "nodes", "节点名录", "节点", "成员"],
    badge: (c) => c.visiblePeers.length || null,
  },
  {
    id: "federation",
    group: "connections",
    icon: Globe,
    routeTab: "federation",
    label: { "zh-CN": "跨机互联", en: "Federation" },
    description: {
      "zh-CN": "管理多台设备之间的 Flock Hub 配对与安全通信链路。",
      en: "Manage paired Flock hubs and encrypted cross-machine links.",
    },
    keywords: ["federation", "hub", "pair", "remote", "network", "跨机互联", "联邦", "配对"],
    badge: (c) => c.pendingPairCount || null,
  },
  {
    id: "harnesses",
    group: "connections",
    icon: Plug,
    routeTab: "harnesses",
    label: { "zh-CN": "接入管理", en: "Harnesses" },
    description: {
      "zh-CN": "检测与一键接入本机各类 AI 编程工具和终端适配器。",
      en: "Detect and integrate local AI coding harnesses and adapters.",
    },
    keywords: ["harnesses", "adapters", "mcp", "install", "doctor", "接入管理", "接入", "适配器"],
  },
  {
    id: "webhooks",
    group: "connections",
    icon: Webhook,
    routeTab: "webhooks",
    label: { "zh-CN": "Webhooks", en: "Webhooks" },
    description: {
      "zh-CN": "配置入站与出站 Webhook 自动化触发规则。",
      en: "Configure inbound and outbound webhook triggers and routes.",
    },
    keywords: ["webhooks", "hook", "callback", "automation", "回调", "触发"],
  },
  {
    id: "mcp",
    group: "capabilities",
    icon: Server,
    routeTab: "mcp",
    label: { "zh-CN": "MCP 服务", en: "MCP Servers" },
    description: {
      "zh-CN": "集中管理 MCP 服务器、工具清单与各客户端下发状态。",
      en: "Manage MCP servers, tool catalogs, and client adoption.",
    },
    keywords: ["mcp", "servers", "tools", "capability", "MCP 服务", "工具"],
  },
  {
    id: "skills",
    group: "capabilities",
    icon: Sparkles,
    routeTab: "skills",
    label: { "zh-CN": "技能管理", en: "Skills" },
    description: {
      "zh-CN": "管理可复用智能体技能包并同步至各个工作终端。",
      en: "Manage reusable agent skills and distribute them across harnesses.",
    },
    keywords: ["skills", "prompts", "workflows", "技能管理", "技能"],
  },
  {
    id: "modules",
    group: "capabilities",
    icon: Package,
    label: { "zh-CN": "可选模块", en: "Modules" },
    description: {
      "zh-CN": "安装、更新与启停 Git Worktree、Memory v2 与 Iroh 独立模块。",
      en: "Install, update, and toggle optional Git Worktree, Memory v2, and Iroh modules.",
    },
    keywords: [
      "modules", "module", "worktree", "wt", "memory", "vault", "iroh", "plugin", "extension",
      "可选模块", "模块", "工作树", "记忆库", "插件", "扩展",
    ],
    badge: (c) => {
      const updates = c.modules?.filter((m) => m.update_available && m.install_source !== "path" && m.install_source !== "custom").length ?? 0;
      return updates > 0 ? updates : null;
    },
  },
];

export interface SettingsCenterContextValue {
  isOpen: boolean;
  activeSection: SettingsSectionId;
  openSettings: (section?: SettingsSectionId) => void;
  closeSettings: () => void;
  setSection: (section: SettingsSectionId) => void;
}

const SettingsCenterContext = createContext<SettingsCenterContextValue>({
  isOpen: false,
  activeSection: "general",
  openSettings: () => {},
  closeSettings: () => {},
  setSection: () => {},
});

export const SettingsCenterProvider = SettingsCenterContext.Provider;

export function useSettingsCenter(): SettingsCenterContextValue {
  return useContext(SettingsCenterContext);
}

/** Optional custom section renderers registry for Wave 1 pure shadcn/ui migrations. */
export type SettingsSectionRegistry = Partial<
  Record<SettingsSectionId, (model: Controller) => ReactNode>
>;

function SettingGroup({
  title,
  children,
}: {
  title: string;
  children: ReactNode;
}) {
  return (
    <section className="space-y-2.5">
      <h2 className="text-[13px] font-semibold tracking-tight text-foreground">
        {title}
      </h2>
      <div className="divide-y divide-[var(--separator)] overflow-hidden rounded-2xl border border-[var(--separator)] bg-[var(--surface)] shadow-[var(--surface-shadow)]">
        {children}
      </div>
    </section>
  );
}

function SettingRow({
  title,
  description,
  control,
}: {
  title: ReactNode;
  description?: ReactNode;
  control: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-3 px-4 py-3.5 sm:flex-row sm:items-center sm:justify-between">
      <div className="min-w-0 space-y-0.5">
        <div className="text-[13px] font-medium text-foreground">{title}</div>
        {description && (
          <div className="text-xs leading-relaxed text-muted-foreground">
            {description}
          </div>
        )}
      </div>
      <div className="flex shrink-0 items-center gap-2">{control}</div>
    </div>
  );
}

function SegmentedPills<T extends string>({
  value,
  options,
  onChange,
  ariaLabel,
  disabled,
}: {
  value: T;
  options: readonly { value: T; label: string }[];
  onChange: (next: T) => void;
  ariaLabel: string;
  disabled?: boolean;
}) {
  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      className="inline-flex items-center rounded-full border border-[var(--separator)] bg-[var(--fill)] p-0.5"
    >
      {options.map((opt) => {
        const active = value === opt.value;
        return (
          <button
            key={opt.value}
            type="button"
            role="radio"
            disabled={disabled}
            aria-checked={active}
            onClick={() => onChange(opt.value)}
            className={cn(
              "cursor-pointer disabled:cursor-not-allowed disabled:opacity-50 rounded-full px-3 py-1 text-xs font-medium transition-all outline-none focus-visible:ring-2 focus-visible:ring-ring",
              active
                ? "bg-[var(--segment)] text-[var(--segment-foreground)] shadow-xs"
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

function GeneralPanel({ model }: ShellProps) {
  const {
    preferences,
    resolvedLocale,
    updatePreferences,
    resetPreferences,
  } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const currentVersion = model.updateInfo?.currentVersion ?? model.health?.version;

  const localeOptions: { value: LocaleMode; label: string }[] = [
    { value: "system", label: zh ? "跟随系统" : "System" },
    { value: "zh-CN", label: "简体中文" },
    { value: "en", label: "English" },
  ];

  const sizeOptions: { value: FontSizeId; label: string }[] = [
    { value: "sm", label: zh ? "小" : "S" },
    { value: "md", label: zh ? "默认" : "M" },
    { value: "lg", label: zh ? "大" : "L" },
    { value: "xl", label: zh ? "特大" : "XL" },
  ];

  const fontOptions: { value: FontFamilyId; label: string }[] = [
    { value: "system", label: zh ? "系统" : "System" },
    { value: "humanist", label: zh ? "人文" : "Humanist" },
    { value: "serif", label: zh ? "衬线" : "Serif" },
    { value: "mono", label: zh ? "等宽" : "Mono" },
  ];

  const monoOptions: { value: MonoFamilyId; label: string }[] = [
    { value: "sf_mono", label: "SF Mono" },
    { value: "jetbrains", label: "JetBrains" },
    { value: "fira", label: "Fira" },
    { value: "menlo", label: "Menlo" },
  ];

  const sleepOptions: { value: string; label: string }[] = [
    { value: "15", label: "15m" },
    { value: "30", label: "30m" },
    { value: "60", label: "1h" },
    { value: "0", label: zh ? "从不" : "Never" },
  ];

  return (
    <div className="mx-auto w-full max-w-[740px] space-y-6 pb-12">
      <header className="space-y-1">
        <h1 className="text-[22px] font-semibold tracking-tight text-foreground">
          {zh ? "常规" : "General"}
        </h1>
        <p className="text-[13px] text-muted-foreground">
          {zh
            ? "配置语言、字体排版、应用行为、电源策略与版本更新。"
            : "Configure language, typography, app behavior, power policy, and updates."}
        </p>
      </header>

      <SettingGroup title={zh ? "语言与排版" : "Language & Typography"}>
        <SettingRow
          title={zh ? "界面语言" : "Interface language"}
          description={
            zh
              ? "选择 Flock 控制台的显示语言。"
              : "Choose the display language for Flock."
          }
          control={
            <SegmentedPills
              ariaLabel={zh ? "界面语言" : "Interface language"}
              value={preferences.locale}
              options={localeOptions}
              onChange={(locale) => updatePreferences({ locale })}
            />
          }
        />
        <SettingRow
          title={zh ? "基础字号" : "Font size"}
          description={
            zh
              ? "调整消息列表、卡片与控件的基准字号。"
              : "Adjust the base text size across lists, cards, and controls."
          }
          control={
            <SegmentedPills
              ariaLabel={zh ? "基础字号" : "Font size"}
              value={preferences.fontSize}
              options={sizeOptions}
              onChange={(fontSize) => updatePreferences({ fontSize })}
            />
          }
        />
        <SettingRow
          title={zh ? "正文字体" : "UI font family"}
          description={
            <span style={{ fontFamily: FONT_FAMILY_STACKS[preferences.fontFamily] }}>
              {zh
                ? "示例：多智能体实时协作控制台 Flock"
                : "Preview: Multi-agent workspace Flock"}
            </span>
          }
          control={
            <SegmentedPills
              ariaLabel={zh ? "正文字体" : "UI font family"}
              value={preferences.fontFamily}
              options={fontOptions}
              onChange={(fontFamily) => updatePreferences({ fontFamily })}
            />
          }
        />
        <SettingRow
          title={zh ? "等宽代码字体" : "Monospace font"}
          description={
            <span style={{ fontFamily: MONO_FAMILY_STACKS[preferences.monoFamily] }}>
              flock status --json
            </span>
          }
          control={
            <SegmentedPills
              ariaLabel={zh ? "等宽代码字体" : "Monospace font"}
              value={preferences.monoFamily}
              options={monoOptions}
              onChange={(monoFamily) => updatePreferences({ monoFamily })}
            />
          }
        />
      </SettingGroup>

      <SettingGroup title={zh ? "应用与电源" : "App & Power"}>
        <SettingRow
          title={zh ? "自动休眠" : "Idle sleep"}
          description={
            zh
              ? "无活动时暂停后台轮询以降低能耗。"
              : "Reduce background polling when Flock is idle."
          }
          control={
            <SegmentedPills
              ariaLabel={zh ? "自动休眠" : "Idle sleep"}
              value={String(model.idleSleepMinutes ?? 30)}
              options={sleepOptions}
              disabled={!model.online || model.sleepBusy}
              onChange={(v) => void model.onChangeIdleSleepMinutes?.(Number(v))}
            />
          }
        />
        {model.powerError && (
          <div role="alert" className="px-4 py-3 text-sm text-destructive">{model.powerError}</div>
        )}
        <SettingRow
          title={zh ? "守护进程状态" : "Daemon state"}
          description={
            model.sleeping
              ? zh
                ? "flockd 当前处于低功耗休眠模式。"
                : "flockd is currently sleeping."
              : model.online && model.health
                ? fmt(
                    zh
                      ? "运行中 · PID {pid} · 已运行 {uptime}"
                      : "Running · PID {pid} · up {uptime}",
                    { pid: model.health.pid, uptime: formatUptime(model.uptimeSecs) }
                  )
                : zh
                  ? "未连接到本地 flockd。"
                  : "Not connected to local flockd."
          }
          control={
            model.sleeping ? (
              <HeroButton
                variant="primary"
                size="sm"
                isDisabled={model.sleepBusy}
                onPress={() => void model.onWakeDaemon?.()}
              >
                <Sun className="size-3.5" />
                {zh ? "立即唤醒" : "Wake"}
              </HeroButton>
            ) : (
              <HeroButton
                variant="outline"
                size="sm"
                isDisabled={!model.online || model.sleepBusy}
                onPress={() => void model.onSleepDaemon?.()}
              >
                <Moon className="size-3.5" />
                {zh ? "进入休眠" : "Sleep"}
              </HeroButton>
            )
          }
        />
        <SettingRow
          title={zh ? "引导与默认配置" : "Guide & Reset"}
          description={
            zh
              ? "重播首次启动向导，或将界面偏好恢复默认。"
              : "Replay the onboarding wizard or reset interface preferences."
          }
          control={
            <div className="flex items-center gap-2">
              <HeroButton
                variant="outline"
                size="sm"
                onPress={() => model.setOnboardingOpen(true)}
              >
                <Compass className="size-3.5" />
                {zh ? "新手引导" : "Onboarding"}
              </HeroButton>
              <HeroButton variant="ghost" size="sm" onPress={resetPreferences}>
                <RotateCcw className="size-3.5" />
                {zh ? "恢复默认" : "Reset"}
              </HeroButton>
            </div>
          }
        />
      </SettingGroup>

      <UpdateSection
        inDesktop={model.tauriEnv}
        currentVersion={currentVersion}
        updateInfo={model.updateInfo}
        checkingUpdate={model.checkingUpdate}
        installingUpdate={model.installingUpdate}
        updateProgress={model.updateProgress}
        updateError={model.updateError}
        onCheckUpdate={() => model.handleCheckUpdate(false)}
        onInstallUpdate={() => model.handleInstallUpdate()}
        onOpenReleaseUrl={model.handleOpenExternalUrl}
      />
    </div>
  );
}

function ThemeCardPreview({ mode }: { mode: "light" | "dark" }) {
  const dark = mode === "dark";
  return (
    <div
      data-style-preview=""
      data-ui-style="flock"
      data-theme={mode}
      className="flex h-20 w-full overflow-hidden rounded-lg border"
      style={{
        background: `var(--preview-canvas, ${dark ? "#090b14" : "#f6f7fb"})`,
        borderColor: dark ? "rgba(148,163,255,0.16)" : "rgba(30,41,90,0.10)",
      }}
      aria-hidden="true"
    >
      <div
        className="flex w-[32%] flex-col gap-1.5 border-r p-2"
        style={{
          background: `var(--preview-sidebar, ${dark ? "#0f1324" : "#eef0f8"})`,
          borderColor: dark ? "rgba(148,163,255,0.12)" : "rgba(30,41,90,0.08)",
        }}
      >
        <div
          className="h-2 w-8 rounded-full"
          style={{ background: dark ? "#2a335c" : "#cfd5eb" }}
        />
        <div
          className="h-2.5 w-full rounded"
          style={{ background: `var(--preview-accent, ${dark ? "#4f5ee8" : "#4353dd"})`, opacity: 0.85 }}
        />
        <div
          className="h-2 w-10 rounded-full"
          style={{ background: dark ? "#1d2442" : "#dfe3f2" }}
        />
      </div>
      <div className="flex flex-1 flex-col gap-1.5 p-2">
        <div className="flex items-center justify-between">
          <div
            className="h-2 w-12 rounded-full"
            style={{ background: dark ? "#2a335c" : "#d0d6ec" }}
          />
          <div
            className="size-2 rounded-full"
            style={{ background: `var(--preview-accent, ${dark ? "#6c7bff" : "#4353dd"})` }}
          />
        </div>
        <div
          className="flex-1 rounded-md border p-1.5"
          style={{
            background: `var(--preview-card, ${dark ? "#151a30" : "#ffffff"})`,
            borderColor: dark ? "rgba(148,163,255,0.12)" : "rgba(30,41,90,0.08)",
          }}
        >
          <div
            className="h-1.5 w-4/5 rounded-full"
            style={{ background: dark ? "#9ba5cc" : "#4f5878", opacity: 0.55 }}
          />
          <div
            className="mt-1 h-1.5 w-3/5 rounded-full"
            style={{ background: `var(--preview-accent, ${dark ? "#4f5ee8" : "#4353dd"})`, opacity: 0.45 }}
          />
        </div>
      </div>
    </div>
  );
}

function AppearancePanel() {
  const {
    preferences,
    resolvedLocale,
    updatePreferences,
    setThemeWithTransition,
  } = usePreferences();
  const zh = resolvedLocale === "zh-CN";

  const themes: {
    id: ThemeMode;
    icon: LucideIcon;
    title: string;
    desc: string;
  }[] = [
    {
      id: "system",
      icon: Monitor,
      title: zh ? "跟随系统" : "System",
      desc: zh ? "自动匹配系统深浅外观" : "Matches your OS appearance",
    },
    {
      id: "light",
      icon: Sun,
      title: zh ? "浅色" : "Light",
      desc: zh ? "通透云白与蓝紫强调" : "Cloud white with indigo accent",
    },
    {
      id: "dark",
      icon: Moon,
      title: zh ? "深色" : "Dark",
      desc: zh ? "午夜蓝紫微氛围暗色" : "Midnight indigo atmospheric dark",
    },
  ];

  const densityOptions: { value: Density; label: string }[] = [
    { value: "compact", label: zh ? "紧凑" : "Compact" },
    { value: "comfortable", label: zh ? "舒适" : "Comfortable" },
  ];

  return (
    <div className="mx-auto w-full max-w-[740px] space-y-6 pb-12">
      <header className="space-y-1">
        <h1 className="text-[22px] font-semibold tracking-tight text-foreground">
          {zh ? "外观" : "Appearance"}
        </h1>
        <p className="text-[13px] text-muted-foreground">
          {zh
            ? "呼应 Flock 图标的蓝紫双主题系统，兼顾夜间清晰度与日间通透感。"
            : "Flock's unified blue-violet dual theme tuned for contrast and clarity."}
        </p>
      </header>

      <section className="space-y-2.5">
        <h2 className="text-[13px] font-semibold tracking-tight text-foreground">
          {zh ? "主题模式" : "Theme"}
        </h2>
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
          {themes.map((item) => {
            const Icon = item.icon;
            const active = preferences.theme === item.id;
            return (
              <button
                key={item.id}
                type="button"
                aria-pressed={active}
                onClick={(event) => {
                  const rect = event.currentTarget.getBoundingClientRect();
                  setThemeWithTransition(item.id, {
                    x: rect.left + rect.width / 2,
                    y: rect.top + rect.height / 2,
                  });
                }}
                className={cn(
                  "group relative flex cursor-pointer flex-col gap-3 rounded-xl border p-3.5 text-left transition-all outline-none focus-visible:ring-2 focus-visible:ring-ring",
                  active
                    ? "border-primary bg-card ring-2 ring-primary/20 shadow-sm"
                    : "border-border bg-card/70 hover:border-border/80 hover:bg-card"
                )}
              >
                {item.id === "system" ? (
                  <div className="grid grid-cols-2 gap-1.5">
                    <ThemeCardPreview mode="light" />
                    <ThemeCardPreview mode="dark" />
                  </div>
                ) : (
                  <ThemeCardPreview mode={item.id} />
                )}
                <div className="flex items-start justify-between gap-2">
                  <div className="space-y-0.5">
                    <div className="flex items-center gap-1.5 text-[13px] font-medium text-foreground">
                      <Icon className="size-3.5 text-muted-foreground" />
                      {item.title}
                    </div>
                    <div className="text-[11px] text-muted-foreground">
                      {item.desc}
                    </div>
                  </div>
                  {active && (
                    <span className="inline-flex size-5 shrink-0 items-center justify-center rounded-full bg-primary text-primary-foreground">
                      <Check className="size-3" />
                    </span>
                  )}
                </div>
              </button>
            );
          })}
        </div>
      </section>

      <SettingGroup title={zh ? "显示与动效" : "Display & Motion"}>
        <SettingRow
          title={zh ? "界面密度" : "Density"}
          description={
            zh
              ? "在紧凑信息密度与舒适留白之间切换。"
              : "Switch between tighter spacing and more breathing room."
          }
          control={
            <SegmentedPills
              ariaLabel={zh ? "界面密度" : "Density"}
              value={preferences.density}
              options={densityOptions}
              onChange={(density) => updatePreferences({ density })}
            />
          }
        />
        <SettingRow
          title={zh ? "减弱动态效果" : "Reduce motion"}
          description={
            zh
              ? "关闭主题扩散转场与高频微动效。"
              : "Disable circular theme transitions and ambient motion."
          }
          control={
            <Switch
              aria-label={zh ? "减弱动态效果" : "Reduce motion"}
              checked={preferences.motion === "reduce"}
              onCheckedChange={(checked) =>
                updatePreferences({ motion: checked ? "reduce" : "system" })
              }
            />
          }
        />
      </SettingGroup>

      <StyleEditor />

      <SettingGroup title={zh ? "色彩令牌预览" : "Palette Swatches"}>
        <div className="grid grid-cols-2 gap-3 p-4 sm:grid-cols-4">
          {[
            { name: "Primary", bg: "bg-primary", meta: zh ? "强调色" : "Accent" },
            { name: "Background", bg: "bg-background border border-border", meta: "Canvas" },
            { name: "Card", bg: "bg-card border border-border", meta: "Elevated" },
            { name: "Secondary", bg: "bg-secondary", meta: "Surface" },
          ].map((swatch) => (
            <div key={swatch.name} className="space-y-1.5">
              <div className={cn("h-10 w-full rounded-lg", swatch.bg)} />
              <div className="text-xs font-medium text-foreground">{swatch.name}</div>
              <div className="text-[11px] text-muted-foreground">{swatch.meta}</div>
            </div>
          ))}
        </div>
      </SettingGroup>
    </div>
  );
}

export interface SettingsCenterProps {
  pull?: PullTarget;
  model: Controller;
  open: boolean;
  section: SettingsSectionId;
  onSectionChange: (section: SettingsSectionId) => void;
  onClose: () => void;
  /** Optional custom section renderers for incremental Wave 1 migrations. */
  registry?: SettingsSectionRegistry;
}

export function SettingsCenter({
  model,
  open,
  section,
  onSectionChange,
  onClose,
  registry,
  pull,
}: SettingsCenterProps) {
  const {
    resolvedLocale,
    resolvedTheme,
    setThemeWithTransition,
  } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const [query, setQuery] = useState("");
  const searchRef = useRef<HTMLInputElement>(null);
  // Keep repository paths and search terms in this window and Hub generation only.
  const [savedProject, setSavedProject] = useState<{ scope: number; location: ProjectLocation; pull?: PullTarget }>();
  const [projectWriteScope, setProjectWriteScope] = useState<number>();
  const [fromProject, setFromProject] = useState<{ scope: number; section: "goals" | "modules" }>();
  function leaveProject(section: "goals" | "modules") {
    setFromProject({ scope: model.desktop.scopeId, section });
    onSectionChange(section);
  }
  function openGoal(goalId: string, taskId?: string) {
    model.desktop.navigate({ tab: "goals", goalId, taskId });
    leaveProject("goals");
  }

  useEffect(() => {
    if (!open || section !== fromProject?.section) setFromProject(undefined);
  }, [open, section, fromProject]);

  useEffect(() => {
    if (!open) {
      setQuery("");
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented && !event.repeat &&
          !event.isComposing && event.keyCode !== 229) {
        // Don't swallow Escape when a nested dialog/popover is open above SettingsCenter.
        const nestedModal = document.querySelector(
          '[data-slot="dialog-content"], [data-slot="alert-dialog-content"], [data-slot="popover-content"], [data-slot="select-content"], [data-slot="dropdown-menu-content"]'
        );
        if (nestedModal) return;
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  const filteredSections = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return SETTINGS_SECTIONS;
    return SETTINGS_SECTIONS.filter((item) => {
      const group = SETTINGS_GROUPS.find((g) => g.id === item.group);
      const haystack = [
        item.label["zh-CN"],
        item.label.en,
        item.description["zh-CN"],
        item.description.en,
        group?.label["zh-CN"],
        group?.label.en,
        ...item.keywords,
      ]
        .filter(Boolean)
        .join(" ")
        .toLowerCase();
      return haystack.includes(q);
    });
  }, [query]);

  if (!open) return null;

  const activeMeta =
    SETTINGS_SECTIONS.find((s) => s.id === section) ?? SETTINGS_SECTIONS[0];
  const isBuiltIn =
    activeMeta.id === "general" ||
    activeMeta.id === "appearance" ||
    activeMeta.id === "modules";
  const customRenderer = registry?.[activeMeta.id];
  const RoutePage = activeMeta.routeTab ? routes[activeMeta.routeTab].Page : null;
  const previousProject = activeMeta.id === "projects" && savedProject?.scope === model.desktop.scopeId
    ? savedProject : undefined;
  const returnToProjects = fromProject?.section === activeMeta.id && fromProject.scope === model.desktop.scopeId && (
    <button type="button" className={projectAction + " shrink-0"}
      onClick={() => onSectionChange("projects")}>
      <ArrowLeft size={14} aria-hidden />{zh ? "返回项目中心" : "Back to projects"}
    </button>
  );

  return (
    <div
      data-slot="settings-center"
      role="dialog"
      aria-modal="true"
      aria-label={zh ? "设置中心" : "Settings Center"}
      className="flock-settings-enter fixed inset-0 z-[900] flex bg-background text-foreground"
    >
      {/* Left 240px navigation column (aligned with reference screenshot 1) */}
      <aside className="flex w-[240px] shrink-0 flex-col border-r border-border bg-sidebar select-none">
        <div className={cn(
          "pe-2.5 pt-3",
          model.isMacTauri ? "ps-[calc(var(--titlebar-safe-start)+var(--space-4))]" : "ps-2.5"
        )}>
          <button
            type="button"
            data-slot="settings-back-button"
            aria-label={zh ? "返回对话" : "Back to rooms"}
            onClick={onClose}
            className="flex h-8 w-full cursor-pointer items-center gap-2 rounded-lg px-2.5 text-[13px] font-medium text-muted-foreground transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <ArrowLeft className="size-4 shrink-0" aria-hidden="true" />
            <span>{zh ? "返回" : "Back"}</span>
          </button>
        </div>

        <div className="p-3 pt-2.5">
          <div className="relative flex items-center">
            <Search className="pointer-events-none absolute left-3 size-3.5 text-muted-foreground" />
            <input
              ref={searchRef}
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder={zh ? "搜索设置" : "Search settings"}
              aria-label={zh ? "搜索设置" : "Search settings"}
              className="h-9 w-full rounded-full border border-border bg-secondary/70 pl-9 pr-3 text-[13px] text-foreground placeholder:text-muted-foreground outline-none transition-colors focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/30"
            />
          </div>
        </div>

        <nav
          aria-label={zh ? "设置分类" : "Settings sections"}
          className="flex-1 overflow-y-auto px-2.5 pb-4"
        >
          {SETTINGS_GROUPS.map((group) => {
            const items = filteredSections.filter((s) => s.group === group.id);
            if (items.length === 0) return null;
            return (
              <div key={group.id} className="mt-3 first:mt-1">
                <div className="px-2.5 pb-1.5 text-[11px] font-medium text-muted-foreground">
                  {group.label[resolvedLocale]}
                </div>
                <div className="space-y-0.5">
                  {items.map((item) => {
                    const Icon = item.icon;
                    const active = item.id === activeMeta.id;
                    const badge = item.badge?.(model);
                    return (
                      <button
                        key={item.id}
                        type="button"
                        aria-current={active ? "page" : undefined}
                        onClick={() => onSectionChange(item.id)}
                        className={cn(
                          "flex w-full cursor-pointer items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-[13px] transition-all duration-150 outline-none focus-visible:ring-2 focus-visible:ring-ring",
                          active
                            ? "bg-sidebar-accent font-medium text-sidebar-accent-foreground shadow-xs"
                            : "text-sidebar-foreground hover:bg-sidebar-accent/60 hover:text-sidebar-accent-foreground"
                        )}
                      >
                        <span className="flex min-w-0 items-center gap-2.5">
                          <Icon
                            className={cn(
                              "size-4 shrink-0",
                              active ? "text-foreground" : "text-muted-foreground"
                            )}
                          />
                          <span className="truncate">{item.label[resolvedLocale]}</span>
                        </span>
                        {badge !== null && badge !== undefined && badge !== 0 && (
                          <span className="rounded-full bg-secondary px-1.5 py-0.5 font-mono text-[10px] font-medium text-muted-foreground">
                            {badge}
                          </span>
                        )}
                      </button>
                    );
                  })}
                </div>
              </div>
            );
          })}

          {filteredSections.length === 0 && (
            <div className="px-3 py-8 text-center text-xs text-muted-foreground">
              {zh ? "未找到匹配的设置项" : "No matching settings"}
            </div>
          )}
        </nav>

        <Separator />

        {/* Sleek bottom profile / daemon status footer echoing screenshot 1 */}
        <div className="flex items-center justify-between gap-2 px-3 py-3">
          <div className="flex min-w-0 items-center gap-2.5">
            <img
              src={flockLogoUrl}
              alt=""
              width={28}
              height={28}
              draggable={false}
              className="size-7 shrink-0 rounded-lg"
            />
            <div className="min-w-0">
              <div className="truncate text-xs font-semibold text-foreground">
                Flock{" "}
                <span className="font-mono font-normal text-muted-foreground">
                  v{model.health?.version ?? "0.4.0"}
                </span>
              </div>
              <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
                <span
                  className={cn(
                    "size-1.5 rounded-full",
                    model.online
                      ? model.paused
                        ? "bg-amber-400"
                        : "bg-emerald-400"
                      : "bg-red-400"
                  )}
                />
                <span className="truncate">
                  {model.online
                    ? model.paused
                      ? zh ? "已暂停投递" : "Paused"
                      : zh ? "flockd 在线" : "flockd online"
                    : zh ? "离线" : "Offline"}
                </span>
              </div>
            </div>
          </div>

          <HeroButton
            variant="ghost"
            size="sm"
            isIconOnly
            aria-label={
              resolvedTheme === "dark"
                ? zh ? "切换到浅色模式" : "Switch to light mode"
                : zh ? "切换到深色模式" : "Switch to dark mode"
            }
            onPress={(event) => {
              const target = event.target as HTMLElement | null;
              const rect = target?.getBoundingClientRect?.();
              setThemeWithTransition(
                resolvedTheme === "dark" ? "light" : "dark",
                rect
                  ? { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }
                  : undefined
              );
            }}
          >
            {resolvedTheme === "dark" ? (
              <Sun className="size-4" />
            ) : (
              <Moon className="size-4" />
            )}
          </HeroButton>
        </div>
      </aside>

      {/* Right main content area */}
      <div className="relative flex min-w-0 flex-1 flex-col bg-background">
        <button
          type="button"
          aria-label={zh ? "关闭设置中心" : "Close settings"}
          onClick={onClose}
          className="absolute top-3.5 right-4 z-20 inline-flex size-8 cursor-pointer items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <X className="size-4" />
        </button>

        {customRenderer ? (
          <div
            key={activeMeta.id}
            className="flock-settings-section-enter min-h-0 flex-1 overflow-y-auto px-8 pt-10 pr-14 pb-6"
          >
            {customRenderer(model)}
          </div>
        ) : isBuiltIn ? (
          activeMeta.id === "modules" ? (
            <div
              key={activeMeta.id}
              className="flock-settings-section-enter flex min-h-0 flex-1 flex-col"
            >
              <div className="flex shrink-0 items-center justify-between border-b border-border px-6 py-3.5 pr-14">
                <div className="min-w-0">
                  <h1 className="text-[16px] font-semibold tracking-tight text-foreground">
                    {activeMeta.label[resolvedLocale]}
                  </h1>
                  <p className="truncate text-xs text-muted-foreground">
                    {activeMeta.description[resolvedLocale]}
                  </p>
                </div>
              </div>
              <div className="min-h-0 flex-1 overflow-y-auto">
                {returnToProjects && <div className="mx-auto max-w-4xl px-4 pt-3">{returnToProjects}</div>}
                <ModulesPage
                  online={model.online}
                  modules={model.modules}
                  loading={model.modulesLoading}
                  error={model.modulesError}
                  actionErrors={model.moduleActionErrors}
                  busyById={model.moduleBusyById}
                  onRefresh={model.refreshModules}
                  onInstall={model.handleInstallModule}
                  onUpdate={model.handleUpdateModule}
                  onUninstall={model.handleUninstallModule}
                  onToggleEnabled={model.handleToggleModuleEnabled}
                />
              </div>
            </div>
          ) : (
            <div
              key={activeMeta.id}
              className="flock-settings-section-enter min-h-0 flex-1 overflow-y-auto px-8 pt-10 pr-14 pb-6"
            >
              {activeMeta.id === "general" ? (
                <GeneralPanel model={model} />
              ) : (
                <AppearancePanel />
              )}
            </div>
          )
        ) : (
          <div
            key={activeMeta.id}
            className="flock-settings-section-enter flex min-h-0 flex-1 flex-col"
          >
            <div className="flex shrink-0 items-center justify-between border-b border-border px-6 py-3.5 pr-14">
              <div className="min-w-0">
                <h1 className="text-[16px] font-semibold tracking-tight text-foreground">
                  {activeMeta.label[resolvedLocale]}
                </h1>
                <p className="truncate text-xs text-muted-foreground">
                  {activeMeta.description[resolvedLocale]}
                </p>
              </div>
              {returnToProjects}
            </div>
            <div className="relative flex min-h-0 flex-1 flex-col overflow-auto">
              {activeMeta.id === "projects" && (
                <ProjectsPage
                  key={JSON.stringify([model.desktop.scopeId, pull])}
                  creation={{
                    pending: projectWriteScope === model.desktop.scopeId,
                    create: async body => {
                      // A project creation may outlive the settings panel that started it.
                      const scope = model.desktop.scopeId;
                      setProjectWriteScope(scope);
                      try {
                        return await model.handleCreateWorktree(body);
                      } finally {
                        setProjectWriteScope(current => current === scope ? undefined : current);
                      }
                    },
                    // This native command only chooses a directory. It never changes the database.
                    chooseFolder: model.tauriEnv ? async () => {
                      const { invoke } = await import("@tauri-apps/api/core");
                      return invoke<string | null>("choose_database_directory");
                    } : undefined,
                  }}
                  extensions={{
                    location: previousProject?.location,
                    remember: location => setSavedProject({
                      scope: model.desktop.scopeId, location,
                      pull: !pull && location.root === previousProject?.location.root ? previousProject.pull : undefined,
                    }),
                    openRoom: roomId => {
                      onClose();
                      model.desktop.navigate({ tab: "rooms", roomId });
                    },
                    openGoal,
                    newRoom: (workspace, worktreeId) => {
                      onClose();
                      model.desktop.navigate({ tab: "rooms", newRoom: { workspace, worktreeId } });
                    },
                    newGoal: workspace => {
                      model.desktop.navigate({ tab: "goals", newGoalWorkspace: workspace });
                      leaveProject("goals");
                    },
                    sessionAction: (peerId, sessionId) => model.tauriEnv &&
                      model.peers.some(p => p.id === peerId && p.endpoint.kind === "local" && p.harness_kind !== "cloud") &&
                      <SessionButton peerId={peerId} sessionId={sessionId} peers={model.peers} sessions={model.sessions} />,
                    initialRoot: pull?.root,
                    initialPanel: pull ? "pulls" : undefined,
                    renderPullRequests: context => (
                      <PullRequests key={context.project.repoRoot} {...context} api={api} target={pull ?? previousProject?.pull}
                        onLeave={target => {
                          const last = previousProject?.location;
                          const root = context.project.repoRoot;
                          const location: ProjectLocation = last?.root === root
                            ? { ...last, panel: "pulls" } : { root, panel: "pulls", query: "", attention: false };
                          setSavedProject({ scope: model.desktop.scopeId, location, pull: target });
                        }}
                        assignment={{ peers: model.peers, createGoal: model.handleCreateGoal, openGoal }} />
                    ),
                  }}
                  locale={resolvedLocale}
                  online={model.online}
                  sleeping={model.sleeping}
                  failedReads={model.failedReads}
                  rooms={model.rooms}
                  goals={model.goals}
                  peers={model.peers}
                  sessions={model.sessions}
                  onOpenModules={() => leaveProject("modules")}
                  listWorktrees={api.listWorktrees}
                  refreshAll={model.refreshAll}
                />
              )}
              {RoutePage && <RoutePage model={model} />}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
