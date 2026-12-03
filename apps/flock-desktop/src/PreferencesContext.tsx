import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import { getMessages, type Messages } from "./i18n";
import {
  applyPreferencesToDocument,
  DEFAULT_PREFERENCES,
  getSystemTheme,
  loadPreferences,
  savePreferences,
  syncNativePreferences,
  type AppPreferences,
  type ResolvedLocale,
  type ResolvedTheme,
} from "./preferences";

interface PreferencesContextValue {
  preferences: AppPreferences;
  resolvedTheme: ResolvedTheme;
  resolvedLocale: ResolvedLocale;
  systemTheme: ResolvedTheme;
  t: Messages;
  updatePreferences: (patch: Partial<AppPreferences>) => void;
  resetPreferences: () => void;
}

const PreferencesContext = createContext<PreferencesContextValue | null>(null);

export const PreferencesProvider: React.FC<{ children: React.ReactNode }> = ({
  children,
}) => {
  const [preferences, setPreferences] = useState<AppPreferences>(() =>
    loadPreferences()
  );
  const [systemTheme, setSystemTheme] = useState<ResolvedTheme>(() =>
    getSystemTheme()
  );

  useEffect(() => {
    if (typeof window === "undefined" || !window.matchMedia) return;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (ev: MediaQueryListEvent) => {
      setSystemTheme(ev.matches ? "dark" : "light");
    };
    setSystemTheme(media.matches ? "dark" : "light");
    media.addEventListener("change", onChange);
    return () => {
      media.removeEventListener("change", onChange);
    };
  }, []);

  const { resolvedTheme, resolvedLocale } = useMemo(
    () => applyPreferencesToDocument(preferences, systemTheme),
    [preferences, systemTheme]
  );

  useEffect(() => {
    savePreferences(preferences);
    void syncNativePreferences(preferences.theme, resolvedLocale);
  }, [preferences, resolvedLocale]);

  const updatePreferences = useCallback((patch: Partial<AppPreferences>) => {
    setPreferences((prev) => ({ ...prev, ...patch }));
  }, []);

  const resetPreferences = useCallback(() => {
    setPreferences({ ...DEFAULT_PREFERENCES });
  }, []);

  const t = useMemo(() => getMessages(resolvedLocale), [resolvedLocale]);

  const value = useMemo<PreferencesContextValue>(
    () => ({
      preferences,
      resolvedTheme,
      resolvedLocale,
      systemTheme,
      t,
      updatePreferences,
      resetPreferences,
    }),
    [
      preferences,
      resolvedTheme,
      resolvedLocale,
      systemTheme,
      t,
      updatePreferences,
      resetPreferences,
    ]
  );

  return (
    <PreferencesContext.Provider value={value}>
      {children}
    </PreferencesContext.Provider>
  );
};

export function usePreferences(): PreferencesContextValue {
  const ctx = useContext(PreferencesContext);
  if (!ctx) {
    throw new Error("usePreferences must be used within PreferencesProvider");
  }
  return ctx;
}
