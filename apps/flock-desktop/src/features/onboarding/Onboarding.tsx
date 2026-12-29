import { useId, useRef } from "react";
import { ArrowLeft, ArrowRight, ArrowUpRight, BookOpen, Check, Compass, Globe, History, MessageSquare, Plug, ShieldCheck } from "lucide-react";
import { Badge, Button, ModalDialog, Tabs, type DialogProps } from "../../components/ui";
import { fmt } from "../../i18n";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import { usePreferences } from "../../PreferencesContext";
import { useDesktop, useViewState, type LegacyOverlayProps, type RouteTarget } from "../../runtime";
import { displayCount, guideStep, moveStep, type ExitReason } from "./model";
import { useGuideExit } from "./useGuideExit";
import { onboardingFaqUrl, onboardingMessages } from "./messages";
import styles from "./Onboarding.module.css";

export type OnboardingProps = Omit<LegacyOverlayProps["onboarding"], "onFinish" | "onDismiss" | "resumeStep"> & {
  /** Zero-based step supplied by the host when there is no in-memory progress. */
  resumeStep?: number;
  onDismiss: (step: number) => void;
  onComplete: () => void;
  returnFocusRef?: DialogProps["returnFocusRef"];
};

const icons = [Compass, Plug, MessageSquare, History, Globe];

export function Onboarding({
  open, countsReady, onlinePeersCount, totalPeersCount, integratedHarnessesCount,
  resumeStep = 0, onDismiss, onSkip, onComplete, returnFocusRef,
}: OnboardingProps) {
  const { t, resolvedLocale } = usePreferences();
  const { navigate, online } = useDesktop();
  const ob = t.onboarding;
  const copy = onboardingMessages[resolvedLocale];
  const docsFaqUrl = onboardingFaqUrl(resolvedLocale);
  const total = copy.steps.length;
  // The guide can be reopened from any route. Keep one cursor per desktop scope.
  const [saved, setStep] = useViewState<number | null>("settings", "onboarding.step", null);
  const step = guideStep(saved, resumeStep, total);
  const last = step === total - 1;
  const { leave: beginExit, exiting } = useGuideExit(open, step);
  const exitHintId = useId();
  const start = useRef<HTMLDivElement>(null);
  const forward = useRef<HTMLButtonElement>(null);

  const ready = online ? countsReady : false;
  const peersReady = ready ?? (totalPeersCount > 0);

  function select(index: number) {
    if (!open || exiting.current || !Number.isInteger(index) || index < 0 || index >= total) return;
    start.current?.scrollIntoView?.({ block: "start" });
    setStep(index);
  }

  // Only an explicit finish completes the tour. Visiting a page is a resumable exit.
  function leave(reason: ExitReason, target?: RouteTarget) {
    const exit = beginExit(reason);
    if (!exit) return;
    setStep(exit.saved);
    if (exit.reason === "dismiss") {
      onDismiss(exit.saved);
      if (target) navigate(target);
    } else if (exit.reason === "skip") onSkip();
    else onComplete();
  }

  function jump(label: string, target: RouteTarget) {
    return (
      <Button onClick={() => leave("dismiss", target)}>
        {label}<ArrowUpRight size={15} aria-hidden />
      </Button>
    );
  }

  const actions = [
    <span className={styles.hint}>{copy.replay}</span>,
    <>
      <Badge>{fmt(ob.liveHarnessesHint, { installed: displayCount(integratedHarnessesCount, ready) ?? copy.unknown })}</Badge>
      <Badge>{fmt(ob.livePeersHint, { online: displayCount(onlinePeersCount, peersReady) ?? copy.unknown,
        total: displayCount(totalPeersCount, peersReady) ?? copy.unknown })}</Badge>
      {jump(ob.steps[1].actionLabel, { tab: "harnesses" })}
    </>,
    jump(ob.steps[2].actionLabel, { tab: "rooms" }),
    jump(ob.steps[3].actionLabel, { tab: "sessiongraph" }),
    <>
      {jump(ob.steps[4].quickJumpHarnesses, { tab: "harnesses" })}
      {jump(ob.steps[4].quickJumpFederation, { tab: "federation" })}
    </>,
  ];

  return (
    <ModalDialog
      open={open}
      onOpenChange={next => { if (!next) leave("dismiss"); }}
      closeLabel={copy.close}
      returnFocusRef={returnFocusRef}
      panelClassName={styles.panel}
      title={
        <>
          <span>{ob.dialogAria}</span>
          <Badge aria-live="polite" aria-atomic="true">
            {fmt(ob.stepCounter, { current: step + 1, total })}
          </Badge>
        </>
      }
      footer={
        <div className={styles.footer}>
          <Button variant="ghost" aria-describedby={exitHintId} onClick={() => leave("skip")}>
            {ob.skipBtn}
          </Button>
          <span id={exitHintId} className={styles.hint}>{copy.exitHint}</span>
          <a
            className={styles.docsLink}
            href={docsFaqUrl}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <BookOpen size={13} aria-hidden />{copy.docsFaqLabel}
          </a>
          <div className={styles.controls}>
            {step > 0 && (
              <Button onClick={() => {
                // Previous disappears on the welcome page.
                if (step === 1) forward.current?.focus();
                select(moveStep(step, -1, total));
              }}>
                <ArrowLeft size={15} aria-hidden />{ob.prevBtn}
              </Button>
            )}
            <Button
              variant="primary" ref={forward}
              onClick={() => last ? leave("complete") : select(moveStep(step, 1, total))}
            >
              {last ? ob.finishBtn : ob.nextBtn}
              {last ? <Check size={15} aria-hidden /> : <ArrowRight size={15} aria-hidden />}
            </Button>
          </div>
        </div>
      }
    >
      <div ref={start} className={styles.guide}>
        <div className={styles.safetyStrip} role="note">
          <ShieldCheck size={16} aria-hidden />
          <span>{copy.zeroInterferenceBadge}</span>
        </div>
        <Tabs
          aria-label={ob.dialogAria}
          value={String(step)}
          onValueChange={value => select(Number(value))}
          items={copy.steps.map((topic, index) => {
            const Icon = icons[index];
            return {
              value: String(index),
              label: ob.steps[index].navLabel,
              panel: (
                <div className={styles.topic}>
                  <div className={styles.intro}>
                    <span className={styles.icon}><Icon size={22} aria-hidden /></span>
                    <div>
                      <h2>{topic.title}</h2>
                      <p>{topic.summary}</p>
                    </div>
                  </div>
                  <dl className={styles.points}>
                    {topic.points.map(([label, detail]) => (
                      <div key={label}>
                        <dt>{label}</dt>
                        <dd>{detail}</dd>
                      </div>
                    ))}
                  </dl>
                  <div className={styles.actions}>{actions[index]}</div>
                </div>
              ),
            };
          })}
        />
      </div>
    </ModalDialog>
  );
}
