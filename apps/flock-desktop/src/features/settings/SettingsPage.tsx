import { useRef, useState } from "react";
import {
  AlertCircle,
  ArrowUpCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Compass,
  Download,
  ExternalLink,
  Globe,
  Moon,
  Palette,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  Sun,
  Type,
} from "lucide-react";
import { isTauriEnv } from "../../api";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { Badge, Button, ConfirmDialog, ProgressBar } from "../../components/ui";
import {
  FONT_FAMILY_STACKS,
  MONO_FAMILY_STACKS,
  type FontFamilyId,
  type FontSizeId,
  type LocaleMode,
  type MonoFamilyId,
  type ResolvedTheme,
  type ThemeMode,
  type UiStyleId,
} from "../../preferences";
import { getSettingsMessages } from "./messages";
import {
  errorMessage,
  formatUpdateBytes,
  type SettingsAction,
  type SettingsPageProps,
} from "./model";
import styles from "./settings.module.css";

const STYLE_OPTIONS: UiStyleId[] = ["instrument", "graphite", "ledger"];
const THEME_OPTIONS: ThemeMode[] = ["system", "light", "dark"];
const FONT_OPTIONS: FontFamilyId[] = ["system", "humanist", "serif", "mono"];
const MONO_OPTIONS: MonoFamilyId[] = ["sf_mono", "jetbrains", "fira", "menlo"];
const SIZE_OPTIONS: FontSizeId[] = ["sm", "md", "lg", "xl"];
const LOCALE_OPTIONS: LocaleMode[] = ["system", "zh-CN", "en"];

function PreviewThumbnail({ uiStyle, theme }: { uiStyle: UiStyleId; theme: ResolvedTheme }) {
  return (
    <div
      className={styles.previewRoot}
      data-layout={uiStyle}
      data-ui-style={uiStyle}
      data-theme={theme}
      aria-hidden="true"
    >
      <div className={styles.previewSidebar}>
        <div className={styles.previewLine} />
        <div className={styles.previewPill} />
        <div className={`${styles.previewLine} ${styles.previewLineShort}`} />
      </div>
      <div className={styles.previewMain}>
        <div className={styles.previewTop}>
          <div className={`${styles.previewLine} ${styles.previewLineShort}`} />
          <div className={styles.previewCta} />
        </div>
        <div className={styles.previewBody}>
          <div className={styles.previewCell} />
          <div className={styles.previewCell} />
          <div className={`${styles.previewCell} ${styles.previewCellWide}`} />
        </div>
      </div>
    </div>
  );
}

function ThemePreview({ uiStyle, mode }: { uiStyle: UiStyleId; mode: ThemeMode }) {
  if (mode === "system") {
    return (
      <div className={styles.previewSplit} aria-hidden="true">
        <PreviewThumbnail uiStyle={uiStyle} theme="light" />
        <PreviewThumbnail uiStyle={uiStyle} theme="dark" />
      </div>
    );
  }
  return <PreviewThumbnail uiStyle={uiStyle} theme={mode} />;
}

function ErrorBanner({ label, message }: { label: string; message?: string | null }) {
  if (!message) return null;
  return (
    <div className={styles.error} role="alert" aria-live="assertive">
      <AlertCircle size={16} aria-hidden="true" />
      <span>
        <span className={styles.errorLabel}>{label}</span>{" "}
        <span>{message}</span>
      </span>
    </div>
  );
}

function ActionButton({
  action,
  children,
  ...props
}: Omit<React.ComponentProps<typeof Button>, "onClick"> & { action?: SettingsAction }) {
  return (
    <Button {...props} onClick={() => void action?.()}>
      {children}
    </Button>
  );
}

