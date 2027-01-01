import { useCallback, useEffect, useId, useRef, useState } from "react";
import { formatBytes } from "../../api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { ignoreKey } from "@/components/ui/keyboard";
import {
  embeddingPath, maxDimensions, validCosine, validDimensions, validDirectory, validHttpModel, validServiceUrl, validWorkspace,
} from "./memoryModelValidation";
import {
  calibratedModel, memoryModelApi as api, type BackfillTarget, type EmbeddingCatalog, type EmbeddingConfig,
  type EmbeddingCounts, type EmbeddingStatus, type ModelDownload,
} from "./memoryModelApi";
import {
  fieldClass, guardModelKeys, ModePicker, ModelField, ModelKeyField, modelText, selectClass, type KeyEditor, TaskError, Toggle,
  useModelTask, type ModelLocale,
} from "./MemoryModelControls";

interface EmbeddingData {
  status: EmbeddingStatus;
  catalog: EmbeddingCatalog | null;
}

interface Props {
  locale?: ModelLocale;
  initialData?: EmbeddingData;
  onChange?: () => void;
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
  } else if (status && (status.vault.running || status.history.running || status.backfill_error
    || ((job.target === "history" || status.vault.pending === 0)
      && (job.target === "vault" || !status.history.enabled || status.history.pending === 0)))) {
    return;
  }
  return { job, remaining: remaining - 1 };
}

async function getCatalog(signal: AbortSignal) {
  // Hash and HTTP settings remain usable if only the ONNX catalog is unavailable.
  return api.embeddingCatalog(signal).catch(() => null);
}

