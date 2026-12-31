import type { AppPreferences, ResolvedLocale } from "../../preferences";
import type { Field } from "./portable";

export const labels = {
  en: {
    theme: "Theme", locale: "Language", density: "Density", motion: "Motion",
    fontFamily: "Interface font", monoFamily: "Code font", fontSize: "Font size",
  },
  "zh-CN": {
    theme: "主题", locale: "语言", density: "密度", motion: "动效",
    fontFamily: "界面字体", monoFamily: "等宽字体", fontSize: "字号",
  },
} satisfies Record<ResolvedLocale, Record<Field, string>>;

const values: Record<AppPreferences[Field], [string, string]> = {
  system: ["System", "跟随系统"], light: ["Light", "浅色"], dark: ["Dark", "深色"],
  "zh-CN": ["简体中文", "简体中文"], en: ["English", "English"],
  comfortable: ["Comfortable", "宽松"], compact: ["Compact", "紧凑"], reduce: ["Reduced", "减少"],
  humanist: ["Humanist", "人文"], serif: ["Serif", "衬线"], mono: ["Monospace", "等宽"],
  sf_mono: ["SF Mono", "SF Mono"], jetbrains: ["JetBrains Mono", "JetBrains Mono"],
  fira: ["Fira Code", "Fira Code"], menlo: ["Menlo", "Menlo"],
  sm: ["Small", "小"], md: ["Medium", "中"], lg: ["Large", "大"], xl: ["Extra large", "特大"],
};

export function display(value: AppPreferences[Field], locale: ResolvedLocale) {
  return values[value][locale === "en" ? 0 : 1];
}