export function SettingsPage({
  currentVersion,
  updateInfo,
  checkingUpdate = false,
  installingUpdate = false,
  updateProgress,
  updateError,
  onCheckUpdate,
  onInstallUpdate,
  onOpenReleaseUrl,
  onReplayOnboarding,
  sleeping = false,
  idleSleepMinutes = 30,
  sleepBusy = false,
  powerError,
  onChangeIdleSleepMinutes,
  onSleepDaemon,
  onWakeDaemon,
  inDesktop,
}: SettingsPageProps) {
  const {
    preferences,
    resolvedTheme,
    resolvedLocale,
    t,
    updatePreferences,
    resetPreferences,
  } = usePreferences();
  const [notesOpen, setNotesOpen] = useState(false);
  const [resetOpen, setResetOpen] = useState(false);
  const [localUpdateError, setLocalUpdateError] = useState<string | null>(null);
  const [localPowerError, setLocalPowerError] = useState<string | null>(null);
  const [updatePending, setUpdatePending] = useState<"check" | "install" | null>(null);
  const [powerPending, setPowerPending] = useState(false);
  const resetButtonRef = useRef<HTMLButtonElement>(null);
  const desktop = inDesktop ?? isTauriEnv();
  const local = getSettingsMessages(resolvedLocale);

  async function runUpdateAction(kind: "check" | "install", action?: SettingsAction) {
    if (!action || updatePending) return;
    setLocalUpdateError(null);
    setUpdatePending(kind);
    try {
      await action();
    } catch (reason) {
      setLocalUpdateError(errorMessage(reason));
    } finally {
      setUpdatePending(null);
    }
  }

  async function runPowerAction(action?: SettingsAction) {
    if (!action || powerPending) return;
    setLocalPowerError(null);
    setPowerPending(true);
    try {
      await action();
    } catch (reason) {
      setLocalPowerError(errorMessage(reason));
    } finally {
      setPowerPending(false);
    }
  }

  const resolvedThemeLabel =
    resolvedTheme === "dark" ? t.settings.themeNames.dark : t.settings.themeNames.light;
  const resolvedLanguageLabel =
    resolvedLocale === "zh-CN"
      ? t.settings.languageResolvedZh
      : t.settings.languageResolvedEn;
  const updateFailure = updateError || localUpdateError;
  const powerFailure = powerError || localPowerError;

  return (
    <div className={`page-scroll ${styles.page}`}>
      <section className={styles.card} aria-labelledby="settings-update-title">
        <div className={styles.header}>
          <div>
            <div className={styles.title} id="settings-update-title">
              <ArrowUpCircle size={16} aria-hidden="true" />
              <span>{t.settings.update.title}</span>
            </div>
            <div className={styles.description}>{t.settings.update.desc}</div>
          </div>
          {updateInfo && (
            <Badge tone={updateInfo.hasUpdate ? "success" : "neutral"}>
              {updateInfo.hasUpdate
                ? fmt(t.settings.update.availableBadge, { version: updateInfo.latestVersion })
                : t.settings.update.upToDateBadge}
            </Badge>
          )}
        </div>

        <ErrorBanner label={t.settings.update.title} message={updateFailure} />

        <div className={styles.updateMain}>
          <div className={styles.updateCopy}>
            <div className={styles.versionRow}>
              <span>
                {t.settings.update.currentVersionLabel}{" "}
                <strong>v{updateInfo?.currentVersion ?? currentVersion ?? "0.3.1"}</strong>
              </span>
              {updateInfo && (
                <span>
                  {t.settings.update.latestVersionLabel}{" "}
                  <strong>v{updateInfo.latestVersion}</strong>
                </span>
              )}
            </div>
            <div className={styles.hint}>
              {!desktop
                ? t.settings.update.desktopOnlyHint
                : !updateInfo
                  ? t.settings.update.uncheckedHint
                  : !updateInfo.hasUpdate
                    ? t.settings.update.upToDateHint
                    : updateInfo.canInstallInApp && updateInfo.assetName
                      ? `${updateInfo.assetName}${
                          updateInfo.assetSize ? ` (${formatUpdateBytes(updateInfo.assetSize)})` : ""
                        }`
                      : t.settings.update.noAssetHint}
            </div>
          </div>

          <div className={styles.actionRow}>
            <Button
              className={styles.button}
              disabled={
                !desktop || !onCheckUpdate || checkingUpdate || installingUpdate || Boolean(updatePending)
              }
              busy={checkingUpdate || updatePending === "check"}
              onClick={() => void runUpdateAction("check", onCheckUpdate)}
            >
              <RefreshCw size={12} aria-hidden="true" />
              {checkingUpdate || updatePending === "check"
                ? t.settings.update.checkingBtn
                : t.settings.update.checkBtn}
            </Button>
            {updateInfo?.hasUpdate && updateInfo.canInstallInApp && (
              <Button
                variant="primary"
                className={styles.button}
                disabled={Boolean(updatePending) || checkingUpdate || installingUpdate || !onInstallUpdate}
                busy={installingUpdate || updatePending === "install"}
                onClick={() => void runUpdateAction("install", onInstallUpdate)}
              >
                <Download size={12} aria-hidden="true" />
                {installingUpdate || updatePending === "install"
                  ? t.settings.update.installingBtn
                  : t.settings.update.installBtn}
              </Button>
            )}
            {updateInfo?.releaseUrl && (
              <Button
                className={styles.button}
                onClick={() => void onOpenReleaseUrl?.(updateInfo.releaseUrl)}
              >
                <ExternalLink size={12} aria-hidden="true" />
                {t.settings.update.openGithubBtn}
              </Button>
            )}
          </div>
        </div>

        {installingUpdate && updateProgress && (
          <div className={styles.progressRow} role="status" aria-live="polite">
            <div className={styles.progressMeta}>
              <span>{updateProgress.message}</span>
              <span className={styles.mono}>
                {updateProgress.percent != null ? `${updateProgress.percent}%` : ""}
              </span>
            </div>
            <ProgressBar aria-label={updateProgress.message} value={updateProgress.percent ?? null} />
          </div>
        )}

        {updateInfo?.hasUpdate && updateInfo.notes && (
          <div className={styles.section}>
            <Button onClick={() => setNotesOpen(value => !value)}>
              {notesOpen ? <ChevronDown size={12} aria-hidden="true" /> : <ChevronRight size={12} aria-hidden="true" />}
              {notesOpen ? t.settings.update.notesToggleHide : t.settings.update.notesToggleShow}
            </Button>
            {notesOpen && <pre className={styles.notes}>{updateInfo.notes}</pre>}
          </div>
        )}
      </section>

      <section className={styles.card} aria-labelledby="settings-appearance-title">
        <div className={styles.sectionHeader}>
          <div>
            <div className={styles.title} id="settings-appearance-title">
              <Palette size={16} aria-hidden="true" />
              <span>{t.settings.appearanceTitle}</span>
            </div>
            <div className={styles.description}>{t.settings.appearanceDesc}</div>
          </div>
          {preferences.theme === "system" && (
            <Badge tone="info">{t.settings.currentResolvedPrefix} {resolvedThemeLabel}</Badge>
          )}
        </div>

        <div className={styles.section}>
          <div>
            <div className={styles.sectionTitle}>{t.settings.uiStyleLabel}</div>
            <div className={styles.description}>{t.settings.uiStyleDesc}</div>
          </div>
          <div className={styles.choiceGrid}>
            {STYLE_OPTIONS.map(styleId => {
              const active = preferences.uiStyle === styleId;
              const copy = t.settings.uiStyles[styleId];
              return (
                <button
                  key={styleId}
                  type="button"
                  className={styles.choice}
                  data-active={active}
                  onClick={() => updatePreferences({ uiStyle: styleId })}
                  aria-pressed={active}
                >
                  <PreviewThumbnail uiStyle={styleId} theme={resolvedTheme} />
                  <div className={styles.fontCardHeader}>
                    <div>
                      <div className={styles.choiceName}>{copy.name}</div>
                      <div className={styles.choiceDescription}>{copy.desc}</div>
                    </div>
                    {active && <Check className={styles.selectionMark} size={14} aria-hidden="true" />}
                  </div>
                </button>
              );
            })}
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionTitle}>{t.settings.colorModeLabel}</div>
          <div className={styles.choiceGrid}>
            {THEME_OPTIONS.map(mode => {
              const active = preferences.theme === mode;
              return (
                <button
                  key={mode}
                  type="button"
                  className={styles.choice}
                  data-active={active}
                  onClick={() => updatePreferences({ theme: mode })}
                  aria-pressed={active}
                >
                  <ThemePreview uiStyle={preferences.uiStyle} mode={mode} />
                  <div className={styles.fontCardHeader}>
                    <div>
                      <div className={styles.choiceName}>{t.settings.themeNames[mode]}</div>
                      <div className={styles.choiceDescription}>{t.settings.themeDescs[mode]}</div>
                    </div>
                    {active && <Check className={styles.selectionMark} size={14} aria-hidden="true" />}
                  </div>
                </button>
              );
            })}
          </div>
        </div>
      </section>

      <section className={styles.card} aria-labelledby="settings-typography-title">
        <div>
          <div className={styles.title} id="settings-typography-title">
            <Type size={16} aria-hidden="true" />
            <span>{t.settings.typographyTitle}</span>
          </div>
          <div className={styles.description}>{t.settings.typographyDesc}</div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionTitle}>{t.settings.interfaceFontLabel}</div>
          <div className={styles.fontGrid}>
            {FONT_OPTIONS.map(fontId => {
              const active = preferences.fontFamily === fontId;
              const copy = t.settings.fontFamilies[fontId];
              return (
                <button
                  key={fontId}
                  type="button"
                  className={styles.fontChoice}
                  data-active={active}
                  onClick={() => updatePreferences({ fontFamily: fontId })}
                  aria-pressed={active}
                >
                  <div className={styles.fontCardHeader}>
                    <div>
                      <div className={styles.fontName}>{copy.name}</div>
                      <div className={styles.fontDescription}>{copy.desc}</div>
                    </div>
                    {active && <Check className={styles.selectionMark} size={14} aria-hidden="true" />}
                  </div>
                  <div className={styles.specimen} style={{ fontFamily: FONT_FAMILY_STACKS[fontId] }}>
                    {copy.specimen}
                  </div>
                </button>
              );
            })}
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionTitle}>{t.settings.monoFontLabel}</div>
          <div className={styles.fontGrid}>
            {MONO_OPTIONS.map(monoId => {
              const active = preferences.monoFamily === monoId;
              const copy = t.settings.monoFamilies[monoId];
              return (
                <button
                  key={monoId}
                  type="button"
                  className={styles.fontChoice}
                  data-active={active}
                  onClick={() => updatePreferences({ monoFamily: monoId })}
                  aria-pressed={active}
                >
                  <div className={styles.fontCardHeader}>
                    <div>
                      <div className={styles.fontName}>{copy.name}</div>
                      <div className={styles.fontDescription}>{copy.desc}</div>
                    </div>
                    {active && <Check className={styles.selectionMark} size={14} aria-hidden="true" />}
                  </div>
                  <div className={`${styles.specimen} ${styles.monoSpecimen}`} style={{ fontFamily: MONO_FAMILY_STACKS[monoId] }}>
                    {copy.specimen}
                  </div>
                </button>
              );
            })}
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionTitle}>{t.settings.fontSizeLabel}</div>
          <div className={styles.segmented} role="group" aria-label={t.settings.fontSizeLabel}>
            {SIZE_OPTIONS.map(sizeId => {
              const active = preferences.fontSize === sizeId;
              const copy = t.settings.fontSizes[sizeId];
              return (
                <button
                  key={sizeId}
                  type="button"
                  className={styles.segment}
                  data-active={active}
                  onClick={() => updatePreferences({ fontSize: sizeId })}
                  aria-pressed={active}
                >
                  <span>{copy.label}</span>
                  <span className={styles.mono}>{copy.px}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className={styles.section}>
          <div className={styles.sectionTitle}>{t.settings.livePreviewLabel}</div>
          <div className={styles.previewRoot} data-layout="graphite">
            <div className={styles.previewSidebar} />
            <article className={styles.previewMain}>
              <div className={styles.previewHeader}>
                <strong>{t.settings.previewSender}</strong>
                <span className={styles.muted}>{t.settings.previewTime}</span>
              </div>
              <div className={styles.sectionBody}>
                <span className={styles.mono}>{t.settings.previewSession}</span>
                <span>{t.settings.previewBody}</span>
                <Badge tone="success">{t.settings.previewDelivery}</Badge>
              </div>
            </article>
          </div>
        </div>
      </section>

      <section className={styles.card} aria-labelledby="settings-language-title">
        <div className={styles.languageRow}>
          <div>
            <div className={styles.title} id="settings-language-title">
              <Globe size={16} aria-hidden="true" />
              <span>{t.settings.languageTitle}</span>
            </div>
            <div className={styles.description}>{t.settings.languageDesc}</div>
          </div>
          <Badge tone="neutral">{t.settings.languageActiveHint} {resolvedLanguageLabel}</Badge>
        </div>
        <div className={styles.segmented} role="group" aria-label={t.settings.languageTitle}>
          {LOCALE_OPTIONS.map(locale => {
            const active = preferences.locale === locale;
            const label = locale === "system"
              ? t.settings.languageSystem
              : locale === "zh-CN"
                ? t.settings.languageZh
                : t.settings.languageEn;
            return (
              <button
                key={locale}
                type="button"
                className={styles.segment}
                data-active={active}
                onClick={() => updatePreferences({ locale })}
                aria-pressed={active}
              >
                {active && <Check size={13} aria-hidden="true" />}
                <span>{label}</span>
              </button>
            );
          })}
        </div>
      </section>

      <section className={styles.card} aria-labelledby="settings-power-title">
        <div className={styles.powerHeader}>
          <div className={styles.powerHeading}>
            <span className={styles.powerIcon}><Moon size={16} aria-hidden="true" /></span>
            <div>
              <div className={styles.title} id="settings-power-title">{t.settings.powerTitle}</div>
              <div className={styles.description}>{t.settings.powerDesc}</div>
            </div>
          </div>
          <Badge tone={sleeping ? "warning" : "success"}>
            {sleeping ? t.settings.powerStatusSleeping : t.settings.powerStatusAwake}
          </Badge>
        </div>
        <ErrorBanner label={t.settings.powerTitle} message={powerFailure} />
        <div className={styles.powerControls}>
          <div className={styles.segmented} role="group" aria-label={t.settings.powerTitle}>
            {[
              { minutes: 0, label: t.settings.powerOff },
              { minutes: 30, label: t.settings.power30m },
              { minutes: 60, label: t.settings.power60m },
            ].map(option => {
              const active = idleSleepMinutes === option.minutes;
              return (
                <button
                  key={option.minutes}
                  type="button"
                  className={styles.segment}
                  data-active={active}
                  disabled={sleepBusy || powerPending || !onChangeIdleSleepMinutes}
                  onClick={() => void runPowerAction(() => onChangeIdleSleepMinutes?.(option.minutes))}
                  aria-pressed={active}
                >
                  {active && <Check size={13} aria-hidden="true" />}
                  <span>{option.label}</span>
                </button>
              );
            })}
          </div>
          {sleeping ? (
            <Button
              variant="primary"
              disabled={sleepBusy || powerPending || !onWakeDaemon}
              busy={powerPending}
              onClick={() => void runPowerAction(onWakeDaemon)}
            >
              <Sun size={13} aria-hidden="true" />
              {t.settings.powerWakeNow}
            </Button>
          ) : (
            <Button
              disabled={sleepBusy || powerPending || !onSleepDaemon}
              busy={powerPending}
              onClick={() => void runPowerAction(onSleepDaemon)}
            >
              <Moon size={13} aria-hidden="true" />
              {t.settings.powerSleepNow}
            </Button>
          )}
        </div>
        <div className={styles.hint}>{t.settings.powerHint}</div>
      </section>

      <section className={styles.card}>
        <div className={styles.footer}>
          <div className={styles.footerCopy}>
            <ShieldCheck size={17} aria-hidden="true" />
            <div>
              <div className={styles.footerTitle}>{t.settings.zeroInterferenceTitle}</div>
              <div className={styles.muted}>{t.settings.zeroInterferenceDesc}</div>
            </div>
          </div>
          <div className={styles.footerActions}>
            {onReplayOnboarding && (
              <ActionButton action={onReplayOnboarding}>
                <Compass size={13} aria-hidden="true" />
                {t.settings.replayOnboarding}
              </ActionButton>
            )}
            <Button ref={resetButtonRef} onClick={() => setResetOpen(true)}>
              <RotateCcw size={13} aria-hidden="true" />
              {t.settings.resetDefaults}
            </Button>
          </div>
        </div>
      </section>

      <ConfirmDialog
        open={resetOpen}
        onOpenChange={setResetOpen}
        title={local.resetTitle}
        description={local.resetDescription}
        confirmLabel={local.resetConfirm}
        cancelLabel={local.resetCancel}
        destructive
        returnFocusRef={resetButtonRef}
        onConfirm={() => {
          resetPreferences();
          setResetOpen(false);
        }}
      />
    </div>
  );
}
