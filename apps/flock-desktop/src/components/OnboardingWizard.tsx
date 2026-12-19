import React, { useEffect, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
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
import { usePreferences } from "../PreferencesContext";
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
}

const TOTAL_STEPS = 5;

export const OnboardingWizard: React.FC<OnboardingWizardProps> = ({
  open,
  onlinePeersCount,
  totalPeersCount,
  integratedHarnessesCount,
  onFinish,
  onSkip,
}) => {
  const { t } = usePreferences();
  const [step, setStep] = useState(0);

  useEffect(() => {
    if (open) {
      setStep(0);
    }
  }, [open]);

  const ob = t.onboarding;
  const isFirst = step === 0;
  const isLast = step === TOTAL_STEPS - 1;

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

          <div className="onboarding-callout">
            <ShieldCheck
              size={15}
              style={{ color: "var(--green)", flexShrink: 0, marginTop: 1 }}
            />
            <span>{s.zeroInterference}</span>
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
              <span className="pill green">
                {fmt(ob.liveHarnessesHint, { installed: integratedHarnessesCount })}
              </span>
              <span className="pill slate">
                {fmt(ob.livePeersHint, {
                  online: onlinePeersCount,
                  total: totalPeersCount,
                })}
              </span>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => onFinish("harnesses")}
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
              onClick={() => onFinish("rooms")}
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
              onClick={() => onFinish("sessiongraph")}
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
              onClick={() => onFinish("harnesses")}
            >
              <Plug size={13} />
              {s.quickJumpHarnesses}
            </button>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => onFinish("federation")}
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
        if (!next) onSkip();
      }}
      ariaLabel={ob.dialogAria}
      panelClassName="onboarding-panel"
      title={
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          <span className="pill green">{ob.badge}</span>
          <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
            {fmt(ob.stepCounter, { current: step + 1, total: TOTAL_STEPS })}
          </span>
        </div>
      }
      footer={
        <div className="onboarding-footer">
          <button type="button" className="btn btn-sm" onClick={onSkip}>
            {ob.skipBtn}
          </button>
          <div className="onboarding-footer-actions">
            {!isFirst && (
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => setStep((s) => Math.max(0, s - 1))}
              >
                <ArrowLeft size={13} />
                {ob.prevBtn}
              </button>
            )}
            {!isLast ? (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                onClick={() => setStep((s) => Math.min(TOTAL_STEPS - 1, s + 1))}
              >
                {ob.nextBtn}
                <ArrowRight size={13} />
              </button>
            ) : (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                onClick={() => onFinish()}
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
              aria-selected={active}
              className={`onboarding-step-pill ${active ? "active" : ""} ${done ? "done" : ""}`}
              onClick={() => setStep(idx)}
            >
              <span className="onboarding-step-num">
                {done ? <Check size={11} /> : idx + 1}
              </span>
              <span className="onboarding-step-label">{s.navLabel}</span>
            </button>
          );
        })}
      </div>

      {renderStepContent()}
    </ModalDialog>
  );
};
