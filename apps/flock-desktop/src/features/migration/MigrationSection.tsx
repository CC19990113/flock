import { ArrowRightLeft } from "lucide-react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { Button } from "../../components/ui/Controls";
import type { ResolvedLocale } from "../../preferences";
import settings from "../settings/settings.module.css";
import { MigrationPanel } from "./MigrationPanel";
import { readLocal, type Local } from "./restore";
import styles from "./migration.module.css";

function openMigration(locale: ResolvedLocale) {
  if (document.getElementById("migration-dialog")) return;

  let local: Local | null = null;
  try {
    local = readLocal(window.localStorage);
  } catch {
    // The panel provides a localized error without displaying storage contents.
  }

  const dialog = document.createElement("dialog");
  dialog.id = "migration-dialog";
  dialog.className = styles.dialog;
  dialog.dataset.slot = "dialog-content";
  dialog.setAttribute("aria-labelledby", "migration-title");
  document.body.append(dialog);
  const root = createRoot(dialog);
  dialog.addEventListener("close", () => {
    root.unmount();
    dialog.remove();
  }, { once: true });
  flushSync(() => root.render(
    <MigrationPanel local={local} locale={locale} onClose={() => dialog.close()} />
  ));
  dialog.showModal();
}

export function MigrationSection({ locale }: { locale: ResolvedLocale }) {
  const zh = locale === "zh-CN";
  return (
    <section className={settings.card} aria-labelledby="settings-migration-title">
      <div className={settings.sectionHeader}>
        <div>
          <div className={settings.title} id="settings-migration-title">
            <ArrowRightLeft size={16} aria-hidden="true" />
            {zh ? "偏好迁移" : "Migrate preferences"}
          </div>
          <div className={settings.description}>
            {zh ? "预览、导入或导出界面偏好和侧栏折叠状态。"
              : "Preview, import or export interface preferences and sidebar collapse states."}
          </div>
        </div>
        <Button onClick={() => openMigration(locale)}>{zh ? "打开迁移" : "Open migration"}</Button>
      </div>
    </section>
  );
}

// The default shell renders its own General panel instead of SettingsPage.
// Scope the alternate entry to that open center and leave nested dialogs alone.
function onSettingsShortcut(event: KeyboardEvent) {
  if (event.defaultPrevented || event.repeat || event.isComposing || event.altKey
    || event.code !== "KeyM" || !event.shiftKey || !(event.metaKey || event.ctrlKey)
    || !document.querySelector('[data-slot="settings-center"]')
    || document.querySelector('dialog[open], [data-slot="dialog-content"], [data-slot="alert-dialog-content"], [data-slot="popover-content"], [data-slot="select-content"], [data-slot="dropdown-menu-content"]')) {
    return;
  }
  event.preventDefault();
  openMigration(document.documentElement.lang === "zh-CN" ? "zh-CN" : "en");
}

if (typeof window !== "undefined" && window.addEventListener) {
  window.addEventListener("keydown", onSettingsShortcut);
  import.meta.hot?.dispose(() => window.removeEventListener("keydown", onSettingsShortcut));
}
