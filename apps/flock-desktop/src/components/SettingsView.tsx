import React from "react";
import {
  Check,
  Database,
  Globe,
  Palette,
  RotateCcw,
  ShieldCheck,
  SlidersHorizontal,
  Type,
} from "lucide-react";
import { usePreferences } from "../PreferencesContext";
import {
  FONT_FAMILY_STACKS,
  MONO_FAMILY_STACKS,
  type FontFamilyId,
  type FontSizeId,
  type LocaleMode,
  type MonoFamilyId,
  type ThemeMode,
  type UiStyleId,
} from "../preferences";

const STYLE_OPTIONS: UiStyleId[] = ["instrument", "graphite", "ledger"];
const THEME_OPTIONS: ThemeMode[] = ["system", "light", "dark"];
const FONT_OPTIONS: FontFamilyId[] = ["system", "humanist", "serif", "mono"];
const MONO_OPTIONS: MonoFamilyId[] = ["sf_mono", "jetbrains", "fira", "menlo"];
const SIZE_OPTIONS: FontSizeId[] = ["sm", "md", "lg", "xl"];
const LOCALE_OPTIONS: LocaleMode[] = ["system", "zh-CN", "en"];

const StylePreviewThumbnail: React.FC<{
  styleId: UiStyleId;
  resolvedTheme: "light" | "dark";
}> = ({ styleId, resolvedTheme }) => {
  const tone = resolvedTheme === "dark" ? "is-dark" : "is-light";
  return (
    <div
      className={`sp-preview sp-${styleId} ${tone}`}
      aria-hidden="true"
    >
      <div className="sp-side">
        <div className="sp-line sp-w70" />
        <div className="sp-pill-nav" />
        <div className="sp-line sp-w55" />
      </div>
      <div className="sp-main">
        <div className="sp-top">
          <div className="sp-line sp-w40" />
          <div className="sp-cta" />
        </div>
        {styleId === "instrument" && (
          <div className="sp-body-3col">
            <div className="sp-box"><span className="sp-led" /></div>
            <div className="sp-box"><span className="sp-led" /></div>
            <div className="sp-box" />
            <div className="sp-box" />
            <div className="sp-box" />
            <div className="sp-box" />
          </div>
        )}
        {styleId === "graphite" && (
          <div className="sp-body-2col">
            <div className="sp-seg">
              <span className="sp-seg-on" />
              <span />
            </div>
            <div className="sp-2grid">
              <div className="sp-gcard" />
              <div className="sp-gcard" />
            </div>
          </div>
        )}
        {styleId === "ledger" && (
          <div className="sp-body-ledger">
            <div className="sp-kpi-row">
              <span className="sp-kpi-dot" />
              <span className="sp-kpi-dot" />
              <span className="sp-kpi-dot" />
            </div>
            <div className="sp-lrow" />
            <div className="sp-lrow" />
            <div className="sp-lrow" />
          </div>
        )}
      </div>
    </div>
  );
};

