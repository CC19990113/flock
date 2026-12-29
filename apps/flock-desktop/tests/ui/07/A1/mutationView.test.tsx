import type { MouseEvent } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, expect, it, vi } from "vitest";
import type { ButtonProps, DialogProps } from "../../../../src/components/ui";
import { assertMessageParity } from "../../../../src/runtime";
import type { AdoptMcpRequest, AssetMutationResult, HarnessTarget } from "../../../../src/types";
import {
  createMutationGuard, MutationDialog, type MutationRequest,
} from "../../../../src/features/assets/mutation/view";
import { mutationMessages } from "../../../../src/features/assets/mutation/view/messages";
import { batch, confirmations, mcp } from "./cases";

// Render the body and real controls on the server. Radix portals, focus and
// keyboard behaviour are exercised in the consuming pages by 08c.
const ui = vi.hoisted(() => ({
  locale: "en" as "en" | "zh-CN",
  dialog: undefined as DialogProps | undefined,
  primary: undefined as ButtonProps | undefined,
}));
vi.mock("../../../../src/PreferencesContext", () => ({
  usePreferences: () => ({ resolvedLocale: ui.locale }),
}));
vi.mock("../../../../src/components/ui", async (importOriginal) => {
  const controls = await importOriginal<typeof import("../../../../src/components/ui")>();
  return {
    ...controls,
    Dialog(props: DialogProps) {
      ui.dialog = props;
      return <section>{props.title}{props.children}{props.footer}</section>;
    },
    Button(props: ButtonProps) {
      if (props.variant) ui.primary = props;
      return <controls.Button {...props} />;
    },
  };
});

beforeEach(() => {
  ui.locale = "en";
  ui.dialog = undefined;
  ui.primary = undefined;
});

function click(props = ui.primary) {
  if (!props?.onClick) throw new Error("No confirm button");
  return props.onClick({} as MouseEvent<HTMLButtonElement>);
}

const adopt = [{ action: "adoptMcp", params: mcp }] satisfies MutationRequest[];
function preview({ dry_run }: AdoptMcpRequest): AssetMutationResult {
  return {
    dry_run, message: dry_run ? "Previewed" : "Updated",
    actions: [{ action: "write", path: "fixture", harness: "claude", summary: "copy", diff_preview: "+" }],
  };
}

it("keeps both locales aligned and identifies the data shown before enabling auto-approval", async () => {
  assertMessageParity(mutationMessages["zh-CN"], mutationMessages.en);
  const execute = vi.fn();
  const guard = createMutationGuard({ confirm: execute });
  const requests = [{
    action: "confirm", ...confirmations[0], params: { privateValue: "do-not-render" },
  }] satisfies MutationRequest[];
  const close = vi.fn();
  const element = <MutationDialog guard={guard} requests={requests} onClose={close} />;
  expect(renderToStaticMarkup(element)).toBe("");
  await guard.prepare(requests);
  for (const locale of ["en", "zh-CN"] as const) {
    ui.locale = locale;
    const html = renderToStaticMarkup(element);
    expect(html).toContain(mutationMessages[locale].risk);
    expect(html).toContain(mutationMessages[locale].enable);
    expect(html).toContain(confirmations[0].target);
    expect(html).toContain(confirmations[0].impact);
    expect(html).not.toContain("do-not-render");
    expect(ui.primary?.variant).toBe("danger");
    expect(ui.primary?.["aria-describedby"]?.split(" ")).toHaveLength(2);
  }
  ui.dialog?.onOpenChange(false);
  expect(close).toHaveBeenCalledTimes(1);
  expect(guard.getSnapshot().status).toBe("idle");
  await click();
  expect(execute).not.toHaveBeenCalled();
});

it("requires an asset preview slot, passes the exact frozen data and rejects changed drafts", async () => {
  const adoptMcp = vi.fn(async (body: AdoptMcpRequest) => preview(body));
  const guard = createMutationGuard({ adoptMcp });
  const review = await guard.prepare(adopt);
  const html = renderToStaticMarkup(<MutationDialog guard={guard} requests={adopt} />);
  expect(html).toContain(mutationMessages.en.unavailable);
  expect(ui.primary?.disabled).toBe(true);
  await click();
  expect(guard.getSnapshot()).toBe(review);
  const slot = vi.fn((result: AssetMutationResult) => <div>Diff {result.actions[0].path}</div>);
  const draft = structuredClone(adopt);
  const render = () => renderToStaticMarkup(
    <MutationDialog guard={guard} requests={draft}>{slot}</MutationDialog>
  );
  const ready = render();
  expect(ready).toContain("Diff fixture");
  expect(ready).toContain(mcp.server_id);
  expect(ready).toContain(mcp.enabled_peers.join(", "));
  expect(ready).toContain(mutationMessages.en.takeover);
  expect(slot.mock.calls[0][0]).toBe(review?.items[0].preview);
  expect(ui.primary?.disabled).toBe(false);
  draft[0].params.source_harness = "grok";
  expect(render()).toBe("");
  await click();
  expect(guard.getSnapshot().status).toBe("idle");
  expect(adoptMcp.mock.calls).toEqual([[{ ...mcp, dry_run: true }]]);
});

