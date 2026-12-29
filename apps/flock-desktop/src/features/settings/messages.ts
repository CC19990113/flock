import type { ResolvedLocale } from "../../preferences";

export const settingsMessages = {
  en: {
    faqLink: "Settings guide & FAQ",
    resetTitle: "Reset appearance settings?",
    resetDescription:
      "This restores the local Flock Desktop appearance, language, density, motion and font settings to their defaults.",
    resetConfirm: "Reset settings",
    resetCancel: "Keep current settings",
  },
  "zh-CN": {
    faqLink: "设置指南与常见问题",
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

export const updateMessages = {
  en: {
    confirm: "Install this update?",
    impact: "Save your work first. Flock may quit and restart automatically. You can cancel now. Once started, the update cannot be cancelled here.",
    cancel: "Cancel",
    mac: "macOS checks the signing team and Gatekeeper approval. An ad-hoc build or an unnotarized package may fail these checks. Use a signed, notarized release from the official page.",
    unconfirmed: "No new check result was received. Please try again.",
    stale: "The previous result is out of date. Check again before installing.",
    changed: "The update changed during review. Check the version and package again.",
    invalidLink: "This release link could not be verified. Check for updates again.",
    unavailable: "No verified in-app package is available. Check the official release page.",
    progress: {
      downloading: "Downloading update", verifying: "Verifying download", installing: "Installing update",
      restarting: "Restarting Flock", opened_installer: "Installer opened. Finish the installation manually, then check again.",
      unknown: "Update in progress",
    },
    recovery: {
      network: "Check your connection and retry. If the release service is unavailable, try again later.",
      permission: "Check write access to the installation and temporary folders, or ask your administrator.",
      manifest: "The release checksum list is missing or invalid. Wait for a corrected official release.",
      digest: "The download does not match its checksum. Do not install it. Check for a fresh official download.",
      signature: "Signature verification failed. Stop and obtain a signed package from the official release page.",
      helper: "The installer could not start. Check permissions or use the verified official installer.",
      other: "Check for updates again. If this continues, consult the official release page.",
    },
  },
  "zh-CN": {
    confirm: "确认安装此更新？",
    impact: "请先保存工作。Flock 可能自动退出并重启。现在可以取消，开始后无法在此中止更新。",
    cancel: "取消",
    mac: "macOS 会核对签名团队和 Gatekeeper 评估结果。临时签名（ad-hoc）构建或未公证的安装包可能无法通过检查。请从官方发布页获取已签名并公证的版本。",
    unconfirmed: "未收到新的检查结果，请重试。",
    stale: "上次检查结果已过期，请重新检查后再安装。",
    changed: "更新信息已变化，请重新核对版本和安装包。",
    invalidLink: "无法验证发布页地址，请重新检查更新。",
    unavailable: "暂无可验证的应用内安装包，请查看官方发布页。",
    progress: {
      downloading: "正在下载更新", verifying: "正在校验下载文件", installing: "正在安装更新",
      restarting: "正在重启 Flock", opened_installer: "已打开安装程序。请手动完成安装，然后重新检查。",
      unknown: "正在更新",
    },
    recovery: {
      network: "请检查网络连接并重试。若发布服务暂时不可用，请稍后再试。",
      permission: "请检查安装目录和临时目录的写入权限，或联系管理员。",
      manifest: "发布包缺少有效的校验清单，请等待官方修复后再试。",
      digest: "下载内容与 SHA-256 摘要不符，请勿安装该文件。请重新检查官方发布包。",
      signature: "签名验证失败，请停止安装并从官方发布页获取已签名的安装包。",
      helper: "无法启动安装程序，请检查权限或使用经验证的官方安装程序。",
      other: "请重新检查更新。若问题持续，请查看官方发布页。",
    },
  },
} as const;