const ThemePreviewThumbnail: React.FC<{ mode: ThemeMode }> = ({ mode }) => {
  if (mode === "system") {
    return (
      <div className="theme-preview theme-preview-split" aria-hidden="true">
        <div className="theme-preview-half theme-preview-light">
          <div className="tp-sidebar">
            <div className="tp-bar" style={{ width: "80%" }} />
            <div className="tp-bar" style={{ width: "65%" }} />
            <div className="tp-bar" style={{ width: "70%" }} />
          </div>
          <div className="tp-main">
            <div className="tp-topbar">
              <span className="tp-dot" />
            </div>
            <div className="tp-body">
              <div className="tp-card">
                <div className="tp-bar" style={{ width: "78%" }} />
                <div className="tp-bar" style={{ width: "52%" }} />
              </div>
              <div className="tp-card">
                <div className="tp-bar" style={{ width: "62%" }} />
              </div>
            </div>
          </div>
        </div>
        <div className="theme-preview-half theme-preview-dark">
          <div className="tp-sidebar">
            <div className="tp-bar" style={{ width: "75%" }} />
            <div className="tp-bar" style={{ width: "60%" }} />
            <div className="tp-bar" style={{ width: "68%" }} />
          </div>
          <div className="tp-main">
            <div className="tp-topbar">
              <span className="tp-dot" />
            </div>
            <div className="tp-body">
              <div className="tp-card">
                <div className="tp-bar" style={{ width: "74%" }} />
                <div className="tp-bar" style={{ width: "48%" }} />
              </div>
              <div className="tp-card">
                <div className="tp-bar" style={{ width: "58%" }} />
              </div>
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div
      className={`theme-preview ${
        mode === "dark" ? "theme-preview-dark" : "theme-preview-light"
      }`}
      aria-hidden="true"
    >
      <div className="tp-sidebar">
        <div className="tp-bar" style={{ width: "72%" }} />
        <div className="tp-bar" style={{ width: "58%" }} />
        <div className="tp-bar" style={{ width: "64%" }} />
        <div className="tp-bar" style={{ width: "50%", marginTop: "auto" }} />
      </div>
      <div className="tp-main">
        <div className="tp-topbar">
          <span className="tp-dot" />
          <div className="tp-bar" style={{ width: "36%" }} />
        </div>
        <div className="tp-body">
          <div className="tp-card">
            <div className="tp-bar" style={{ width: "76%" }} />
            <div className="tp-bar" style={{ width: "54%" }} />
          </div>
          <div className="tp-card">
            <div className="tp-bar" style={{ width: "64%" }} />
          </div>
        </div>
      </div>
    </div>
  );
};

interface SettingsViewProps {
  onOpenWizard?: () => void;
  online?: boolean;
}

export const SettingsView: React.FC<SettingsViewProps> = ({
  onOpenWizard,
  online = true,
}) => {
  const {
    preferences,
    resolvedTheme,
    resolvedLocale,
    t,
    updatePreferences,
    resetPreferences,
  } = usePreferences();

  const resolvedThemeLabel =
    resolvedTheme === "dark" ? t.settings.themeNames.dark : t.settings.themeNames.light;

  const resolvedLanguageLabel =
    resolvedLocale === "zh-CN"
      ? t.settings.languageResolvedZh
      : t.settings.languageResolvedEn;

  return (
    <div className="page-scroll">
      <div className="settings-container">
        {/* Section 1: Theme / Appearance */}
        <section className="card settings-card">
          <div className="settings-section-header">
            <div>
              <div className="settings-section-title">
                <Palette size={16} />
                <span>{t.settings.appearanceTitle}</span>
              </div>
              <div className="settings-section-desc">{t.settings.appearanceDesc}</div>
            </div>
            {preferences.theme === "system" && (
              <span className="pill accent">
                {t.settings.currentResolvedPrefix} {resolvedThemeLabel}
              </span>
            )}
          </div>

          <div className="settings-subsection">
            <div>
              <div className="field-label">{t.settings.uiStyleLabel}</div>
              <div className="settings-section-desc">{t.settings.uiStyleDesc}</div>
            </div>
            <div className="theme-grid">
              {STYLE_OPTIONS.map((styleId) => {
                const active = preferences.uiStyle === styleId;
                const copy = t.settings.uiStyles[styleId];
                return (
                  <button
                    key={styleId}
                    type="button"
                    className={`theme-card ${active ? "active" : ""}`}
                    onClick={() => updatePreferences({ uiStyle: styleId })}
                    aria-pressed={active}
                  >
                    <StylePreviewThumbnail
                      styleId={styleId}
                      resolvedTheme={resolvedTheme}
                    />
                    <div className="theme-card-meta">
                      <div>
                        <div className="theme-card-title">{copy.name}</div>
                        <div className="theme-card-desc">{copy.desc}</div>
                      </div>
                      {active && (
                        <span className="pill accent">
                          <Check size={11} />
                        </span>
                      )}
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          <div className="settings-subsection">
            <div className="field-label">{t.settings.colorModeLabel}</div>
            <div className="theme-grid">
              {THEME_OPTIONS.map((mode) => {
                const active = preferences.theme === mode;
                return (
                  <button
                    key={mode}
                    type="button"
                    className={`theme-card ${active ? "active" : ""}`}
                    onClick={() => updatePreferences({ theme: mode })}
                    aria-pressed={active}
                  >
                    <ThemePreviewThumbnail mode={mode} />
                    <div className="theme-card-meta">
                      <div>
                        <div className="theme-card-title">
                          {t.settings.themeNames[mode]}
                        </div>
                        <div className="theme-card-desc">
                          {t.settings.themeDescs[mode]}
                        </div>
                      </div>
                      {active && (
                        <span className="pill accent">
                          <Check size={11} />
                        </span>
                      )}
                    </div>
                  </button>
                );
              })}
            </div>
          </div>
        </section>

        {/* Section 2: Typography & Font Size */}
        <section className="card settings-card">
          <div className="settings-section-header">
            <div>
              <div className="settings-section-title">
                <Type size={16} />
                <span>{t.settings.typographyTitle}</span>
              </div>
              <div className="settings-section-desc">{t.settings.typographyDesc}</div>
            </div>
          </div>

          {/* Interface Font */}
          <div className="settings-subsection">
            <div className="field-label">{t.settings.interfaceFontLabel}</div>
            <div className="font-grid">
              {FONT_OPTIONS.map((fontId) => {
                const active = preferences.fontFamily === fontId;
                const copy = t.settings.fontFamilies[fontId];
                return (
                  <button
                    key={fontId}
                    type="button"
                    className={`font-card ${active ? "active" : ""}`}
                    onClick={() => updatePreferences({ fontFamily: fontId })}
                    aria-pressed={active}
                  >
                    <div className="font-card-top">
                      <div>
                        <div className="font-card-name">{copy.name}</div>
                        <div className="font-card-desc">{copy.desc}</div>
                      </div>
                      {active && (
                        <span className="pill accent">
                          <Check size={11} />
                        </span>
                      )}
                    </div>
                    <div
                      className="font-specimen"
                      style={{ fontFamily: FONT_FAMILY_STACKS[fontId] }}
                    >
                      {copy.specimen}
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Monospace Font */}
          <div className="settings-subsection">
            <div className="field-label">{t.settings.monoFontLabel}</div>
            <div className="font-grid">
              {MONO_OPTIONS.map((monoId) => {
                const active = preferences.monoFamily === monoId;
                const copy = t.settings.monoFamilies[monoId];
                return (
                  <button
                    key={monoId}
                    type="button"
                    className={`font-card ${active ? "active" : ""}`}
                    onClick={() => updatePreferences({ monoFamily: monoId })}
                    aria-pressed={active}
                  >
                    <div className="font-card-top">
                      <div>
                        <div className="font-card-name">{copy.name}</div>
                        <div className="font-card-desc">{copy.desc}</div>
                      </div>
                      {active && (
                        <span className="pill accent">
                          <Check size={11} />
                        </span>
                      )}
                    </div>
                    <div
                      className="font-specimen"
                      style={{
                        fontFamily: MONO_FAMILY_STACKS[monoId],
                        fontSize: "var(--text-sm)",
                      }}
                    >
                      {copy.specimen}
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Font Size */}
          <div className="settings-subsection">
            <div className="field-label">{t.settings.fontSizeLabel}</div>
            <div className="segmented" role="group" aria-label={t.settings.fontSizeLabel}>
              {SIZE_OPTIONS.map((sizeId) => {
                const active = preferences.fontSize === sizeId;
                const copy = t.settings.fontSizes[sizeId];
                return (
                  <button
                    key={sizeId}
                    type="button"
                    className={`segmented-btn ${active ? "active" : ""}`}
                    onClick={() => updatePreferences({ fontSize: sizeId })}
                    aria-pressed={active}
                  >
                    <span>{copy.label}</span>
                    <span className="mono" style={{ opacity: 0.72 }}>
                      {copy.px}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Live Preview Card */}
          <div className="settings-subsection">
            <div className="field-label">{t.settings.livePreviewLabel}</div>
            <div className="settings-preview-box">
              <article className="msg-card" style={{ margin: 0 }}>
                <div className="msg-head">
                  <div className="msg-sender">
                    <span>{t.settings.previewSender}</span>
                    <span className="pill slate mono">{t.settings.previewSession}</span>
                  </div>
                  <span className="mono" style={{ color: "var(--text-muted)" }}>
                    {t.settings.previewTime}
                  </span>
                </div>
                <div className="msg-body">{t.settings.previewBody}</div>
                <div className="msg-deliveries">
                  <span className="pill green">{t.settings.previewDelivery}</span>
                </div>
              </article>
            </div>
          </div>
        </section>

        {/* Section 3: Language */}
        <section className="card settings-card">
          <div className="settings-section-header">
            <div>
              <div className="settings-section-title">
                <Globe size={16} />
                <span>{t.settings.languageTitle}</span>
              </div>
              <div className="settings-section-desc">{t.settings.languageDesc}</div>
            </div>
            <span className="pill slate">
              {t.settings.languageActiveHint} {resolvedLanguageLabel}
            </span>
          </div>

          <div className="segmented" role="group" aria-label={t.settings.languageTitle}>
            {LOCALE_OPTIONS.map((loc) => {
              const active = preferences.locale === loc;
              const label =
                loc === "system"
                  ? t.settings.languageSystem
                  : loc === "zh-CN"
                  ? t.settings.languageZh
                  : t.settings.languageEn;
              return (
                <button
                  key={loc}
                  type="button"
                  className={`segmented-btn ${active ? "active" : ""}`}
                  onClick={() => updatePreferences({ locale: loc })}
                  aria-pressed={active}
                >
                  {active && <Check size={13} />}
                  <span>{label}</span>
                </button>
              );
            })}
          </div>
        </section>

        {/* Section 4: SessionGraph Sync Sources */}
        {onOpenWizard && (
          <section className="card settings-footer-bar">
            <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
              <Database size={17} style={{ color: "var(--accent)", flexShrink: 0 }} />
              <div>
                <div style={{ fontWeight: 600 }}>{t.settings.sessiongraphTitle}</div>
                <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)" }}>
                  {t.settings.sessiongraphDesc}
                </div>
              </div>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              disabled={!online}
              onClick={onOpenWizard}
            >
              <SlidersHorizontal size={13} />
              {t.settings.setupSourcesBtn}
            </button>
          </section>
        )}

        {/* Footer: Zero-Interference & Reset */}
        <section className="card settings-footer-bar">
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <ShieldCheck size={17} style={{ color: "var(--green)", flexShrink: 0 }} />
            <div>
              <div style={{ fontWeight: 600 }}>{t.settings.zeroInterferenceTitle}</div>
              <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)" }}>
                {t.settings.zeroInterferenceDesc}
              </div>
            </div>
          </div>
          <button
            type="button"
            className="btn btn-sm"
            onClick={resetPreferences}
          >
            <RotateCcw size={13} />
            {t.settings.resetDefaults}
          </button>
        </section>
      </div>
    </div>
  );
};
