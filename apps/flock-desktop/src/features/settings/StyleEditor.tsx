import { useEffect, useId, useState, useSyncExternalStore } from "react";
import { Braces, ChevronDown, Eye, RotateCcw } from "lucide-react";
import { Button } from "../../components/ui/button";
import { usePreferences } from "../../PreferencesContext";
import {
  cancelStylePreview, getStyleState, previewStyles, saveStyles, StyleError, subscribeStyles,
} from "../../styleOverrides";
import { variables, light, dark, base, buttons, fields, controls, scrollbars } from "../../styles/defaults.json";

const example = JSON.stringify({
  version: 1,
  variables: { "--font-size-base": "15px" },
  light: { "--primary": "#09685b" },
  dark: { "--primary": "#58d9bd" },
  rules: { button: { "letter-spacing": "0.03em" } },
}, null, 2);

function variableDefaults(group: Record<string, string>) {
  return Object.fromEntries(Object.entries(group).filter(([key]) => key.startsWith("--")));
}

const errors = {
  en: {
    json: "Invalid JSON. Check quotes, commas and brackets.",
    version: "Use version 1.",
    field: "Unknown field. Use variables, light, dark or rules.",
    object: "Expected a JSON object.",
    selector: "Invalid CSS selector.",
    property: "Use a --variable name or a kebab-case CSS property under rules.",
    value: "Enter a valid CSS value as a string, without !important.",
    resource: "External resources, escapes and comments are disabled.",
    storage: "Local storage is unavailable or full. Changes could not be saved.",
  },
  "zh-CN": {
    json: "JSON 格式错误，请检查引号、逗号和括号。",
    version: "版本号应为数字 1。",
    field: "未知字段。请使用 variables、light、dark 或 rules。",
    object: "此处应为 JSON 对象。",
    selector: "无效的 CSS 选择器。",
    property: "变量名以 -- 开头，rules 下的 CSS 属性使用连字符命名。",
    value: "请用字符串填写有效的 CSS 值，无需 !important。",
    resource: "不支持外部资源、转义符或注释。",
    storage: "本地存储不可用或已满，无法保存更改。",
  },
};

