import type { MouseEvent } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, test, vi } from "vitest";
import { Button, ModalDialog, type ModalDialogProps } from "../../../../src/components/ui";
import { Onboarding, type OnboardingProps } from "../../../../src/features/onboarding";
import { onboardingMessages } from "../../../../src/features/onboarding/messages";
import { fmt, getMessages } from "../../../../src/i18n";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { assertMessageParity, DesktopProvider, type Desktop } from "../../../../src/runtime";
import { getScopeId, resetScope } from "../../../../src/runtime/scope";

// Render the dialog slots in place in Node. Keep the real controls, tabs and scoped store.
vi.mock("../../../../src/components/ui", async importOriginal => {
  const ui = await importOriginal<typeof import("../../../../src/components/ui")>();
  return {
    ...ui,
    Button: vi.fn(ui.Button),
    ModalDialog: vi.fn(({ open, title, children, footer }: ModalDialogProps) =>
      open ? <>{title}{children}{footer}</> : null),
  };
});

afterEach(() => resetScope());
const ob = getMessages("en").onboarding;

function setup() {
  const navigate = vi.fn();
  const onDismiss = vi.fn();
  const onSkip = vi.fn();
  const onComplete = vi.fn();
  function render(props: Partial<OnboardingProps> = {}, language = "en") {
    vi.stubGlobal("navigator", { language });
    vi.mocked(Button).mockClear();
    vi.mocked(ModalDialog).mockClear();
    const desktop: Desktop = {
      scopeId: getScopeId(), navigate, route: { tab: "rooms" }, subscribeWs: vi.fn(),
      online: true, paused: false, sleeping: false,
    };
    return renderToStaticMarkup(
      <PreferencesProvider>
        <DesktopProvider value={desktop}>
          <Onboarding
            open onlinePeersCount={2} totalPeersCount={7} integratedHarnessesCount={3}
            onDismiss={onDismiss} onSkip={onSkip} onComplete={onComplete}
            {...props}
          />
        </DesktopProvider>
      </PreferencesProvider>
    );
  }
  return { render, onDismiss, onSkip, onComplete, navigate };
}

function click(label: string) {
  const button = vi.mocked(Button).mock.calls.find(([props]) =>
    renderToStaticMarkup(<>{props.children}</>).includes(label)
  )?.[0];
  if (!button?.onClick) throw new Error("Missing action " + label);
  button.onClick({} as MouseEvent<HTMLButtonElement>);
}

function dialog() {
  return vi.mocked(ModalDialog).mock.calls[0][0];
}

test("dismiss keeps the last step through a remount and drops it on scope reset", () => {
  const { render, onDismiss, onSkip, onComplete, navigate } = setup();
  expect(render({ open: false })).toBe("");
  expect(render()).toContain("Step 1 of 5");
  click(ob.nextBtn);
  expect(render()).toContain("Step 2 of 5");
  click(ob.nextBtn);
  expect(render()).toContain("Step 3 of 5");
  dialog().onOpenChange(true);
  expect(onDismiss).not.toHaveBeenCalled();
  dialog().onOpenChange(false);
  dialog().onOpenChange(false);
  click(ob.skipBtn);
  expect(onDismiss.mock.calls).toEqual([[2]]);
  expect(onSkip).not.toHaveBeenCalled();
  expect(onComplete).not.toHaveBeenCalled();
  expect(navigate).not.toHaveBeenCalled();
  expect(render({ open: false })).toBe("");
  expect(render()).toContain("Step 3 of 5");
  click(ob.prevBtn);
  expect(render()).toContain("Step 2 of 5");
  resetScope();
  expect(render()).toContain("Step 1 of 5");
});

test.each(["skip", "complete"])("%s is exclusive and replay starts from the beginning", reason => {
  const { render, onDismiss, onSkip, onComplete, navigate } = setup();
  const storage = { getItem: vi.fn(() => null), setItem: vi.fn() };
  vi.stubGlobal("window", { localStorage: storage });
  vi.stubGlobal("localStorage", storage);
  const action = reason === "skip" ? ob.skipBtn : ob.finishBtn;
  expect(render({ resumeStep: 4 })).toContain("Step 5 of 5");
  click(action);
  click(action);
  dialog().onOpenChange(false);
  expect(onSkip).toHaveBeenCalledTimes(reason === "skip" ? 1 : 0);
  expect(onComplete).toHaveBeenCalledTimes(reason === "complete" ? 1 : 0);
  expect(onDismiss).not.toHaveBeenCalled();
  expect(navigate).not.toHaveBeenCalled();
  expect(render({ resumeStep: 4 })).toContain("Step 1 of 5");
  expect(storage.setItem).not.toHaveBeenCalled();
});

test.each([
  [1, ob.steps[1].actionLabel, "harnesses"],
  [2, ob.steps[2].actionLabel, "rooms"],
  [3, ob.steps[3].actionLabel, "sessiongraph"],
  [4, ob.steps[4].quickJumpHarnesses, "harnesses"],
  [4, ob.steps[4].quickJumpFederation, "federation"],
] as const)("step %i shortcut %s navigates once and remains resumable", (step, label, tab) => {
  const { render, onDismiss, onSkip, onComplete, navigate } = setup();
  render({ resumeStep: step });
  click(label);
  click(label);
  expect(navigate.mock.calls).toEqual([[{ tab }]]);
  expect(onDismiss.mock.calls).toEqual([[step]]);
  expect(onSkip).not.toHaveBeenCalled();
  expect(onComplete).not.toHaveBeenCalled();
  expect(render()).toContain(onboardingMessages.en.steps[step].title);
});

test("invalid host progress falls back to welcome and never finishes implicitly", () => {
  const { render, onComplete } = setup();
  for (const resumeStep of [-1, 1.5, 5, NaN, Infinity]) {
    const html = render({ resumeStep });
    expect(html).toContain("Step 1 of 5");
    expect(html).not.toContain(ob.finishBtn);
  }
  expect(onComplete).not.toHaveBeenCalled();
});

test("both languages expose a single selected tab, live counts and matching message keys", () => {
  assertMessageParity(onboardingMessages["zh-CN"], onboardingMessages.en);
  const { render } = setup();
  for (const locale of ["en", "zh-CN"] as const) {
    const labels = getMessages(locale).onboarding;
    const html = render({ resumeStep: 1 }, locale);
    expect(html).toContain(labels.dialogAria);
    expect(dialog().closeLabel).toBe(onboardingMessages[locale].close);
    expect(html.match(/role="tab"/g)).toHaveLength(5);
    expect(html.match(/aria-selected="true"/g)).toHaveLength(1);
    expect(html).toContain(fmt(labels.livePeersHint, { online: 2, total: 7 }));
    expect(html).toContain(fmt(labels.liveHarnessesHint, { installed: 3 }));
    expect(html).not.toMatch(/\{\w+\}/);
  }
});
