export interface RosterViewMessages {
  unsavedTitle: string;
  unsavedDescription: string;
  saveAndContinue: string;
  discardAndContinue: string;
  stayHere: string;
}

const messages: Record<"en" | "zh-CN", RosterViewMessages> = {
  en: {
    unsavedTitle: "Unsaved peer changes",
    unsavedDescription: "This peer has local changes. Choose how to continue.",
    saveAndContinue: "Save and continue",
    discardAndContinue: "Discard and continue",
    stayHere: "Stay here",
  },
  "zh-CN": {
    unsavedTitle: "节点改动尚未保存",
    unsavedDescription: "当前节点有本地改动，请选择下一步操作。",
    saveAndContinue: "保存并继续",
    discardAndContinue: "放弃并继续",
    stayHere: "留在当前",
  },
};

export function getRosterViewMessages(locale: string): RosterViewMessages {
  return locale === "zh-CN" ? messages["zh-CN"] : messages.en;
}
