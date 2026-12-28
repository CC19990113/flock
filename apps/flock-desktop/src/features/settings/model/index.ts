import type { InstallUpdateResult, UpdateCheckResult, UpdateProgressPayload } from "../../../types";

export type SettingsAction = () => void | Promise<void>;

export interface SettingsPageProps {
  currentVersion?: string;
  updateInfo?: UpdateCheckResult | null;
  checkingUpdate?: boolean;
  installingUpdate?: boolean;
  updateProgress?: UpdateProgressPayload | null;
  updateError?: string | null;
  onCheckUpdate?: SettingsAction;
  onInstallUpdate?: () => void | Promise<void | InstallUpdateResult>;
  onOpenReleaseUrl?: (url: string) => void | Promise<void>;
  onReplayOnboarding?: SettingsAction;
  sleeping?: boolean;
  idleSleepMinutes?: number;
  sleepBusy?: boolean;
  powerError?: string | null;
  onChangeIdleSleepMinutes?: (minutes: number) => void | Promise<void>;
  onSleepDaemon?: SettingsAction;
  onWakeDaemon?: SettingsAction;
  /** Allows the shell or an isolated test to provide the runtime environment. */
  inDesktop?: boolean;
}

export function formatUpdateBytes(bytes?: number | null): string {
  if (!bytes || bytes <= 0) return "";
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

export function errorMessage(reason: unknown): string {
  if (reason instanceof Error && reason.message) return reason.message;
  if (typeof reason === "string" && reason.trim()) return reason;
  return String(reason || "Unknown error");
}
