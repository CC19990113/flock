import { useCallback, useEffect, useId, useRef, useState } from "react";
import { formatBytes } from "../../api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import {
  memoryModelApi as api, type BackfillTarget, type EmbeddingCatalog, type EmbeddingConfig,
  type EmbeddingCounts, type EmbeddingStatus, type ModelDownload,
} from "./memoryModelApi";
import {
  fieldClass, ModePicker, ModelField, ModelKeyField, modelText, selectClass, type TakeKey, TaskError, Toggle,
  useModelTask, type ModelLocale,
} from "./MemoryModelControls";

interface EmbeddingData {
  status: EmbeddingStatus;
  catalog: EmbeddingCatalog | null;
}

interface Props {
  locale?: ModelLocale;
  initialData?: EmbeddingData;
}

type Pending = ReturnType<typeof useModelTask>["pending"];
type Operation = "save" | "download" | "delete" | "backfill";
type Job = { modelId: string } | { target: BackfillTarget };
type Startup = { job: Job; remaining: number };

// Count the immediate read and at most two follow-ups. Once a job is visible,
// the running flags own polling. Ignore terminal states for an older model.
function nextStartup(start: Startup | undefined, status?: EmbeddingStatus): Startup | undefined {
  if (!start || start.remaining <= 1) return;
  const { job, remaining } = start;
  if ("modelId" in job) {
    const download = status?.download;
    if (download?.model_id === job.modelId && download.state !== "idle") return;
  } else if (job.target === "vault" ? status?.vault.pending === 0 : status?.history.running) {
    return;
  }
  return { job, remaining: remaining - 1 };
}

async function getCatalog(signal: AbortSignal) {
  // Hash and HTTP settings remain usable if only the ONNX catalog is unavailable.
  return api.embeddingCatalog(signal).catch(() => null);
}

