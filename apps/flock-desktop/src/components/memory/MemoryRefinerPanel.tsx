import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  memoryModelApi as api, type RefinerConfig, type RefinerFeatures, type RefinerTestResult, type RefinerUpdate,
} from "./memoryModelApi";
import {
  fieldClass, ModePicker, ModelField, ModelKeyField, modelText, selectClass, type TakeKey, TaskError, Toggle,
  useModelTask, type ModelLocale,
} from "./MemoryModelControls";

interface Props {
  locale?: ModelLocale;
  initialConfig?: RefinerConfig;
}

export function MemoryRefinerPanel({ locale = "zh", initialConfig }: Props) {
  const t = modelText(locale);
  const [config, setConfig] = useState(initialConfig);
  const [saveRevision, setSaveRevision] = useState(0);
  const [editorRevision, setEditorRevision] = useState(0);
  const [saved, setSaved] = useState(false);
  const [result, setResult] = useState<RefinerTestResult>();
  const { pending, error, run } = useModelTask();
  const load = useCallback(() => run("load", async signal => {
    const data = await api.refinerConfig(signal);
    if (signal.aborted) return;
    setConfig(data);
    setEditorRevision(saveRevision);
  }), [run, saveRevision]);

  useEffect(() => {
    if (!initialConfig || saveRevision) void load();
  }, [initialConfig, saveRevision, load]);

  function save(body: RefinerUpdate) {
    setResult(undefined);
    setSaved(false);
    void run("save", async signal => {
      await api.saveRefiner(body, signal);
      if (signal.aborted) return;
      setSaved(true);
      setSaveRevision(value => value + 1);
    });
  }

  function test() {
    setResult(undefined);
    setSaved(false);
    void run("test", async signal => {
      const response = await api.testRefiner(signal);
      if (!signal.aborted) setResult(response);
    });
  }

  return (
    <section aria-label={t("记忆精炼", "Memory refiner")} aria-busy={!!pending}
      className="flex min-w-0 flex-col gap-3 text-xs">
      {((!config && !error) || pending === "load") && <span role="status">{t("加载中…", "Loading…")}</span>}
      {config && <RefinerEditor key={editorRevision} config={config} locale={locale} pending={pending} save={save} test={test}
        onEdit={() => { setSaved(false); setResult(undefined); }} />}
      <TaskError error={error} locale={locale} refreshing={!!config} onRetry={error?.action === "load" ? load : undefined} />
      {saved && <span role="status" className="text-muted-foreground">{t("精炼设置已保存", "Refiner settings saved")}</span>}
      {result && (
        <div role={result.ok ? "status" : "alert"} className={result.ok
          ? "rounded-lg bg-emerald-500/10 p-2 text-emerald-800 dark:text-emerald-200"
          : "rounded-lg bg-destructive/10 p-2 text-destructive"}>
          <strong>{result.ok ? t("连接成功", "Connected") : t("连接失败", "Connection failed")}</strong>
          <span className="tabular-nums"> · {result.latency_ms} ms</span>
          <div className="wrap-anywhere">{result.detail}</div>
        </div>
      )}
    </section>
  );
}

