import { useEffect, useId, useRef, useState } from "react";
import { FolderOpen, GitBranch, Plus } from "lucide-react";
import type { CreateWorktreeRequest, WorktreeStatusView } from "../../types";
import { pathKey, type Project } from "./model";
import { messages, type Locale } from "./messages";
import { creationError } from "./worktreeErrors";
import { primaryAction } from "./ProjectActions";

export interface ProjectCreation {
  pending?: boolean;
  create: (body: CreateWorktreeRequest) => Promise<WorktreeStatusView>;
  chooseFolder?: () => Promise<string | null>;
}

interface Props extends ProjectCreation {
  interrupted?: CreateWorktreeRequest;
  rememberInterrupted: (draft?: CreateWorktreeRequest) => void;
  locale: Locale;
  projects: Project[];
  project?: Project;
  disabled: boolean;
  onCancel: () => void;
  onRefresh: () => void;
  onOpen: (root: string, worktreeId?: string) => void;
}

const input = "min-h-9 min-w-0 rounded-lg border border-border bg-background px-3 font-mono text-xs focus-visible:outline-2 focus-visible:outline-ring";
const button = "inline-flex min-h-9 items-center justify-center gap-1.5 rounded-lg px-3 text-xs font-medium focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-50";

export function AddProject({ locale, projects, project, create, chooseFolder, disabled, onOpen, onCancel, onRefresh,
  interrupted, rememberInterrupted }: Props) {
  const t = messages[locale];
  const id = useId();
  const [path, setPath] = useState(project?.worktrees[0].record.repo_root ?? interrupted?.repo_root ?? "");
  const [name, setName] = useState(interrupted?.name ?? (project ? "" : "workspace"));
  const [reuseArtifacts, setReuseArtifacts] = useState(interrupted?.no_artifacts === false);
  const [busy, setBusy] = useState<"picking" | "creating" | null>(null);
  const [error, setError] = useState<ReturnType<typeof creationError> | "pickerFailed" | null>(null);
  const rootInput = useRef<HTMLInputElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  const submitted = useRef(false);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const root = path.trim();
  const key = pathKey(root);
  const existing = !project && projects.find(p => p.repoRoot === key ||
    p.worktrees.some(tree => !!key && pathKey(tree.record.path) === key));
  const duplicate = !!name && project?.worktrees.some(({ record, current_branch }) =>
    record.name === name || record.branch === "flock/" + name || current_branch === "flock/" + name);
  const validRoot = /^(?:\/|[a-z]:[\\/]|\\\\)/i.test(root) && !/[\r\n\0]/.test(root) &&
    !key.endsWith("/") && !key.split("/").some(part => part === "." || part === "..");
  // Git also rejects these names in the default flock/<name> branch.
  const validName = /^[a-z0-9_-][a-z0-9._-]*$/i.test(name) && !/\.\.|\.$|\.lock$/.test(name);
  const valid = validRoot && validName && !duplicate;
  const canCreate = valid && !existing && !disabled && !busy && !submitted.current;
  const rootError = error === "checkRoot";
  const nameError = error === "nameTaken" || error === "destinationTaken";
  useEffect(() => {
    if (rootError) rootInput.current?.select();
    if (nameError) nameInput.current?.select();
  }, [rootError, nameError]);

  async function browse() {
    if (!chooseFolder) return;
    setError(null);
    setBusy("picking");
    try {
      const value = await chooseFolder();
      if (value) setPath(value);
    } catch {
      setError("pickerFailed");
    } finally {
      setBusy(null);
    }
  }

  async function submit() {
    if (!canCreate || submitted.current) return;
    submitted.current = true;
    setBusy("creating");
    setError(null);
    const body = { repo_root: root, name, no_artifacts: !reuseArtifacts };
    if (interrupted) rememberInterrupted();
    try {
      const result = await create(body);
      if (mounted.current) onOpen(pathKey(result.record.repo_root), result.record.id);
    } catch (cause) {
      if (!mounted.current) return;
      const reason = creationError(cause, name);
      submitted.current = reason === "unconfirmed";
      // The page owns the module notice and the link to its settings.
      if (reason === "moduleRequired") rememberInterrupted(body);
      setError(reason === "moduleRequired" ? null : reason);
    } finally {
      setBusy(null);
    }
  }

  return (
    <section aria-labelledby={id} className="mx-auto max-w-xl space-y-4 rounded-xl border border-border bg-card p-4"
      onKeyDown={event => {
        if (event.key !== "Escape" || event.nativeEvent.isComposing) return;
        event.stopPropagation();
        if (!busy) onCancel();
      }}>
      <h2 id={id} className="font-semibold">{project ? t.newTree : t.addTitle}</h2>
      <fieldset disabled={!!busy || error === "unconfirmed"} className="min-w-0 space-y-3">
        <div className="space-y-1.5">
          <label className="text-xs font-medium" htmlFor={id + "-root"}>{t.root}</label>
          <div className="flex flex-wrap gap-2">
            <input ref={rootInput} id={id + "-root"} autoFocus={!project} readOnly={!!project}
              className={input + " flex-1 basis-40 read-only:text-muted-foreground"} value={path}
              aria-invalid={rootError || (!!root && !validRoot)}
              aria-describedby={rootError ? id + "-error" : root && !validRoot ? id + "-root-hint" : undefined}
              placeholder={t.rootPlaceholder} autoComplete="off" spellCheck={false}
              onChange={event => { setPath(event.target.value); setError(null); }} />
            {!project && chooseFolder && <button type="button" className={button + " border border-border hover:bg-secondary"} onClick={browse}>
              <FolderOpen size={14} aria-hidden />{t.browse}
            </button>}
          </div>
          {root && !validRoot && <p id={id + "-root-hint"} className="text-xs text-destructive">{t.invalidRoot}</p>}
        </div>
        {existing ? <p role="status" className="text-xs">{t.existing}</p> : <>
          <div className="space-y-1.5">
            <label className="text-xs font-medium" htmlFor={id + "-name"}>{t.name}</label>
            <input ref={nameInput} className={input + " w-full"} id={id + "-name"} value={name} spellCheck={false}
              autoFocus={!!project} autoComplete="off" placeholder={t.namePlaceholder}
              aria-invalid={nameError || !!name && (!validName || !!duplicate)}
              aria-describedby={nameError ? id + "-error" : name && (!validName || duplicate) ? id + "-name-hint" : undefined}
              onChange={event => { setName(event.target.value); setError(null); }} />
            {name && (!validName || duplicate) && <p id={id + "-name-hint"} className="text-xs text-destructive">
              {duplicate ? t.nameTaken : t.invalidName}
            </p>}
          </div>
          <div className="space-y-1.5 rounded-lg bg-secondary/60 p-3 text-xs">
            <p>{t.createHint}</p>
            {valid && <>
              <p className="flex items-center gap-1.5 font-mono"><GitBranch size={13} aria-hidden />flock/{name}</p>
              <p className="font-mono text-muted-foreground">{key.slice(0, key.lastIndexOf("/"))}/.flock-worktrees/{key.split("/").pop()}/{name}</p>
            </>}
          </div>
          <label className="flex items-start gap-2 text-xs">
            <input type="checkbox" className="mt-0.5 accent-primary" checked={reuseArtifacts}
              onChange={event => setReuseArtifacts(event.target.checked)} />
            <span>{t.reuseArtifacts}<span className="mt-1 block text-muted-foreground">{t.artifactsHint}</span></span>
          </label>
        </>}
      </fieldset>
      {error && <p id={id + "-error"} role="alert" className="text-xs text-destructive">{t[error]}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <button type="button" className={button + " hover:bg-secondary"} disabled={!!busy} onClick={onCancel}>{t.cancel}</button>
        {error === "unconfirmed" && !existing ? (
          <button type="button" className={primaryAction} disabled={disabled} onClick={onRefresh}>
            {t.refreshList}
          </button>
        ) : <button type="button" className={primaryAction}
          disabled={existing ? !!busy : !canCreate} onClick={existing
            ? () => onOpen(existing.repoRoot, existing.worktrees.find(tree => pathKey(tree.record.path) === key)?.record.id)
            : submit}>
          {!existing && <Plus size={14} aria-hidden />}
          {existing ? t.openExisting : busy === "creating" ? t.creating : t.create}
        </button>}
      </div>
    </section>
  );
}
