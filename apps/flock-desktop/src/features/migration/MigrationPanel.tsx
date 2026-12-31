import { useState } from "react";
import { ArrowRightLeft, X } from "lucide-react";
import { Button, IconButton } from "../../components/ui/Controls";
import type { ResolvedLocale } from "../../preferences";
import { ExportPanel } from "./ExportPanel";
import { parseMigration, readPackageFile, type Migration } from "./portable";
import { applyMigration, type Choices, type Local } from "./restore";
import { Review } from "./Review";
import styles from "./migration.module.css";

const issues = {
  invalid: ["Choose a valid Flock v1 JSON file up to 8 KiB.", "请选择有效的 Flock v1 JSON 文件，最大 8 KiB。"],
  storage: ["Local preferences are unavailable or invalid. Check storage and reopen.",
    "无法读取本机偏好或数据异常。请检查本地存储后重新打开。"],
  stale: ["Local settings changed. Reopen migration and preview again.", "本机设置已变化，请重新打开迁移并再次预览。"],
  restored: ["Could not apply changes. Original settings are intact.", "应用失败，原设置已保留。"],
  incomplete: ["Rollback could not be verified. Check local settings before continuing.",
    "无法确认回滚是否完整，请先检查本机设置。"],
} as const;

interface PanelProps {
  locale: ResolvedLocale;
  local: Local | null;
  onClose: () => void;
}

export function MigrationPanel({ locale, local, onClose }: PanelProps) {
  const zh = locale === "zh-CN";
  const [exporting, setExporting] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [incoming, setIncoming] = useState<Migration>();
  const [issue, setIssue] = useState<keyof typeof issues | null>(local ? null : "storage");
  const [saved, setSaved] = useState(false);

  async function load(file?: File) {
    setBusy(true);
    setIssue(null);
    try {
      setIncoming(file ? await readPackageFile(file) : parseMigration(text));
      setText("");
    } catch {
      setIssue("invalid");
    } finally {
      setBusy(false);
    }
  }

  function apply(choices: Choices) {
    if (!local || !incoming) return;
    try {
      applyMigration(window.localStorage, local, incoming, choices);
    } catch (error) {
      const code = error instanceof Error ? error.message : "";
      setIssue(code === "restored" || code === "stale" || code === "incomplete" || code === "invalid"
        ? code : "storage");
      return;
    }
    // Preferences and the rooms sidebar both initialize from storage on mount.
    setIssue(null);
    setSaved(true);
    window.location.reload();
  }

  const locked = issue === "incomplete" || issue === "stale" || issue === "storage";
  return (
    <div className={styles.panel}>
      <div className={styles.actions}>
        <h2 id="migration-title" className={styles.row}>
          <ArrowRightLeft size={18} aria-hidden="true" />
          {zh ? "偏好迁移" : "Migrate preferences"} · v1
        </h2>
        <IconButton aria-label={zh ? "关闭" : "Close"} onClick={onClose}><X size={16} /></IconButton>
      </div>
      <p className={styles.hint}>
        {zh ? "仅迁移外观、语言、字体偏好和指定的侧栏折叠状态。不含文件、角色、工作流或连接信息。请在新设备上重新授权连接。"
          : "Only appearance, language, fonts and selected sidebar collapse states transfer. Files, roles, workflows and connections are excluded. Reauthorize connections on the new device."}
      </p>
      {saved && <p role="status">{zh ? "已保存。如窗口未刷新，请手动重新加载。" : "Saved. Reload manually if the window stays open."}</p>}
      {local && !locked && !saved && (incoming ? (
        <Review locale={locale} local={local} incoming={incoming} onApply={apply}
          onBack={() => { setIncoming(undefined); setIssue(null); }} />
      ) : (
        <>
          <div className={styles.row}>
            {[false, true].map(isExport => (
              <Button key={String(isExport)} disabled={busy} aria-pressed={isExport === exporting}
                variant={isExport === exporting ? "primary" : "default"}
                onClick={() => { setExporting(isExport); setIssue(null); setText(""); }}>
                {isExport ? (zh ? "导出" : "Export") : (zh ? "导入" : "Import")}
              </Button>
            ))}
          </div>
          {exporting ? <ExportPanel local={local} locale={locale} /> : (
            <>
              <label className={styles.file}>
                {zh ? "打开 JSON 文件预览" : "Open a JSON file to preview"}
                <input type="file" accept=".json,application/json" disabled={busy}
                  onChange={event => {
                    const file = event.target.files?.[0];
                    event.target.value = "";
                    if (file) void load(file);
                  }} />
              </label>
              <label className={styles.paths}>
                {zh ? "或粘贴迁移包 · 最大 8 KiB" : "Or paste a migration package · 8 KiB maximum"}
                <textarea rows={5} value={text} disabled={busy} spellCheck={false} autoComplete="off"
                  className={styles.text} onChange={event => {
                    setText(event.target.value);
                    setIssue(null);
                  }} />
              </label>
              <div className={styles.actions}>
                <span className={styles.hint}>{zh ? "预览不会修改本机设置。" : "Preview leaves local settings unchanged."}</span>
                <Button disabled={busy || !text.trim()} onClick={() => void load()}>
                  {zh ? "预览 JSON" : "Preview JSON"}
                </Button>
              </div>
            </>
          )}
        </>
      ))}
      {issue && <p className={styles.issue} role="alert">{issues[issue][zh ? 1 : 0]}</p>}
    </div>
  );
}
