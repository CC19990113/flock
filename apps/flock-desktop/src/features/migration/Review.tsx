import { useState } from "react";
import { Button } from "../../components/ui/Controls";
import type { ResolvedLocale } from "../../preferences";
import { display, labels } from "./labels";
import { fields, type Field, type Migration } from "./portable";
import { preview, type Choices, type Local } from "./restore";
import styles from "./migration.module.css";

interface ReviewProps {
  local: Local;
  locale: ResolvedLocale;
  incoming: Migration;
  onBack: () => void;
  onApply: (choices: Choices) => void;
}

export function Review({ local, locale, incoming, onBack, onApply }: ReviewProps) {
  const zh = locale === "zh-CN";
  const [replace, setReplace] = useState<Field[]>([]);
  const [paths, setPaths] = useState<(string | null)[]>(() => Array(incoming.collapsedWorkspaces).fill(null));
  const choices = { replace, paths };
  const { conflicts, patch, additions, mappings, blocked } = preview(local, incoming, choices);
  const changed = Object.keys(patch).length;
  const mappingLabels = {
    skip: zh ? "跳过" : "Skip",
    add: zh ? "将折叠" : "Collapse",
    existing: zh ? "已折叠，保留" : "Already collapsed",
    duplicate: zh ? "目标重复，请修改或跳过" : "Duplicate. Change or skip.",
    invalid: zh ? "请填入安全的绝对路径" : "Enter a safe absolute path.",
  };

  function setPath(index: number, value: string | null) {
    setPaths(paths.map((path, i) => i === index ? value : path));
  }

  return (
    <>
      <div className={styles.actions}>
        <strong>{zh ? "差异" : "Differences"} · {conflicts.length}</strong>
        {conflicts.length > 0 && (
          <label className={styles.row}>
            <input type="checkbox" checked={changed === conflicts.length}
              onChange={event => setReplace(event.target.checked ? conflicts : [])} />
            {zh ? "采用全部差异" : "Use all changes"}
          </label>
        )}
      </div>
      <table className={styles.table}>
        <thead>
          <tr>
            <th>{zh ? "偏好" : "Setting"}</th>
            <th>{zh ? "本机" : "Local"}</th>
            <th>{zh ? "导入值" : "Incoming"}</th>
            <th>{zh ? "采用导入值" : "Use incoming"}</th>
          </tr>
        </thead>
        <tbody>
          {fields.map(key => (
            <tr key={key} data-selected={replace.includes(key)}>
              <th scope="row">{labels[locale][key]}</th>
              <td>{display(local.preferences[key], locale)}</td>
              <td>{display(incoming.preferences[key], locale)}</td>
              <td>
                {conflicts.includes(key) ? (
                  <input type="checkbox" checked={replace.includes(key)}
                    aria-label={(zh ? "采用导入值 · " : "Use incoming · ") + labels[locale][key]}
                    onChange={event => setReplace(event.target.checked
                      ? [...replace, key] : replace.filter(item => item !== key))} />
                ) : <span className={styles.hint}>{zh ? "相同" : "Same"}</span>}
              </td>
            </tr>
          ))}
        </tbody>
      </table>

      {paths.length > 0 && (
        <div className={styles.paths}>
          <strong>{zh ? "侧栏工作区映射" : "Sidebar workspace mapping"}</strong>
          <p className={styles.hint}>
            {zh ? "按导出编号填写本机绝对路径。只影响侧栏折叠状态，不检查目录是否存在，也不移动文件。"
              : "Use local absolute paths in export order. Only sidebar collapse state changes. Folders are not checked or moved."}
          </p>
          {paths.map((path, index) => {
            const label = (zh ? "映射工作区 #" : "Map workspace #") + (index + 1);
            const state = mappings[index];
            const invalid = state === "invalid" || state === "duplicate";
            return (
              <div className={styles.mapping} key={index}>
                <div className={styles.actions}>
                  <label className={styles.row}>
                    <input type="checkbox" checked={path !== null}
                      onChange={event => setPath(index, event.target.checked ? "" : null)} />
                    {label}
                  </label>
                  <span id={"mapping-" + index} className={invalid ? styles.issue : styles.hint}>
                    {mappingLabels[state]}
                  </span>
                </div>
                {path !== null && (
                  <input type="text" className={styles.text} aria-label={label}
                    aria-describedby={"mapping-" + index} aria-invalid={invalid}
                    value={path} placeholder="/Projects/Example" autoComplete="off" spellCheck={false}
                    onChange={event => setPath(index, event.target.value)} />
                )}
              </div>
            );
          })}
        </div>
      )}
      <p className={styles.hint}>
        {zh ? "未勾选的项目保持原样。应用后会重新加载窗口，请先保存未完成的编辑。"
          : "Unchecked items stay local. Applying reloads the window. Save unfinished edits first."}
      </p>
      <div className={styles.actions}>
        <Button onClick={onBack}>{zh ? "返回" : "Back"}</Button>
        <span role="status">{zh ? "偏好" : "Settings"} +{changed} · {zh ? "折叠" : "Collapse"} +{additions.length}</span>
        <Button variant="primary" disabled={blocked || changed + additions.length === 0}
          onClick={() => onApply(choices)}>{zh ? "应用并重新加载" : "Apply and reload"}</Button>
      </div>
    </>
  );
}
