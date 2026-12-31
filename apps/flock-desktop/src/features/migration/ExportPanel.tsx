import { useState } from "react";
import { Download } from "lucide-react";
import { Button } from "../../components/ui/Controls";
import type { ResolvedLocale } from "../../preferences";
import { display, labels } from "./labels";
import { exportMigration, fields, maxWorkspaces } from "./portable";
import type { Local } from "./restore";
import styles from "./migration.module.css";

export function ExportPanel({ local, locale }: { local: Local; locale: ResolvedLocale }) {
  const zh = locale === "zh-CN";
  const [selected, setSelected] = useState<string[]>([]);
  const [failed, setFailed] = useState(false);
  const text = exportMigration(local.preferences, selected.length);

  function download() {
    setFailed(false);
    try {
      const url = URL.createObjectURL(new Blob([text], { type: "application/json" }));
      const link = document.createElement("a");
      link.download = "flock-preferences-v1.json";
      link.href = url;
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch {
      setFailed(true);
    }
  }

  return (
    <>
      <dl className={styles.summary}>
        {fields.map(key => (
          <div key={key}>
            <dt>{labels[locale][key]}</dt>
            <dd>{display(local.preferences[key], locale)}</dd>
          </div>
        ))}
      </dl>
      <details className={styles.details}>
        <summary>
          {zh ? "侧栏中已折叠的工作区" : "Collapsed workspaces in the sidebar"} · {selected.length}/{local.workspaces.length}
        </summary>
        <p className={styles.hint}>
          {zh ? "最多选 50 项。仅导出数量，请按编号记下对应关系。源路径只在这里显示。"
            : "Select up to 50. Only the count is exported. Note the numbers for mapping. Source paths stay here."}
        </p>
        {local.workspaces.map(path => {
          const index = selected.indexOf(path);
          return (
            <label className={styles.row} key={path}>
              <input type="checkbox" checked={index !== -1}
                disabled={index === -1 && selected.length >= maxWorkspaces}
                onChange={event => setSelected(event.target.checked
                  ? [...selected, path] : selected.filter(item => item !== path))} />
              {index !== -1 && <strong>#{index + 1}</strong>}
              <bdi>{path}</bdi>
            </label>
          );
        })}
      </details>
      <details className={styles.details} open={failed || undefined}>
        <summary>{zh ? "查看或复制 JSON" : "View or copy JSON"}</summary>
        <textarea className={styles.text} rows={8} aria-label="JSON" value={text} readOnly
          spellCheck={false} onFocus={event => event.target.select()} />
      </details>
      {failed && <p role="alert">{zh ? "下载失败，请复制上方文本。" : "Download failed. Copy the text above."}</p>}
      <div className={styles.actions}>
        <span className={styles.hint}>{zh ? "无法下载时，可直接复制 JSON。" : "If downloads are unavailable, copy the JSON."}</span>
        <Button variant="primary" onClick={download}><Download size={15} />{zh ? "下载 JSON" : "Download JSON"}</Button>
      </div>
    </>
  );
}