export function StyleEditor() {
  const { resolvedLocale } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const id = useId();
  const { saved, preview, paused, error } = useSyncExternalStore(subscribeStyles, getStyleState, getStyleState);
  const [open, setOpen] = useState(Boolean(error || paused));
  const [draft, setDraft] = useState(saved ?? "");
  const [issue, setIssue] = useState(error);
  const [confirm, setConfirm] = useState(false);
  const [reference, setReference] = useState(false);
  const dirty = draft !== (saved ?? "");

  useEffect(() => {
    if (!preview) return;
    function cancel(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        event.preventDefault();
        cancelStylePreview();
      }
    }
    window.addEventListener("keydown", cancel, true);
    return () => {
      window.removeEventListener("keydown", cancel, true);
      cancelStylePreview();
    };
  }, [preview]);

  function edit(value: string) {
    cancelStylePreview();
    setDraft(value);
    setIssue(null);
    setConfirm(false);
  }

  function apply(action: "preview" | "save" | "reset") {
    try {
      if (action === "preview") previewStyles(draft);
      else if (action === "reset") {
        saveStyles(null);
        edit("");
      } else saveStyles(draft);
      setIssue(null);
      setConfirm(false);
    } catch (reason) {
      setIssue(reason instanceof StyleError ? reason : new StyleError("value"));
    }
  }

  const status = preview ? (zh ? "预览中 · Esc 取消" : "Previewing · Esc to cancel")
    : paused ? (zh ? "已暂停" : "Paused")
    : issue ? (zh ? "待修复" : "Needs attention")
    : dirty ? (zh ? "未保存" : "Unsaved")
    : saved !== null ? (zh ? "已保存" : "Saved") : (zh ? "默认" : "Default");

  return (
    <section className="min-w-0 rounded-2xl border border-[var(--separator)] bg-[var(--surface)] shadow-[var(--surface-shadow)]">
      <button type="button" aria-expanded={open} aria-controls={id}
        onClick={() => { cancelStylePreview(); setConfirm(false); setOpen(!open); }}
        className="flex w-full cursor-pointer items-center gap-3 rounded-2xl px-4 py-3.5 text-left focus-visible:ring-2 focus-visible:ring-ring">
        <Braces className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span className="min-w-0 flex-1">
          <span className="block text-[13px] font-medium text-foreground">{zh ? "自定义样式" : "Custom styles"}</span>
          <span className="block text-xs text-muted-foreground">
            {zh ? "用 JSON 修改主题变量和 CSS 属性。" : "Override theme variables and CSS properties with JSON."}
          </span>
        </span>
        <span role="status" className="text-xs text-muted-foreground">{status}</span>
        <ChevronDown aria-hidden="true" className={open ? "size-4 rotate-180" : "size-4"} />
      </button>
      <div id={id} hidden={!open} className="space-y-3 border-t border-[var(--separator)] p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <label htmlFor={id + "-input"} className="text-[13px] font-medium">{zh ? "样式 JSON" : "Style JSON"}</label>
          <div className="flex flex-wrap gap-1">
            {!draft.trim() && <Button size="sm" variant="secondary" onClick={() => edit(example)}>
              {zh ? "填入示例" : "Use example"}
            </Button>}
            <Button size="sm" variant="ghost" aria-expanded={reference} onClick={() => setReference(!reference)}>
              {reference ? (zh ? "收起默认值" : "Hide defaults") : (zh ? "查看默认值" : "View defaults")}
            </Button>
          </div>
        </div>
        {reference && <pre className="max-h-48 overflow-auto rounded-lg bg-muted p-3 font-mono text-xs" tabIndex={0}>
          {JSON.stringify({
            version: 1, variables, light: variableDefaults(light), dark: variableDefaults(dark),
            rules: { ...base, ...controls, ...buttons, ...fields, ...scrollbars },
          }, null, 2)}
        </pre>}
        <textarea id={id + "-input"} spellCheck={false} autoCapitalize="off" autoCorrect="off"
          aria-invalid={Boolean(issue)} aria-describedby={id + "-help" + (issue ? " " + id + "-error" : "")}
          className="block min-h-40 w-full resize-y rounded-lg border border-input bg-background p-3 font-mono text-[13px] leading-5 text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring aria-invalid:border-destructive"
          rows={10} placeholder={example} value={draft} onChange={event => edit(event.target.value)} />
        {issue && <p id={id + "-error"} role="alert" className="text-xs wrap-anywhere text-destructive">
          {issue.path && <code className="mr-2">{issue.path}</code>}{errors[resolvedLocale][issue.kind]}
        </p>}
        <p id={id + "-help"} className="text-xs leading-relaxed text-muted-foreground">
          {zh ? "只写需要覆盖的项。light 和 dark 优先于 variables。rules 按选择器设置普通属性。仅保存在本机。"
            : "Only include changes. Light and dark override variables. Use rules for CSS selectors. Saved on this device."}
          {" "}{zh ? "按 Ctrl+Shift+逗号或 ⌘+Shift+逗号暂停样式。" : "Pause styles with Ctrl+Shift+Comma or ⌘+Shift+Comma."}
        </p>
        {confirm ? (
          <div className="flex flex-wrap items-center justify-end gap-2">
            <span className="mr-auto text-xs">{zh ? "清除已保存的样式和草稿？" : "Remove saved styles and the draft?"}</span>
            <Button variant="outline" size="sm" onClick={() => setConfirm(false)}>{zh ? "取消" : "Cancel"}</Button>
            <Button variant="destructive" size="sm" onClick={() => apply("reset")}>{zh ? "确认清除" : "Remove styles"}</Button>
          </div>
        ) : (
          <div className="flex flex-wrap items-center justify-end gap-2">
            <Button size="sm" variant="ghost" className="mr-auto" disabled={!draft && saved === null}
              onClick={() => { cancelStylePreview(); setConfirm(true); }}>
              <RotateCcw aria-hidden="true" />{zh ? "恢复默认样式" : "Reset styles"}
            </Button>
            {dirty && <Button size="sm" variant="ghost" onClick={() => { edit(saved ?? ""); setIssue(error); }}>
              {zh ? "放弃修改" : "Discard"}
            </Button>}
            <Button size="sm" variant="outline" disabled={!draft.trim()} onClick={() => preview ? cancelStylePreview() : apply("preview")}>
              <Eye aria-hidden="true" />{preview ? (zh ? "取消预览" : "Cancel preview") : (zh ? "预览" : "Preview")}
            </Button>
            <Button size="sm" disabled={!draft.trim() || (!dirty && !paused && !preview)} onClick={() => apply("save")}>
              {zh ? "保存样式" : "Save styles"}
            </Button>
          </div>
        )}
      </div>
    </section>
  );
}