it("commits only the slotted preview and keeps the result visible after the caller refreshes", async () => {
  const adoptMcp = vi.fn(async (body: AdoptMcpRequest) => preview(body));
  const guard = createMutationGuard({ adoptMcp });
  const slot = vi.fn((result: AssetMutationResult) => <p>{result.message}</p>);
  await guard.prepare(adopt);
  renderToStaticMarkup(<MutationDialog guard={guard} requests={adopt}>{slot}</MutationDialog>);
  await click();
  const html = renderToStaticMarkup(<MutationDialog guard={guard} requests={[]}>{slot}</MutationDialog>);
  expect(adoptMcp.mock.calls).toEqual([[{ ...mcp, dry_run: true }], [{ ...mcp, dry_run: false }]]);
  expect(html).toContain("Updated");
  expect(html).not.toContain("Previewed");
  expect(slot).toHaveBeenCalledTimes(1);
});

it("does not submit when disabled, while pending, or from an earlier identical review", async () => {
  let finish!: (result: AssetMutationResult) => void;
  const pending = new Promise<AssetMutationResult>((resolve) => { finish = resolve; });
  const adoptMcp = vi.fn(() => pending);
  const guard = createMutationGuard({ adoptMcp });
  const dialog = (disabled = false) => renderToStaticMarkup(
    <MutationDialog guard={guard} requests={adopt} disabled={disabled}>
      {(result) => <p>{result.message}</p>}
    </MutationDialog>
  );
  const preparing = guard.prepare(adopt);
  expect(dialog()).toContain(mutationMessages.en.previewing);
  expect(ui.primary).toBeUndefined();
  finish(preview({ ...mcp, dry_run: true }));
  await preparing;
  expect(dialog(true)).toBe("");
  dialog();
  const stale = ui.primary;
  const latest = await guard.prepare(adopt);
  await click(stale);
  expect(guard.getSnapshot()).toBe(latest);
  expect(adoptMcp).toHaveBeenCalledTimes(2);
});

it("preserves focus target and write lock until the only submitted attempt settles", async () => {
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => { finish = resolve; });
  const confirm = vi.fn(() => pending);
  const guard = createMutationGuard({ confirm });
  const requests = [{ action: "confirm", ...confirmations[1], params: {} }] satisfies MutationRequest[];
  const done = vi.fn();
  const close = vi.fn();
  const opener = { current: null };
  const render = () => renderToStaticMarkup(
    <MutationDialog guard={guard} requests={requests} onResult={done} onClose={close} returnFocusRef={opener} />
  );
  await guard.prepare(requests);
  expect(render()).toContain(mutationMessages.en.deleteSkill);
  expect(ui.dialog?.returnFocusRef).toBe(opener);
  const first = click();
  await click();
  expect(render()).toContain(mutationMessages.en.writing);
  expect(ui.dialog?.busy).toBe(true);
  expect(ui.primary?.disabled).toBe(true);
  ui.dialog?.onOpenChange(false);
  expect(close).not.toHaveBeenCalled();
  expect(confirm).toHaveBeenCalledTimes(1);
  expect(done).not.toHaveBeenCalled();
  finish();
  await first;
  expect(done).toHaveBeenCalledExactlyOnceWith(guard.getSnapshot());
  expect(render()).toContain(mutationMessages.en.succeeded);
  expect(ui.dialog?.busy).toBe(false);
});

it("shows each Harness diff then preserves errors, successful results and restart notices", async () => {
  const applyHarness = vi.fn(async (target: HarnessTarget, dry_run: boolean) => {
    if (!dry_run && target === batch.failure) throw new Error(batch.diagnostic);
    return {
      target, dry_run, changed: true, needs_restart: true,
      message: dry_run ? "preview " + target : "applied " + target,
      diff_preview: dry_run ? "+ fixture " + target : "",
    };
  });
  const guard = createMutationGuard({ applyHarness });
  const requests = batch.targets.map((target) => ({ action: "applyHarness", target } as const));
  const done = vi.fn();
  const render = () => renderToStaticMarkup(
    <MutationDialog guard={guard} requests={requests} onResult={done} />
  );
  await guard.prepare(requests);
  const html = render();
  for (const target of batch.targets) expect(html).toContain("+ fixture " + target);
  expect(html).toContain("Pending confirmation (4)");
  expect(ui.primary?.variant).toBe("primary");
  await click();
  ui.primary = undefined;
  const results = render();
  expect(results).toContain(mutationMessages.en.partial);
  expect(results).toContain(mutationMessages.en.restart);
  expect(results).toContain(batch.diagnostic);
  expect(results).not.toContain("preview grok");
  expect(results).toContain("applied claude");
  expect(results).toContain("applied kimi");
  expect(results).toContain("applied pi");
  expect(ui.primary).toBeUndefined();
  expect(done).toHaveBeenCalledExactlyOnceWith(guard.getSnapshot());
});
