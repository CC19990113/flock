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
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DialogRoot,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/Dialog";
import { cn } from "@/lib/utils";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { usePreferences } from "../PreferencesContext";
import {
  displayCount,
  guideStep,
  moveStep,
  type ExitReason,
} from "../features/onboarding/model";
import { useGuideExit } from "../features/onboarding/useGuideExit";
import {
  onboardingFaqUrl,
  onboardingMessages,
} from "../features/onboarding/messages";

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
  onSkip,
  onDismiss,
  resumeStep,
  countsReady,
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
  const peersReady = countsReady ?? totalPeersCount > 0;

  useLayoutEffect(() => {
    if (open) setStep(initial);
  }, [open, initial]);

  function leave(reason: ExitReason, target?: OnboardingJumpTab) {
    const exit = beginExit(reason);
    if (!exit) return;
    if (exit.reason === "dismiss" && onDismiss) onDismiss(exit.saved, target);
    else if (exit.reason === "skip" || (exit.reason === "dismiss" && !target))
      onSkip();
    else onFinish(target);
  }

  function select(index: number) {
    if (!open || exiting.current) return;
    setStep(guideStep(null, index, total));
  }

  function moveTab(event: React.KeyboardEvent, index: number) {
    let next: number;
    switch (event.key) {
      case "ArrowLeft":
        next = (index + total - 1) % total;
        break;
      case "ArrowRight":
        next = (index + 1) % total;
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = total - 1;
        break;
      default:
        return;
    }
    event.preventDefault();
    select(next);
    tabs.current[next]?.focus();
  }

  const stepIcons = [
    <Compass key="0" className="h-5 w-5" />,
    <Plug key="1" className="h-5 w-5" />,
    <MessageSquare key="2" className="h-5 w-5" />,
    <History key="3" className="h-5 w-5" />,
    <Globe key="4" className="h-5 w-5" />,
  ];

  const renderHero = (icon: React.ReactNode, title: string, subtitle: string) => (
    <div className="flex items-start gap-3.5">
      <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-primary/12 text-primary">
        {icon}
      </div>
      <div className="min-w-0 space-y-1">
        <h3 className="text-base font-semibold tracking-tight text-foreground">
          {title}
        </h3>
        <p className="text-sm leading-relaxed text-muted-foreground">
          {subtitle}
        </p>
      </div>
    </div>
  );

  const renderBullets = (
    bullets: ReadonlyArray<{ title: string; desc: string }>,
    icons: React.ReactNode[]
  ) => (
    <div className="divide-y divide-border/60 rounded-xl bg-muted/40 px-4">
      {bullets.map((b, idx) => (
        <div key={b.title} className="flex items-start gap-3 py-3">
          <div className="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-md bg-background text-primary shadow-sm">
            {icons[idx]}
          </div>
          <div className="min-w-0">
            <div className="text-sm font-medium text-foreground">{b.title}</div>
            <div className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
              {b.desc}
            </div>
          </div>
        </div>
      ))}
    </div>
  );

  const renderStepContent = () => {
    if (step === 0) {
      const s = ob.steps[0];
      const highlightIcons = [
        <Users key="0" className="h-4 w-4 text-emerald-500" />,
        <History key="1" className="h-4 w-4 text-primary" />,
        <Globe key="2" className="h-4 w-4 text-violet-500" />,
      ];
      return (
        <div className="space-y-4">
          {renderHero(stepIcons[0], s.title, s.subtitle)}

          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
            {s.highlights.map((item, idx) => (
              <div
                key={item.title}
                className="space-y-1.5 rounded-xl bg-muted/45 p-3.5"
              >
                <div className="flex items-center gap-2 text-sm font-medium text-foreground">
                  {highlightIcons[idx]}
                  <span>{item.title}</span>
                </div>
                <p className="text-xs leading-relaxed text-muted-foreground">
                  {item.desc}
                </p>
              </div>
            ))}
          </div>

          <div
            role="note"
            className="flex items-start gap-2.5 rounded-xl bg-emerald-500/[0.08] px-3.5 py-3 text-xs text-foreground"
          >
            <ShieldCheck className="mt-0.5 h-4 w-4 shrink-0 text-emerald-600 dark:text-emerald-400" />
            <div className="space-y-0.5">
              <div className="font-medium text-emerald-700 dark:text-emerald-300">
                {copy.zeroInterferenceBadge}
              </div>
              <div className="leading-relaxed text-muted-foreground">
                {s.zeroInterference}
              </div>
            </div>
          </div>
        </div>
      );
    }

    if (step === 1) {
      const s = ob.steps[1];
      return (
        <div className="space-y-4">
          {renderHero(stepIcons[1], s.title, s.subtitle)}
          {renderBullets(s.bullets, [
            <Plug key="0" className="h-3.5 w-3.5" />,
            <Users key="1" className="h-3.5 w-3.5" />,
            <Sparkles key="2" className="h-3.5 w-3.5" />,
          ])}
          <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
            <div className="flex flex-wrap gap-1.5">
              <Badge variant="secondary" className="font-normal">
                {fmt(ob.liveHarnessesHint, {
                  installed:
                    displayCount(integratedHarnessesCount, countsReady) ??
                    copy.unknown,
                })}
              </Badge>
              <Badge variant="secondary" className="font-normal">
                {fmt(ob.livePeersHint, {
                  online:
                    displayCount(onlinePeersCount, peersReady) ?? copy.unknown,
                  total:
                    displayCount(totalPeersCount, peersReady) ?? copy.unknown,
                })}
              </Badge>
            </div>
            <Button
              variant="outline"
              size="sm"
              onClick={() => leave("dismiss", "harnesses")}
            >
              <Plug className="h-3.5 w-3.5" />
              {s.actionLabel}
            </Button>
          </div>
        </div>
      );
    }

    if (step === 2) {
      const s = ob.steps[2];
      return (
        <div className="space-y-4">
          {renderHero(stepIcons[2], s.title, s.subtitle)}
          {renderBullets(s.bullets, [
            <MessageSquare key="0" className="h-3.5 w-3.5" />,
            <Target key="1" className="h-3.5 w-3.5" />,
            <ShieldCheck key="2" className="h-3.5 w-3.5" />,
          ])}
          <div className="flex justify-end pt-1">
            <Button
              variant="outline"
              size="sm"
              onClick={() => leave("dismiss", "rooms")}
            >
              <MessageSquare className="h-3.5 w-3.5" />
              {s.actionLabel}
            </Button>
          </div>
        </div>
      );
    }

    if (step === 3) {
      const s = ob.steps[3];
      return (
        <div className="space-y-4">
          {renderHero(stepIcons[3], s.title, s.subtitle)}
          {renderBullets(s.bullets, [
            <History key="0" className="h-3.5 w-3.5" />,
            <Server key="1" className="h-3.5 w-3.5" />,
            <Sparkles key="2" className="h-3.5 w-3.5" />,
          ])}
          <div className="flex justify-end pt-1">
            <Button
              variant="outline"
              size="sm"
              onClick={() => leave("dismiss", "sessiongraph")}
            >
              <History className="h-3.5 w-3.5" />
              {s.actionLabel}
            </Button>
          </div>
        </div>
      );
    }

    const s = ob.steps[4];
    return (
      <div className="space-y-4">
        {renderHero(stepIcons[4], s.title, s.subtitle)}
        {renderBullets(s.bullets, [
          <Globe key="0" className="h-3.5 w-3.5" />,
          <Users key="1" className="h-3.5 w-3.5" />,
          <Compass key="2" className="h-3.5 w-3.5" />,
        ])}
        <div className="flex items-start gap-2.5 rounded-xl bg-primary/[0.08] px-3.5 py-2.5 text-xs text-muted-foreground">
          <Compass className="mt-0.5 h-4 w-4 shrink-0 text-primary" />
          <span className="leading-relaxed">{s.federationTip}</span>
        </div>
        <div className="flex flex-wrap items-center gap-2 pt-1">
          <Button
            variant="outline"
            size="sm"
            onClick={() => leave("dismiss", "harnesses")}
          >
            <Plug className="h-3.5 w-3.5" />
            {s.quickJumpHarnesses}
          </Button>
          <Button
            variant="outline"
            size="sm"
            onClick={() => leave("dismiss", "federation")}
          >
            <Globe className="h-3.5 w-3.5" />
            {s.quickJumpFederation}
          </Button>
        </div>
      </div>
    );
  };

  return (
    <DialogRoot
      open={open}
      onOpenChange={(next) => {
        if (!next) leave("dismiss");
      }}
    >
      <DialogContent className="max-w-[640px] gap-5 p-6">
        <DialogHeader className="space-y-2 text-left">
          <div className="flex items-center gap-2.5">
            <Badge
              variant="secondary"
              className="bg-primary/12 text-primary font-medium"
            >
              {ob.badge}
            </Badge>
            <span className="font-mono text-xs text-muted-foreground">
              {fmt(ob.stepCounter, { current: step + 1, total })}
            </span>
          </div>
          <DialogTitle className="sr-only">{ob.dialogAria}</DialogTitle>
          <DialogDescription className="sr-only">
            {ob.steps[step].subtitle}
          </DialogDescription>
        </DialogHeader>

        {/* Stepper */}
        <div
          role="tablist"
          aria-label={ob.dialogAria}
          className="grid grid-cols-5 gap-1.5"
        >
          {ob.steps.map((s, idx) => {
            const active = idx === step;
            const done = idx < step;
            return (
              <button
                key={s.navLabel}
                type="button"
                role="tab"
                ref={(node) => {
                  tabs.current[idx] = node;
                }}
                id={`guide-step-${idx}`}
                aria-controls="guide-content"
                tabIndex={active ? 0 : -1}
                onKeyDown={(event) => moveTab(event, idx)}
                aria-selected={active}
                onClick={() => select(idx)}
                className={cn(
                  "flex items-center justify-center gap-1.5 rounded-lg px-2 py-1.5 text-xs font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                  active
                    ? "bg-primary/12 text-primary"
                    : done
                    ? "bg-muted/70 text-foreground hover:bg-muted"
                    : "bg-muted/35 text-muted-foreground hover:bg-muted/60 hover:text-foreground"
                )}
              >
                <span
                  className={cn(
                    "inline-flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded-full text-[10px]",
                    active
                      ? "bg-primary text-primary-foreground"
                      : done
                      ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400"
                      : "bg-background/80 text-muted-foreground"
                  )}
                >
                  {done ? <Check className="h-3 w-3" /> : idx + 1}
                </span>
                <span className="hidden truncate sm:inline">{s.navLabel}</span>
              </button>
            );
          })}
        </div>

        {/* Active step content */}
        <div
          id="guide-content"
          role="tabpanel"
          aria-labelledby={`guide-step-${step}`}
          tabIndex={0}
          className="min-h-[240px] focus-visible:outline-none"
        >
          {renderStepContent()}
        </div>

        {/* Footer */}
        <DialogFooter className="flex flex-row items-center justify-between gap-3 border-t border-border pt-4 sm:justify-between">
          <div className="flex items-center gap-2">
            <Button
              variant="ghost"
              size="sm"
              onClick={() => leave("skip")}
              className="text-muted-foreground"
            >
              {ob.skipBtn}
            </Button>
            <a
              href={docsFaqUrl}
              target="_blank"
              rel="noopener noreferrer"
              onClick={handleExternalLinkClick}
              className="inline-flex items-center gap-1 rounded-full bg-muted px-2.5 py-1 text-xs text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
            >
              <BookOpen className="h-3 w-3" aria-hidden="true" />
              {copy.docsFaqLabel}
            </a>
          </div>
          <div className="flex items-center gap-2">
            {!isFirst && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  if (step === 1) forward.current?.focus();
                  select(moveStep(step, -1, total));
                }}
              >
                <ArrowLeft className="h-3.5 w-3.5" />
                {ob.prevBtn}
              </Button>
            )}
            {!isLast ? (
              <Button
                ref={forward}
                size="sm"
                onClick={() => select(moveStep(step, 1, total))}
              >
                {ob.nextBtn}
                <ArrowRight className="h-3.5 w-3.5" />
              </Button>
            ) : (
              <Button
                ref={forward}
                size="sm"
                onClick={() => leave("complete")}
              >
                <Check className="h-3.5 w-3.5" />
                {ob.finishBtn}
              </Button>
            )}
          </div>
        </DialogFooter>
      </DialogContent>
    </DialogRoot>
  );
};