export function MemoryEmbeddingPanel({ locale = "zh", initialData }: Props) {
  const t = modelText(locale);
  const [data, setData] = useState(initialData);
  const [notice, setNotice] = useState<Operation | "vault">();
  const [startup, setStartup] = useState<Startup>();
  const [pollFailed, setPollFailed] = useState(false);
  const { pending, error, run } = useModelTask();
  const [revision, setRevision] = useState(0);
  const [saveRevision, setSaveRevision] = useState(0);
  const [editorRevision, setEditorRevision] = useState(0);
  const load = useCallback(() => run("load", async signal => {
    const [status, catalog] = await Promise.all([api.embeddingStatus(signal), getCatalog(signal)]);
    if (!signal.aborted) {
      setData({ status, catalog });
      setStartup(start => nextStartup(start, status));
      // Replace the draft only after a saved configuration has been read back.
      setEditorRevision(saveRevision);
      setPollFailed(false);
    }
  }), [run, saveRevision]);

  useEffect(() => {
    if (!initialData || revision) void load();
  }, [initialData, revision, load]);

  useEffect(() => {
    if (!data || pending) return;
    const downloading = data.status.download?.state === "downloading";
    if (!downloading && !data.status.history.running && !startup) return;
    const previousCatalog = data.catalog;
    const controller = new AbortController();
    const { signal } = controller;
    // Schedule the next read after completion, without resetting the editor.
    let timer = window.setTimeout(poll, startup ? 2000 : 3500);
    async function poll() {
      try {
        const status = await api.embeddingStatus(signal);
        const finished = (downloading && status.download?.state !== "downloading")
          || (startup && "modelId" in startup.job && status.download?.model_id === startup.job.modelId
            && status.download.state === "ready");
        const catalog = finished ? await getCatalog(signal) : previousCatalog;
        if (!signal.aborted) {
          setPollFailed(false);
          setData({ status, catalog });
          setStartup(start => nextStartup(start, status));
        }
      } catch {
        if (!signal.aborted) {
          setPollFailed(true);
          if (startup) setStartup(start => nextStartup(start));
          else timer = window.setTimeout(poll, 8000);
        }
      }
    }
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [data, pending, startup]);

  function perform(action: Operation, task: (signal: AbortSignal) => Promise<void>, job?: Job) {
    setNotice(undefined);
    void run(action, async signal => {
      await task(signal);
      if (signal.aborted) return;
      setNotice(job && "target" in job && job.target === "vault" ? "vault" : action);
      if (job) setStartup({ job, remaining: 3 });
      if (action === "save") setSaveRevision(value => value + 1);
      setRevision(value => value + 1);
    });
  }

  const notices = {
    save: t("向量设置已保存", "Embedding settings saved"),
    download: t("已提交下载请求", "Download requested"),
    delete: t("已删除模型", "Model deleted"),
    backfill: t("已提交回填请求", "Backfill requested"),
    vault: t("已提交记忆库回填请求，可点击“刷新”查看最新进度。", "Vault backfill requested. Use Refresh to check progress."),
  };
  const status = data?.status;
  return (
    <section className="flex min-w-0 flex-col gap-3 text-xs" aria-label={t("向量模型", "Embeddings")} aria-busy={!!pending}>
      {((!data && !error) || pending === "load") && <span role="status">{t("加载中…", "Loading…")}</span>}
      <TaskError error={error} locale={locale} refreshing={!!data} onRetry={error?.action === "load" ? load : undefined} />
      {pollFailed && <span role="alert">{t("进度更新失败，可点击“刷新”重试。", "Progress update failed. Use Refresh to retry.")}</span>}
      {data && status && (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={status.ready ? "success" : "secondary"}>
              {status.ready ? t("已就绪", "Ready") : t("未就绪", "Not ready")}
            </Badge>
            <span className="min-w-0 flex-1 font-mono wrap-anywhere">{status.provider} · {status.model} · {status.dimensions}d</span>
            <Button size="sm" variant="ghost" disabled={!!pending} onClick={load}>{t("刷新", "Refresh")}</Button>
          </div>
          {status.degraded && (
            <div role="alert" className="rounded-lg bg-amber-500/12 p-2 wrap-anywhere text-amber-800 dark:text-amber-200">
              <strong>{t("向量检索已降级", "Embedding degraded")}</strong> {status.degraded_reason}
            </div>
          )}
          <EmbeddingEditor key={editorRevision} data={data} locale={locale} pending={pending} onEdit={() => setNotice(undefined)}
            save={body => perform("save", signal => api.saveEmbedding(body, signal))}
            download={body => perform("download", signal => api.downloadModel(body, signal), { modelId: body.model_id })}
            remove={id => perform("delete", signal => api.deleteModel(id, signal))} />
          {notice && <span role="status" className="text-muted-foreground">{notices[notice]}</span>}
          <IndexProgress status={status} locale={locale} pending={pending}
            backfill={target => perform("backfill", signal => api.backfill(target, signal), { target })} />
        </>
      )}
    </section>
  );
}

function Meter({ label, value, max, text }: { label: string; value: number; max?: number; text: string }) {
  const limit = max != null && max > 0 ? max : undefined;
  const amount = limit == null ? undefined : Math.min(limit, Math.max(0, value));
  return (
    <div role="progressbar" aria-label={label} aria-valuemin={0} aria-valuemax={limit}
      aria-valuenow={amount} aria-valuetext={text} className="h-1.5 overflow-hidden rounded-full bg-secondary">
      {amount != null && limit != null
        ? <div className="h-full rounded-full bg-primary transition-all" style={{ width: 100 * amount / limit + "%" }} />
        : <div className="h-full w-1/3 rounded-full bg-primary motion-safe:animate-pulse" />}
    </div>
  );
}

function IndexProgress({ status, locale, pending, backfill }: {
  status: EmbeddingStatus; locale: ModelLocale; pending: Pending; backfill: (target: BackfillTarget) => void;
}) {
  const t = modelText(locale);
  function row(label: string, counts: EmbeddingCounts) {
    const progress = `${counts.embedded} / ${counts.total}`;
    return (
      <div className="space-y-1.5">
        <div className="flex flex-wrap items-center gap-2 tabular-nums">
          <strong>{label}</strong>
          <span>{progress}</span>
          <span className="text-muted-foreground">{t("待处理", "Pending")} {counts.pending}</span>
          {counts.total === 0 && <span>{t("暂无数据", "Empty")}</span>}
        </div>
        <Meter label={label} value={counts.embedded} max={counts.total || 1} text={progress} />
      </div>
    );
  }
  const history = status.history;
  const targets: [BackfillTarget, string][] = [
    ["vault", t("回填记忆库", "Backfill vault")],
    ["history", t("回填历史", "Backfill history")],
    ["all", t("全部回填", "Backfill all")],
  ];
  return (
    <div className="flex flex-col gap-3 border-t border-border/60 pt-3">
      {row(t("记忆库", "Vault"), status.vault)}
      {row(t("历史记录", "History"), history)}
      <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
        <Badge variant={history.running ? "success" : "secondary"}>
          {history.running ? t("历史回填运行中", "History running")
            : history.enabled ? t("历史向量化已启用", "History enabled") : t("历史向量化已关闭", "History disabled")}
        </Badge>
        {t("按已保存的范围回填", "Backfill uses the saved scope")}
      </div>
      <div className="flex flex-wrap gap-1.5">
        {targets.map(([target, label]) => (
          <Button key={target} variant="outline" size="sm" disabled={!!pending || (history.running && target !== "vault")}
            onClick={() => backfill(target)}>
            {label}
          </Button>
        ))}
      </div>
      {pending === "backfill" && <span role="status">{t("正在启动回填…", "Starting backfill…")}</span>}
    </div>
  );
}

interface EditorProps {
  data: EmbeddingData;
  locale: ModelLocale;
  pending: Pending;
  save: (body: EmbeddingConfig) => void;
  download: (body: ModelDownload) => void;
  remove: (id: string) => void;
  onEdit: () => void;
}

function EmbeddingEditor({ data: { status, catalog }, locale, pending, save, download, remove, onEdit }: EditorProps) {
  const t = modelText(locale);
  const [provider, setProvider] = useState(status.provider);
  const [modelId, setModelId] = useState(status.provider === "onnx" ? status.model : "");
  const [endpoint, setEndpoint] = useState(status.endpoint ?? "");
  const [httpModel, setHttpModel] = useState(status.provider === "http" ? status.model : "");
  const [dimensions, setDimensions] = useState(status.provider === "http" ? String(status.dimensions) : "");
  const takeKey = useRef<TakeKey>(null);
  const [minimum, setMinimum] = useState(status.minimum_cosine);
  const [context, setContext] = useState(status.context_minimum_cosine);
  const [background, setBackground] = useState(status.background);
  const [all, setAll] = useState(status.history.workspaces_mode === "all");
  const [workspaces, setWorkspaces] = useState(status.history.workspaces.join("\n"));
  const [directory, setDirectory] = useState(status.local_model_dir ?? "");
  const [mirror, setMirror] = useState(() => {
    if (!status.mirror_url) return "";
    return catalog?.mirrors.find(m => m.base_url === status.mirror_url)?.id ?? "custom";
  });
  const [custom, setCustom] = useState(status.mirror_url ?? "");
  const url = mirror === "custom" ? custom.trim() : catalog?.mirrors.find(m => m.id === mirror)?.base_url;
  const models = catalog?.models ?? [];
  const selected = modelId ? models.find(m => m.id === modelId) : models.find(m => m.recommended) ?? models[0];
  const current = status.download;
  const group = useId();
  const validMirror = mirror !== "custom" || /^https?:\/\/[^\s/]+/i.test(custom.trim());
  const validDimensions = !dimensions.trim() || (Number.isSafeInteger(Number(dimensions)) && Number(dimensions) > 0);
  const valid = provider === "hash" || (provider === "http"
    ? !!endpoint.trim() && !!httpModel.trim() && validDimensions
    : validMirror && !!(selected || modelId));

  function submit() {
    const config: EmbeddingConfig = {
      provider, minimum_cosine: minimum, context_minimum_cosine: context, background,
      all_history_workspaces: all,
      history_workspaces: all ? undefined : [...new Set(workspaces.split(/\r?\n/).map(w => w.trim()).filter(Boolean))],
    };
    if (provider === "http") {
      save({ ...config, endpoint: endpoint.trim(), model: httpModel.trim(),
        dimensions: dimensions.trim() ? Number(dimensions) : undefined, ...takeKey.current?.() });
    } else if (provider === "onnx") {
      save({ ...config, model: selected?.id ?? modelId, dimensions: selected?.dimensions,
        query_prefix: selected?.query_prefix, passage_prefix: selected?.passage_prefix,
        mirror_url: url || (status.mirror_url ? "" : undefined),
        local_model_dir: directory.trim() || (status.local_model_dir ? "" : undefined) });
    } else {
      save(config);
    }
  }

  return (
    <form onChange={onEdit} onSubmit={event => {
      event.preventDefault();
      if (valid && !pending) submit();
    }}>
      <fieldset disabled={!!pending} className="flex min-w-0 flex-col gap-3">
        <ModePicker label={t("向量提供方", "Embedding provider")} value={provider}
          onChange={next => { setProvider(next); onEdit(); }}
          choices={[["hash", t("Hash 降级", "Hash fallback")], ["onnx", t("内置 ONNX", "Built-in ONNX")], ["http", "HTTP API"]]} />
        {provider === "http" && (
          <>
            <ModelField type="url" required label={t("服务地址", "Endpoint")} value={endpoint}
              onChange={e => setEndpoint(e.target.value)} />
            <div className="grid grid-cols-[minmax(0,1fr)_6rem] gap-2">
              <ModelField label={t("模型", "Model")} value={httpModel} required onChange={e => setHttpModel(e.target.value)} />
              <ModelField label={t("维度", "Dimensions")} type="number" min={1} step={1}
                value={dimensions} onChange={e => setDimensions(e.target.value)} />
            </div>
            <ModelKeyField locale={locale} saved={status} ref={takeKey} />
          </>
        )}
        {provider === "onnx" && (
          <>
            <label className={fieldClass}>
              {t("下载镜像", "Download mirror")}
              <select className={selectClass} value={mirror} onChange={e => setMirror(e.target.value)}>
                <option value="">{t("默认源", "Default source")}</option>
                {catalog?.mirrors.map(m => <option key={m.id} value={m.id}>{m.label}</option>)}
                <option value="custom">{t("自定义镜像", "Custom mirror")}</option>
              </select>
            </label>
            {mirror === "custom" && <ModelField label={t("镜像地址", "Mirror URL")} type="url" required
              aria-invalid={!validMirror} placeholder="https://" value={custom} onChange={e => setCustom(e.target.value)} />}
            <ModelField label={t("本地模型目录（可选）", "Local model directory (optional)")}
              value={directory} onChange={e => setDirectory(e.target.value)} />
            {!catalog ? <span role="alert">{t("无法加载模型目录，请刷新重试。", "Catalog unavailable. Refresh to retry.")}</span>
              : !models.length && <span role="status">{t("暂无预置模型", "No preset models")}</span>}
            {modelId && !selected && <span className="wrap-anywhere">{t("当前模型", "Current model")} · {modelId}</span>}
            {models.map(model => (
              <ModelCard key={model.id} model={model} locale={locale} group={group} selected={selected?.id === model.id}
                select={() => setModelId(model.id)}
                disabled={!!pending || current?.state === "downloading" || (!model.installed && !validMirror)}
                download={() => download({ model_id: model.id, mirror_url: url || undefined, local_dir: directory.trim() || undefined })}
                remove={() => remove(model.id)} />
            ))}
            {pending === "download" && <span role="status">{t("正在启动下载…", "Starting download…")}</span>}
            {pending === "delete" && <span role="status">{t("正在删除模型…", "Deleting model…")}</span>}
          </>
        )}
        {current && current.state !== "idle" && <DownloadProgress download={current} locale={locale} />}
        <Threshold label={t("最低余弦相似度", "Minimum cosine")} value={minimum} change={setMinimum} />
        <Threshold label={t("上下文最低余弦相似度", "Context minimum cosine")} value={context} change={setContext} />
        <Toggle label={t("后台向量化", "Background embedding")} checked={background} onChange={setBackground} />
        <Toggle label={t("包含全部历史工作区", "All history workspaces")} checked={all} onChange={setAll} />
        {!all && (
          <label className={fieldClass}>
            {t("历史工作区（每行一个）", "History workspaces (one per line)")}
            <Textarea rows={2} className="min-h-14 font-mono text-xs" value={workspaces}
              onChange={e => setWorkspaces(e.target.value)} />
          </label>
        )}
        <Button size="sm" type="submit" disabled={!valid || !!pending} className="self-start">
          {pending === "save" ? t("保存中…", "Saving…") : t("保存向量设置", "Save embeddings")}
        </Button>
      </fieldset>
    </form>
  );
}

function Threshold({ label, value, change }: { label: string; value: number; change: (value: number) => void }) {
  return (
    <label className="flex flex-col gap-1">
      <span className="flex items-center justify-between gap-2">
        {label}<span className="font-mono tabular-nums">{value.toFixed(2)}</span>
      </span>
      <input className="w-full accent-primary" type="range" min={0} max={1} step={0.01} value={value}
        onChange={e => change(Number(e.target.value))} />
    </label>
  );
}

function ModelCard({ model, locale, group, selected, select, disabled, download, remove }: {
  model: EmbeddingCatalog["models"][number];
  locale: ModelLocale;
  group: string;
  selected: boolean;
  select: () => void;
  disabled: boolean;
  download: () => void;
  remove: () => void;
}) {
  const t = modelText(locale);
  const [confirm, setConfirm] = useState(false);
  return (
    <div className="flex flex-wrap items-center gap-2 rounded-lg bg-background/65 p-2.5">
      <label className="flex min-w-0 flex-1 cursor-pointer items-start gap-2">
        <input type="radio" name={group} checked={selected} onChange={select} className="mt-1 accent-primary" />
        <span className="flex min-w-0 flex-col gap-1">
          <span className="flex flex-wrap items-center gap-1">
            <strong className="wrap-anywhere">{model.name}</strong>
            {model.recommended && <Badge variant="secondary">{t("推荐", "Recommended")}</Badge>}
            {model.installed && <Badge variant="success">{t("已安装", "Installed")}</Badge>}
          </span>
          <span className="text-[11px] wrap-anywhere text-muted-foreground tabular-nums">
            {model.dimensions}d · {model.size_mb} MB · {model.languages.join(" · ")}
          </span>
        </span>
      </label>
      {!model.installed ? (
        <Button variant="outline" size="sm" disabled={disabled} onClick={download}>
          {t("下载", "Download")}
        </Button>
      ) : confirm ? (
        <div className="flex w-full flex-wrap gap-1.5">
          <Button variant="destructive" size="sm" disabled={disabled}
            onClick={() => { setConfirm(false); remove(); }}>{t("确认删除", "Confirm deletion")}</Button>
          <Button variant="outline" size="sm" onClick={() => setConfirm(false)}>{t("取消", "Cancel")}</Button>
        </div>
      ) : (
        <Button variant="ghost" size="sm" disabled={disabled} onClick={() => setConfirm(true)}>
          {t("删除", "Delete")}
        </Button>
      )}
    </div>
  );
}

function DownloadProgress({ download, locale }: {
  download: NonNullable<EmbeddingStatus["download"]>; locale: ModelLocale;
}) {
  const t = modelText(locale);
  const { model_id, downloaded_bytes, total_bytes, state, error } = download;
  const bytes = formatBytes(downloaded_bytes) + (total_bytes ? " / " + formatBytes(total_bytes) : "");
  const label = state === "failed" ? t("下载失败", "Download failed")
    : state === "ready" ? t("下载完成", "Downloaded") : t("下载中", "Downloading");
  return (
    <div role={state === "failed" ? "alert" : "status"} className="space-y-1.5 wrap-anywhere">
      <div className="flex flex-wrap items-center justify-between gap-2 tabular-nums">
        <span>{label} · {model_id}</span><span>{bytes}</span>
      </div>
      {state === "downloading" && <Meter label={label} value={downloaded_bytes} max={total_bytes || undefined} text={bytes} />}
      {error && <p className="text-destructive">{error}</p>}
    </div>
  );
}
