import type { ResolvedLocale } from "../../preferences";

export const settingsMessages = {
  en: {
    resetTitle: "Reset appearance settings?",
    resetDescription:
      "This restores the local Flock Desktop appearance, language, density, motion and font settings to their defaults.",
    resetConfirm: "Reset settings",
    resetCancel: "Keep current settings",
  },
  "zh-CN": {
    resetTitle: "恢复外观设置？",
    resetDescription:
      "这会将 Flock Desktop 本机保存的外观、语言、密度、动效和字体设置恢复为默认值。",
    resetConfirm: "恢复设置",
    resetCancel: "保留当前设置",
  },
} as const satisfies Record<ResolvedLocale, Record<string, string>>;

export function getSettingsMessages(locale: ResolvedLocale) {
  return settingsMessages[locale];
}
