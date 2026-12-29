import React, { useLayoutEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  BookOpen,
  Check,
  Compass,
  Globe,
  History,
  MessageSquare,
  Plug,
  Server,
  ShieldCheck,
  Sparkles,
  Target,
  Users,
} from "lucide-react";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { usePreferences } from "../PreferencesContext";
import { displayCount, guideStep, moveStep, type ExitReason } from "../features/onboarding/model";
import { useGuideExit } from "../features/onboarding/useGuideExit";
import { onboardingFaqUrl, onboardingMessages } from "../features/onboarding/messages";
import styles from "../features/onboarding/Onboarding.module.css";
import { ModalDialog } from "./ui/Dialog";

export type OnboardingJumpTab =
  | "rooms"
  | "goals"
  | "sessiongraph"
  | "roster"
  | "federation"
  | "harnesses";

interface OnboardingWizardProps {
  open: boolean;
  onlinePeersCount: number;
  totalPeersCount: number;
  integratedHarnessesCount: number;
  onFinish: (jumpTo?: OnboardingJumpTab) => void;
  onSkip: () => void;
  onDismiss?: (step: number, jumpTo?: OnboardingJumpTab) => void;
  resumeStep?: number;
  countsReady?: boolean;
}

export const OnboardingWizard: React.FC<OnboardingWizardProps> = ({
  open,
  onlinePeersCount,
  totalPeersCount,
  integratedHarnessesCount,
  onFinish,
  onSkip, onDismiss, resumeStep, countsReady,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const ob = t.onboarding;
  const copy = onboardingMessages[resolvedLocale];
  const docsFaqUrl = onboardingFaqUrl(resolvedLocale);
  const total = ob.steps.length;
  const initial = guideStep(null, resumeStep, total);
  const [step, setStep] = useState(initial);
  const { leave: beginExit, exiting } = useGuideExit(open, step);
  const forward = useRef<HTMLButtonElement>(null);
  const tabs = useRef<(HTMLButtonElement | null)[]>([]);
  const isFirst = step === 0;
  const isLast = step === total - 1;
  const peersReady = countsReady ?? (totalPeersCount > 0);

  useLayoutEffect(() => {
    if (open) setStep(initial);
  }, [open, initial]);

  function leave(reason: ExitReason, target?: OnboardingJumpTab) {
    const exit = beginExit(reason);
    if (!exit) return;
    if (exit.reason === "dismiss" && onDismiss) onDismiss(exit.saved, target);
    else if (exit.reason === "skip" || (exit.reason === "dismiss" && !target)) onSkip();
    else onFinish(target);
  }

  function select(index: number) {
    if (!open || exiting.current) return;
    setStep(guideStep(null, index, total));
  }

  function moveTab(event: React.KeyboardEvent, index: number) {
    let next: number;
    switch (event.key) {
      case "ArrowLeft": next = (index + total - 1) % total; break;
      case "ArrowRight": next = (index + 1) % total; break;
      case "Home": next = 0; break;
      case "End": next = total - 1; break;
      default: return;
    }
    event.preventDefault();
    select(next);
    tabs.current[next]?.focus();
  }

  const stepIcons = [
    <Compass key="0" size={20} />,
    <Plug key="1" size={20} />,
    <MessageSquare key="2" size={20} />,
    <History key="3" size={20} />,
    <Globe key="4" size={20} />,
  ];

  const renderStepContent = () => {
    if (step === 0) {
      const s = ob.steps[0];
      const highlightIcons = [
        <Users key="0" size={14} style={{ color: "var(--green)" }} />,
        <History key="1" size={14} style={{ color: "var(--blue)" }} />,
        <Globe key="2" size={14} style={{ color: "var(--purple, var(--blue))" }} />,
      ];
      return (
        <>
          <div className="onboarding-hero">
            <div className="onboarding-hero-icon">{stepIcons[0]}</div>
            <div>
              <div className="onboarding-hero-title">{s.title}</div>
              <div className="onboarding-hero-sub">{s.subtitle}</div>
            </div>
          </div>

          <div className="onboarding-highlights">
            {s.highlights.map((item, idx) => (
              <div key={item.title} className="onboarding-highlight-card">
                <div className="onboarding-highlight-title">
                  {highlightIcons[idx]}
                  <span>{item.title}</span>
                </div>
                <div className="onboarding-highlight-desc">{item.desc}</div>
              </div>
            ))}
          </div>

          <div className={`onboarding-callout ${styles.safetyStrip}`} role="note">
            <ShieldCheck
              size={15}
              className={styles.safetyIcon}
            />
            <div className={styles.safetyContent}>
              <span className={styles.safetyCopy}>{copy.zeroInterferenceBadge}</span>
              <span className={styles.safetyDetail}>{s.zeroInterference}</span>
            </div>
          </div>
        </>
      );
    }

    if (step === 1) {
      const s = ob.steps[1];
      const icons = [
        <Plug key="0" size={13} />,
        <Users key="1" size={13} />,
        <Sparkles key="2" size={13} />,
      ];
      return (
        <>
          <div className="onboarding-hero">
            <div className="onboarding-hero-icon">{stepIcons[1]}</div>
            <div>
              <div className="onboarding-hero-title">{s.title}</div>
              <div className="onboarding-hero-sub">{s.subtitle}</div>
            </div>
          </div>

          <div className="onboarding-bullets">
            {s.bullets.map((b, idx) => (
              <div key={b.title} className="onboarding-bullet-row">
                <div className="onboarding-bullet-dot">{icons[idx]}</div>
                <div>
                  <div className="onboarding-bullet-title">{b.title}</div>
                  <div className="onboarding-bullet-desc">{b.desc}</div>
                </div>
              </div>
            ))}
          </div>

          <div className="onboarding-live-bar">
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              <span className="pill slate">
                {fmt(ob.liveHarnessesHint, { installed: displayCount(integratedHarnessesCount, countsReady) ?? copy.unknown })}
              </span>
              <span className="pill slate">
                {fmt(ob.livePeersHint, {
                  online: displayCount(onlinePeersCount, peersReady) ?? copy.unknown,
                  total: displayCount(totalPeersCount, peersReady) ?? copy.unknown,
                })}
              </span>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => leave("dismiss", "harnesses")}
            >
              <Plug size={13} />
              {s.actionLabel}
            </button>
          </div>
        </>
      );
    }

    if (step === 2) {
      const s = ob.steps[2];
      const icons = [
        <MessageSquare key="0" size={13} />,
        <Target key="1" size={13} />,
        <ShieldCheck key="2" size={13} />,
      ];
      return (
        <>
          <div className="onboarding-hero">
            <div className="onboarding-hero-icon">{stepIcons[2]}</div>
            <div>
              <div className="onboarding-hero-title">{s.title}</div>
              <div className="onboarding-hero-sub">{s.subtitle}</div>
            </div>
          </div>

          <div className="onboarding-bullets">
            {s.bullets.map((b, idx) => (
              <div key={b.title} className="onboarding-bullet-row">
                <div className="onboarding-bullet-dot">{icons[idx]}</div>
                <div>
                  <div className="onboarding-bullet-title">{b.title}</div>
                  <div className="onboarding-bullet-desc">{b.desc}</div>
                </div>
              </div>
            ))}
          </div>

          <div className="onboarding-live-bar">
            <span />
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => leave("dismiss", "rooms")}
            >
              <MessageSquare size={13} />
              {s.actionLabel}
            </button>
          </div>
        </>
      );
    }

    if (step === 3) {
      const s = ob.steps[3];
      const icons = [
        <History key="0" size={13} />,
        <Server key="1" size={13} />,
        <Sparkles key="2" size={13} />,
      ];
      return (
        <>
          <div className="onboarding-hero">
            <div className="onboarding-hero-icon">{stepIcons[3]}</div>
            <div>
              <div className="onboarding-hero-title">{s.title}</div>
              <div className="onboarding-hero-sub">{s.subtitle}</div>
            </div>
          </div>

          <div className="onboarding-bullets">
            {s.bullets.map((b, idx) => (
              <div key={b.title} className="onboarding-bullet-row">
                <div className="onboarding-bullet-dot">{icons[idx]}</div>
                <div>
                  <div className="onboarding-bullet-title">{b.title}</div>
                  <div className="onboarding-bullet-desc">{b.desc}</div>
                </div>
              </div>
            ))}
          </div>

          <div className="onboarding-live-bar">
            <span />
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => leave("dismiss", "sessiongraph")}
            >
              <History size={13} />
              {s.actionLabel}
            </button>
          </div>
        </>
      );
    }

    const s = ob.steps[4];
    const icons = [
      <Globe key="0" size={13} />,
      <Users key="1" size={13} />,
      <Compass key="2" size={13} />,
    ];
    return (
      <>
        <div className="onboarding-hero">
          <div className="onboarding-hero-icon">{stepIcons[4]}</div>
          <div>
            <div className="onboarding-hero-title">{s.title}</div>
            <div className="onboarding-hero-sub">{s.subtitle}</div>
          </div>
        </div>

        <div className="onboarding-bullets">
          {s.bullets.map((b, idx) => (
            <div key={b.title} className="onboarding-bullet-row">
              <div className="onboarding-bullet-dot">{icons[idx]}</div>
              <div>
                <div className="onboarding-bullet-title">{b.title}</div>
                <div className="onboarding-bullet-desc">{b.desc}</div>
              </div>
            </div>
          ))}
        </div>

        <div className="onboarding-callout">
          <Compass
            size={15}
            style={{ color: "var(--green)", flexShrink: 0, marginTop: 1 }}
          />
          <span>{s.federationTip}</span>
        </div>

        <div className="onboarding-live-bar">
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => leave("dismiss", "harnesses")}
            >
              <Plug size={13} />
              {s.quickJumpHarnesses}
            </button>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => leave("dismiss", "federation")}
            >
              <Globe size={13} />
              {s.quickJumpFederation}
            </button>
          </div>
        </div>
      </>
    );
  };

  return (
    <ModalDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) leave("dismiss");
      }}
      ariaLabel={ob.dialogAria}
      panelClassName={`${styles.panel} onboarding-panel`}
      title={
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <span className="pill green">{ob.badge}</span>
          <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
            {fmt(ob.stepCounter, { current: step + 1, total })}
          </span>
        </div>
      }
      footer={
        <div className={`onboarding-footer ${styles.footer}`}>
          <div className={styles.footerLinks}>
            <button type="button" className="btn btn-sm" onClick={() => leave("skip")}>
              {ob.skipBtn}
            </button>
            <a
              href={docsFaqUrl}
              target="_blank"
              rel="noopener noreferrer"
              onClick={handleExternalLinkClick}
              className={`${styles.docsLink} pill slate`}
            >
              <BookOpen size={11} aria-hidden="true" />
              {copy.docsFaqLabel}
            </a>
          </div>
          <div className={`onboarding-footer-actions ${styles.controls}`}>
            {!isFirst && (
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => {
                  if (step === 1) forward.current?.focus();
                  select(moveStep(step, -1, total));
                }}
              >
                <ArrowLeft size={13} />
                {ob.prevBtn}
              </button>
            )}
            {!isLast ? (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                ref={forward}
                onClick={() => select(moveStep(step, 1, total))}
              >
                {ob.nextBtn}
                <ArrowRight size={13} />
              </button>
            ) : (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                ref={forward}
                onClick={() => leave("complete")}
              >
                <Check size={13} />
                {ob.finishBtn}
              </button>
            )}
          </div>
        </div>
      }
    >
      <div className="onboarding-stepper" role="tablist" aria-label={ob.dialogAria}>
        {ob.steps.map((s, idx) => {
          const active = idx === step;
          const done = idx < step;
          return (
            <button
              key={s.navLabel}
              type="button"
              role="tab"
              ref={node => { tabs.current[idx] = node; }}
              id={"guide-step-" + idx}
              aria-controls="guide-content"
              tabIndex={active ? 0 : -1}
              onKeyDown={event => moveTab(event, idx)}
              aria-selected={active}
              className={`onboarding-step-pill ${active ? "active" : ""} ${done ? "done" : ""}`}
              onClick={() => select(idx)}
            >
              <span className="onboarding-step-num">
                {done ? <Check size={11} /> : idx + 1}
              </span>
              <span className="onboarding-step-label">{s.navLabel}</span>
            </button>
          );
        })}
      </div>

      <div id="guide-content" role="tabpanel" aria-labelledby={"guide-step-" + step} tabIndex={0}>
        {renderStepContent()}
      </div>
    </ModalDialog>
  );
};