export function MemoryEmbeddingPanel({ locale = "zh", initialData, onChange }: Props) {
  const t = modelText(locale);
  const [data, setData] = useState(initialData);
  const [notice, setNotice] = useState<Operation | "vault">();
  const [startup, setStartup] = useState<Startup>();
  const [pollFailed, setPollFailed] = useState(false);
  const { pending, error, run, clearError } = useModelTask();
  const touched = useRef(false);
  const [revision, setRevision] = useState(0);
  const [saveRevision, setSaveRevision] = useState(0);
  const [editorRevision, setEditorRevision] = useState(0);
  const load = useCallback(() => run("load", async signal => {
    const [status, catalog] = await Promise.all([api.embeddingStatus(signal), getCatalog(signal)]);
    if (!signal.aborted) {
      setData({ status, catalog });
      setStartup(start => nextStartup(start, status));
      // Replace the draft only after a saved configuration has been read back.
      if (!touched.current) setEditorRevision(saveRevision);
      setPollFailed(false);
    }
  }), [run, saveRevision]);

  useEffect(() => {
    if (!initialData || revision) void load();
  }, [initialData, revision, load]);

  useEffect(() => {
    if (!data || pending) return;
    const downloading = data.status.download?.state === "downloading";
    const backfilling = data.status.history.running || data.status.vault.running;
    if (!downloading && !backfilling && !startup) return;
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
          if (finished || (backfilling && !status.vault.running && !status.history.running)) onChange?.();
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
  }, [data, pending, startup, onChange]);

  function perform(action: Operation, task: (signal: AbortSignal) => Promise<void>, job?: Job, key?: KeyEditor | null) {
    setNotice(undefined);
    void run(action, async signal => {
      await task(signal);
      if (signal.aborted) return;
      onChange?.();
      setNotice(job && "target" in job && job.target === "vault" ? "vault" : action);
      if (job) setStartup({ job, remaining: 3 });
      if (action === "save") {
        key?.reset();
        touched.current = false;
        setSaveRevision(value => value + 1);
      }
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
  function setEnabled(enabled: boolean) {
    setNotice(undefined);
    void run("toggle", async signal => {
      const updated = await api.setEmbeddingEnabled(enabled, signal);
      if (signal.aborted) return;
      onChange?.();
      setData(previous => previous && { ...previous, status: updated });
      setStartup(previous => previous && "target" in previous.job ? undefined : previous);
      setPollFailed(false);
    });
  }
  return (
    <section className="flex min-w-0 flex-col gap-3 text-xs" aria-label={t("向量模型", "Embeddings")} aria-busy={!!pending}
      onKeyDownCapture={guardModelKeys}>
      {((!data && !error) || pending === "load") && <span role="status">{t("加载中…", "Loading…")}</span>}
      <TaskError error={error} locale={locale} refreshing={!!data} onRetry={error?.action === "load" ? load : undefined} />
      {pollFailed && <span role="alert">{t("进度更新失败，可点击“刷新”重试。", "Progress update failed. Use Refresh to retry.")}</span>}
      {data && status && (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={status.enabled !== false && status.ready && !status.degraded ? "success" : "secondary"}>
              {status.configured === false ? t("未配置", "Not configured")
                : status.enabled === false ? t("已暂停", "Paused")
                : status.degraded ? t("已降级", "Degraded") : status.ready ? t("已就绪", "Ready") : t("未就绪", "Not ready")}
            </Badge>
            <span className="min-w-0 flex-1 font-mono wrap-anywhere">{status.provider} · {status.model} · {status.dimensions}d</span>
            <Button size="sm" variant="ghost" disabled={!!pending} onClick={load}>{t("刷新", "Refresh")}</Button>
          </div>
          {status.configured === false ? <p className="text-muted-foreground">
            {t("当前只按关键词搜索。首次保存将启用向量检索，之后可回填已有笔记。",
              "Search uses keywords. Save embeddings to enable vector search and backfill existing notes.")}
          </p> : (
            <div className="space-y-1">
              <fieldset disabled={!!pending} className="flex flex-wrap items-center gap-2">
                <Toggle label={t("启用向量检索", "Enable embeddings")} checked={status.enabled !== false} onChange={setEnabled} />
                {pending === "toggle" && <span role="status">{status.enabled === false
                  ? t("正在启用向量检索…", "Enabling embeddings…")
                  : t("正在暂停向量检索…", "Pausing embeddings…")}</span>}
              </fieldset>
              {status.provider === "http" && status.endpoint && validServiceUrl(status.endpoint, embeddingPath) &&
                <p className="m-0 wrap-anywhere">{t("已保存的服务地址", "Saved endpoint")} · {status.endpoint}</p>}
              <p className="text-muted-foreground">
                {status.enabled === false
                  ? t("当前只按关键词搜索。设置和索引已保留。重新启用时将使用已保存的配置。",
                    "Keyword search only. Settings and the index are kept. Enabling uses the saved configuration.")
                  : t("关闭后立即暂停向量查询、回填和新笔记向量化，保留设置和索引。",
                    "Turn off to pause vector queries, backfills and new note embedding. Settings and the index are kept.")}
              </p>
            </div>
          )}
          {status.degraded && status.enabled !== false && (
            <div role="alert" className="rounded-lg bg-amber-500/12 p-2 wrap-anywhere text-amber-800 dark:text-amber-200">
              <strong>{t("向量检索已降级", "Embedding degraded")}</strong> {status.degraded_reason}
              {status.effective_provider && <p>{t("当前使用", "Using")} {status.effective_provider}
                {status.effective_model && " · " + status.effective_model}</p>}
            </div>
          )}
          <EmbeddingEditor key={editorRevision} data={data} locale={locale} pending={pending}
            installing={!!startup && "modelId" in startup.job} onEdit={() => {
              touched.current = true;
              if (error?.action !== "load") clearError();
              setNotice(undefined);
            }}
            save={(body, key) => perform("save", signal => api.saveEmbedding(body, signal), undefined, key)}
            download={body => perform("download", signal => api.downloadModel(body, signal), { modelId: body.model_id })}
            remove={id => perform("delete", signal => api.deleteModel(id, signal))} />
          {notice && (notice === "save" || notice === "delete" || startup) &&
            <span role="status" className="text-muted-foreground">{notices[notice]}</span>}
          <IndexProgress status={status} locale={locale} pending={pending} starting={!!startup && "target" in startup.job}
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

function IndexProgress({ status, locale, pending, starting, backfill }: {
  status: EmbeddingStatus; locale: ModelLocale; pending: Pending; starting: boolean; backfill: (target: BackfillTarget) => void;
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
  const busy = !!pending || starting || status.vault.running || history.running;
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
        {status.vault.running && <Badge variant="success">{t("记忆库回填运行中", "Vault running")}</Badge>}
        <Badge variant={history.running ? "success" : "secondary"}>
          {history.running ? t("历史回填运行中", "History running")
            : history.enabled ? t("历史向量化已启用", "History enabled") : t("历史向量化已关闭", "History disabled")}
        </Badge>
        {history.enabled ? t("按已保存的范围回填", "Backfill uses the saved scope")
          : t("请先保存历史工作区范围。", "Save a workspace scope to include history.")}
      </div>
      {status.backfill_error && <p role="alert" className="wrap-anywhere text-destructive">
        {t("回填失败", "Backfill failed")} · {status.backfill_error}
      </p>}
      <div className="flex flex-wrap gap-1.5">
        {targets.map(([target, label]) => (
          <Button key={target} variant="outline" size="sm"
            disabled={busy || status.configured === false || status.enabled === false || !status.ready || status.degraded
              || (target !== "vault" && !history.enabled)}
            onClick={() => backfill(target)}>
            {label}
          </Button>
        ))}
      </div>
      {(pending === "backfill" || starting) && <span role="status">{t("正在启动回填…", "Starting backfill…")}</span>}
    </div>
  );
}

interface EditorProps {
  data: EmbeddingData;
  locale: ModelLocale;
  pending: Pending;
  save: (body: EmbeddingConfig, key?: KeyEditor | null) => void;
  installing: boolean;
  download: (body: ModelDownload) => void;
  remove: (id: string) => void;
  onEdit: () => void;
}

function EmbeddingEditor({ data: { status, catalog }, locale, pending, save, download, remove, onEdit, installing }: EditorProps) {
  const t = modelText(locale);
  const [provider, setProvider] = useState(status.provider);
  const [modelId, setModelId] = useState(status.provider === "onnx" ? status.model : "");
  const [endpoint, setEndpoint] = useState(status.endpoint ?? "");
  const [httpModel, setHttpModel] = useState(status.provider === "http" ? status.model : "");
  const [dimensions, setDimensions] = useState(status.provider === "http" ? String(status.dimensions) : "");
  const keyField = useRef<KeyEditor>(null);
  const [keyValid, setKeyValid] = useState(true);
  // A missing flag on a saved E5 model means its vectors predate calibration.
  // Keep separate slider values so switching modes never overwrites manual edits.
  const savedE5 = status.provider === "onnx" && status.model === calibratedModel;
  const [calibrate, setCalibrate] = useState(!savedE5 || status.bilingual_calibration === true);
  const [thresholds, setThresholds] = useState({
    other: savedE5 ? 0.5 : status.minimum_cosine,
    calibrated: savedE5 && calibrate ? status.minimum_cosine : 0.36,
    raw: savedE5 && !calibrate ? status.minimum_cosine : 0.5,
  });
  const [contextEnabled, setContextEnabled] = useState(status.context_minimum_cosine != null);
  const [context, setContext] = useState(status.context_minimum_cosine ?? status.minimum_cosine);
  const [background, setBackground] = useState(status.background);
  const [all, setAll] = useState(status.history.workspaces_mode === "all");
  // In all mode the response may list discovered workspaces. They are not an explicit selection.
  const [workspaces, setWorkspaces] = useState(all ? "" : status.history.workspaces.join("\n"));
  const [directory, setDirectory] = useState(status.local_model_dir ?? "");
  const [mirror, setMirror] = useState(() => {
    if (!status.mirror_url) return "";
    return catalog?.mirrors.find(m => m.base_url === status.mirror_url)?.id ?? "custom";
  });
  const [custom, setCustom] = useState(status.mirror_url ?? "");
  const url = mirror === "custom" ? custom.trim() : catalog?.mirrors.find(m => m.id === mirror)?.base_url;
  const models = catalog?.models ?? [];
  const selected = modelId ? models.find(m => m.id === modelId) : models.find(m => m.recommended) ?? models[0];
  const isE5 = provider === "onnx" && selected?.id === calibratedModel;
  const threshold = !isE5 ? "other" : calibrate ? "calibrated" : "raw";
  const minimum = thresholds[threshold];
  const current = status.download;
  const group = useId();
  const validMirror = !mirror || (!!url && validServiceUrl(url));
  const directoryOk = validDirectory(directory.trim());
  const endpointOk = validServiceUrl(endpoint.trim(), embeddingPath);
  const httpModelOk = validHttpModel(httpModel.trim());
  const dimensionsOk = !dimensions.trim() || validDimensions(Number(dimensions));
  const paths = [...new Set(workspaces.split(/\r?\n/).map(w => w.trim()).filter(Boolean))];
  const scopeOk = all || paths.every(validWorkspace);
  const contextOk = !contextEnabled || (validCosine(context) && context >= minimum);
  const valid = scopeOk && validCosine(minimum) && contextOk
    && (provider === "hash" || (provider === "http"
      ? endpointOk && httpModelOk && dimensionsOk && keyValid
      : validMirror && directoryOk && !!selected));

  function submit() {
    const config: EmbeddingConfig = {
      provider, minimum_cosine: minimum, context_minimum_cosine: contextEnabled ? context : null, background,
      all_history_workspaces: all,
      history_workspaces: all ? [] : paths,
    };
    if (provider === "http") {
      save({ ...config, endpoint: endpoint.trim(), model: httpModel.trim(),
        dimensions: dimensions.trim() ? Number(dimensions) : undefined, ...keyField.current?.read() }, keyField.current);
    } else if (provider === "onnx") {
      if (!selected) return;
      // The backend supplies catalog defaults and resets overrides on a model change.
      // Omitting both preserves an explicit empty prefix on the current model.
      save({ ...config, model: selected.id, dimensions: selected.dimensions,
        bilingual_calibration: isE5 ? calibrate : undefined,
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
          onChange={next => { setProvider(next); setKeyValid(true); onEdit(); }}
          choices={[["hash", t("Hash 降级", "Hash fallback")], ["onnx", t("内置 ONNX", "Built-in ONNX")], ["http", "HTTP API"]]} />
        {provider === "http" && (
          <>
            <p className="text-muted-foreground">
              {t("向量检索启用期间，搜索词、新发布的笔记和回填内容会发送到此服务。关闭后台向量化只会停止定期回填。",
                "While enabled, this service receives search queries, newly published notes and backfilled text. Turning off background embedding stops periodic backfills only.")}
            </p>
            <ModelField type="url" required label={t("服务地址", "Endpoint")} value={endpoint}
              placeholder="http://localhost:11434/v1/embeddings"
              error={endpoint && !endpointOk ? t("请使用 HTTPS 或本机 HTTP，路径必须为 /v1/embeddings。",
                "Use HTTPS or loopback HTTP with the path /v1/embeddings.") : undefined}
              onChange={e => setEndpoint(e.target.value)} />
            <div className="grid grid-cols-[minmax(0,1fr)_6rem] gap-2">
              <ModelField label={t("模型", "Model")} value={httpModel} required onChange={e => setHttpModel(e.target.value)}
                error={httpModel && !httpModelOk ? t("请使用不含空白字符的模型名，最多 256 字节。",
                  "Use a model name of 1–256 bytes without spaces.") : undefined} />
              <ModelField label={t("维度", "Dimensions")} type="number" min={1} max={maxDimensions} step={1}
                placeholder={String(status.dimensions)}
                error={!dimensionsOk ? t("请输入 1 至 4096 之间的整数。", "Use an integer from 1 to 4096.") : undefined}
                value={dimensions} onChange={e => setDimensions(e.target.value)} />
            </div>
            {!dimensions && <p className="text-muted-foreground">
              {t("维度留空时沿用当前值", "Blank dimensions keep the current value")} · {status.dimensions}
            </p>}
            <ModelKeyField locale={locale} saved={status} ref={keyField} onValidityChange={setKeyValid}
              endpointChanged={endpoint.trim() !== status.endpoint} />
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
              error={!validMirror ? t("请输入 HTTPS 或本机 HTTP 镜像地址，不能包含凭据、参数或片段。",
                "Use HTTPS or loopback HTTP without credentials, query or fragment.") : undefined}
              placeholder="https://" value={custom} onChange={e => setCustom(e.target.value)} />}
            <ModelField label={t("本地模型目录（可选）", "Local model directory (optional)")}
              hint={t("填写后从该目录导入并加载模型，留空使用内置模型目录。",
                "Import and load from this folder. Leave blank to use managed models.")}
              error={!directoryOk ? t("请填写绝对路径，不能包含上级目录。", "Use an absolute path without parent segments.") : undefined}
              value={directory} onChange={e => setDirectory(e.target.value)} />
            {!catalog ? <span role="alert">{t("无法加载模型目录，请刷新重试。", "Catalog unavailable. Refresh to retry.")}</span>
              : !models.length && <span role="status">{t("暂无预置模型", "No preset models")}</span>}
            {modelId && !selected && <span className="wrap-anywhere">{t("当前模型", "Current model")} · {modelId}</span>}
            {models.map(model => (
              <ModelCard key={model.id} model={model} locale={locale} group={group} selected={selected?.id === model.id}
                select={() => setModelId(model.id)}
                importing={!!directory.trim()}
                disabled={!!pending || installing || current?.state === "downloading" || (!model.installed && (!validMirror || !directoryOk))}
                download={() => download({ model_id: model.id, mirror_url: url || undefined, local_dir: directory.trim() || undefined })}
                remove={() => remove(model.id)} />
            ))}
            {isE5 && <>
              <Toggle label={t("中英双语校准", "Chinese–English calibration")} checked={calibrate} onChange={setCalibrate} />
              <p className="text-muted-foreground">
                {t("用于中英文跨语言检索。切换校准后，请保存设置并重新回填笔记和已启用的历史记录。",
                  "For cross-language search in Chinese and English. After changing calibration, save and backfill notes and any enabled history.")}
              </p>
            </>}
            {pending === "download" && <span role="status">{directory.trim()
              ? t("正在导入模型…", "Importing model…") : t("正在启动下载…", "Starting download…")}</span>}
            {pending === "delete" && <span role="status">{t("正在删除模型…", "Deleting model…")}</span>}
          </>
        )}
        {current && current.state !== "idle" && <DownloadProgress download={current} locale={locale} />}
        <Threshold label={t("最低余弦相似度", "Minimum cosine")} value={minimum}
          change={value => setThresholds({ ...thresholds, [threshold]: value })} />
        <Toggle label={t("启用语义上下文检索", "Enable semantic context retrieval")} checked={contextEnabled}
          onChange={enabled => {
            if (enabled) setContext(Math.max(minimum, context));
            setContextEnabled(enabled);
          }} />
        {contextEnabled && <Threshold label={t("上下文最低余弦相似度", "Context minimum cosine")} value={context} change={setContext} />}
        {!contextOk && <p role="alert" className="text-destructive">
          {t("上下文最低余弦相似度不能低于最低余弦相似度。", "Context minimum cosine must be at least the minimum cosine.")}
        </p>}
        <Toggle label={t("后台向量化", "Background embedding")} checked={background} onChange={setBackground} />
        <Toggle label={t("包含全部历史工作区", "All history workspaces")} checked={all} onChange={setAll} />
        {!all && (
          <label className={fieldClass}>
            {t("历史工作区（每行一个）", "History workspaces (one per line)")}
            <Textarea rows={2} className="min-h-14 font-mono text-xs" value={workspaces} aria-invalid={!scopeOk}
              onChange={e => setWorkspaces(e.target.value)} />
          </label>
        )}
        <p className={scopeOk ? "text-[11px] text-muted-foreground" : "text-[11px] text-destructive"}>
          {all ? t("保存后将包含全部工作区的历史摘要。", "Saving will include historical digests from all workspaces.")
            : !scopeOk ? t("请输入完整的工作区绝对路径，结尾不要加斜杠。", "Use absolute workspace paths without trailing slashes.")
            : t("留空可关闭历史向量化。", "Leave blank to disable history embedding.")}
        </p>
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
      <input className="w-full accent-primary" type="range" aria-label={label} min={0} max={1} step={0.01} value={value}
        onChange={e => change(Number(e.target.value))} />
    </label>
  );
}

function ModelCard({ model, locale, group, selected, select, disabled, download, remove, importing }: {
  model: EmbeddingCatalog["models"][number];
  locale: ModelLocale;
  group: string;
  selected: boolean;
  select: () => void;
  disabled: boolean;
  download: () => void;
  remove: () => void;
  importing: boolean;
}) {
  const t = modelText(locale);
  const [confirm, setConfirm] = useState(false);
  const cancel = useRef<HTMLButtonElement>(null);
  const removeButton = useRef<HTMLButtonElement>(null);
  const restoreFocus = useRef(false);
  useEffect(() => {
    if (confirm) cancel.current?.focus();
    else if (restoreFocus.current) {
      removeButton.current?.focus();
      restoreFocus.current = false;
    }
  }, [confirm]);
  function dismiss() {
    restoreFocus.current = true;
    setConfirm(false);
  }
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
          {importing ? t("导入", "Import") : t("下载", "Download")}
        </Button>
      ) : confirm ? (
        <div className="flex w-full flex-wrap gap-1.5" onKeyDown={event => {
          if (event.key !== "Escape" || ignoreKey(event)) return;
          event.preventDefault();
          event.stopPropagation();
          dismiss();
        }}>
          <p className="w-full wrap-anywhere">{t("确定删除本地模型", "Delete the managed copy of")} {model.name}?</p>
          <Button variant="destructive" size="sm" disabled={disabled}
            onClick={() => { setConfirm(false); remove(); }}>{t("确认删除", "Confirm deletion")}</Button>
          <Button ref={cancel} variant="outline" size="sm" onClick={dismiss}>{t("取消", "Cancel")}</Button>
        </div>
      ) : (
        <Button ref={removeButton} variant="ghost" size="sm" disabled={disabled} onClick={() => setConfirm(true)}>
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
  const label = state === "failed" ? t("安装失败", "Installation failed")
    : state === "ready" ? t("安装完成", "Installed") : t("下载中", "Downloading");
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