function RefinerEditor({ config, locale, pending, save, test, onEdit }: {
  config: RefinerConfig;
  locale: ModelLocale;
  pending: ReturnType<typeof useModelTask>["pending"];
  save: (body: RefinerUpdate) => void;
  test: () => void;
  onEdit: () => void;
}) {
  const t = modelText(locale);
  const [mode, setMode] = useState(config.mode);
  const [features, setFeatures] = useState(config.features);
  const [endpoint, setEndpoint] = useState(config.local_model?.endpoint ?? "");
  const [model, setModel] = useState(config.local_model?.model ?? "");
  const takeKey = useRef<TakeKey>(null);
  const peers = [...(config.available_peers ?? [])].sort((a, b) => Number(b.online) - Number(a.online));
  const [peer, setPeer] = useState(config.flock_agent?.peer_id || peers.find(p => p.online)?.id || "");
  const [timeout, setTimeoutSeconds] = useState(String(config.flock_agent?.timeout_secs ?? 30));
  const selectedPeer = peers.find(p => p.id === peer);
  const labels: Record<keyof RefinerFeatures, string> = {
    learn: t("学习", "Learn"), summarize: t("摘要", "Summarize"),
    conflicts: t("冲突检测", "Detect conflicts"), consolidate: t("整合", "Consolidate"),
  };
  const valid = mode === "off" || (mode === "local_model" ? !!endpoint.trim() && !!model.trim()
    : !!peer && Number.isSafeInteger(Number(timeout)) && Number(timeout) > 0);

  return (
    <form onChange={onEdit} onSubmit={event => {
      event.preventDefault();
      if (!valid || pending) return;
      save({
        mode, features,
        local_model: mode === "local_model" ? { endpoint: endpoint.trim(), model: model.trim(), ...takeKey.current?.() } : undefined,
        flock_agent: mode === "flock_agent" ? { peer_id: peer, timeout_secs: Number(timeout) } : undefined,
      });
    }}>
      <fieldset disabled={!!pending} className="flex min-w-0 flex-col gap-3">
        <ModePicker label={t("精炼模式", "Refiner mode")} value={mode} onChange={next => { onEdit(); setMode(next); }}
          choices={[["off", t("关闭", "Off")], ["local_model", t("本地模型", "Local model")],
            ["flock_agent", t("Flock 智能体", "Flock agent")]]} />
        <fieldset disabled={mode === "off"} className="grid grid-cols-2 gap-2 disabled:opacity-60">
          <legend className="sr-only">{t("精炼功能", "Refiner features")}</legend>
          {(Object.keys(labels) as (keyof RefinerFeatures)[]).map(key => (
            <Toggle key={key} label={labels[key]} checked={features[key]}
              onChange={checked => setFeatures({ ...features, [key]: checked })} />
          ))}
        </fieldset>
        {mode === "local_model" && (
          <>
            <ModelField type="url" label={t("服务地址", "Endpoint")} value={endpoint} required
              onChange={e => setEndpoint(e.target.value)} />
            <ModelField label={t("模型", "Model")} value={model} required onChange={e => setModel(e.target.value)} />
            <ModelKeyField locale={locale} ref={takeKey} saved={config.local_model} />
          </>
        )}
        {mode === "flock_agent" && (
          <>
            <label className={fieldClass}>
              {t("Flock 节点", "Flock peer")}
              <select value={peer} onChange={e => setPeer(e.target.value)} className={selectClass} required>
                {!peer && <option value="">{t("请选择节点", "Select a peer")}</option>}
                {peers.map(p => (
                  <option key={p.id} value={p.id} disabled={!p.online}>
                    {p.display_name || p.id} · {p.online ? t("在线", "Online") : t("离线", "Offline")}
                  </option>
                ))}
                {peer && !selectedPeer && <option value={peer} disabled>{peer} · {t("不可用", "Unavailable")}</option>}
              </select>
            </label>
            {peer && !selectedPeer?.online ? (
              <span role="status" className="text-amber-800 dark:text-amber-200">
                {t("当前节点离线或不可用，测试连接可能失败。", "Selected peer is offline or unavailable. The connection test may fail.")}
              </span>
            ) : !peers.some(p => p.online) && <span role="status">{t("暂无在线节点", "No peers online")}</span>}
            <ModelField label={t("超时（秒）", "Timeout (seconds)")} type="number" min={1} step={1}
              value={timeout} required onChange={e => setTimeoutSeconds(e.target.value)} />
          </>
        )}
        <div className="flex flex-wrap items-center gap-2">
          <Button type="submit" size="sm" disabled={!valid || !!pending}>
            {pending === "save" ? t("保存中…", "Saving…") : t("保存精炼设置", "Save refiner")}
          </Button>
          {mode !== "off" && (
            <Button size="sm" variant="outline" disabled={mode !== config.mode || !!pending} onClick={test}>
              {pending === "test" ? t("测试中…", "Testing…") : t("测试连接", "Test connection")}
            </Button>
          )}
        </div>
        {mode !== "off" && <p className="text-[11px] text-muted-foreground">
          {t("仅测试已保存的配置。", "Tests the saved configuration only.")}
        </p>}
      </fieldset>
    </form>
  );
}
