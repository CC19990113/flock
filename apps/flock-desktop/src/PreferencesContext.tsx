import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { flushSync } from "react-dom";
import { getMessages, type Messages } from "./i18n";
import {
  applyPreferencesToDocument,
  DEFAULT_PREFERENCES,
  loadPreferences,
  resolveLocale,
  resolveTheme,
  savePreferences,
  syncNativePreferences,
  type AppPreferences,
  type ResolvedLocale,
  type ResolvedTheme,
  type ThemeMode,
  type ThemeTransitionOrigin,
} from "./preferences";

type ViewTransitionDocument = Document & {
  startViewTransition?: (updateCallback: () => void) => { ready: Promise<void> };
};

interface PreferencesContextValue {
  preferences: AppPreferences;
  resolvedTheme: ResolvedTheme;
  resolvedLocale: ResolvedLocale;
  systemTheme: ResolvedTheme;
  reducedMotion: boolean;
  t: Messages;
  updatePreferences: (patch: Partial<AppPreferences>) => void;
  setThemeWithTransition: (theme: ThemeMode, origin?: ThemeTransitionOrigin) => void;
  resetPreferences: () => void;
}

const PreferencesContext = createContext<PreferencesContextValue | null>(null);

function useMediaQuery(query: string): boolean {
  const media = useMemo(
    () => typeof window !== "undefined" ? window.matchMedia?.(query) : undefined,
    [query]
  );
  const subscribe = useCallback((notify: () => void) => {
    media?.addEventListener("change", notify);
    return () => media?.removeEventListener("change", notify);
  }, [media]);
  return useSyncExternalStore(subscribe, () => media?.matches ?? false, () => false);
}

function subscribeLanguage(notify: () => void) {
  window.addEventListener("languagechange", notify);
  return () => window.removeEventListener("languagechange", notify);
}

export const PreferencesProvider: React.FC<{ children: React.ReactNode }> = ({
  children,
}) => {
  const [preferences, setPreferences] = useState<AppPreferences>(() =>
    loadPreferences()
  );
  const systemTheme = useMediaQuery("(prefers-color-scheme: dark)") ? "dark" : "light";
  const systemReducedMotion = useMediaQuery("(prefers-reduced-motion: reduce)");
  const reducedMotion = preferences.motion === "reduce" || systemReducedMotion;
  const resolvedTheme = resolveTheme(preferences.theme, systemTheme);
  const resolvedLocale = useSyncExternalStore(
    subscribeLanguage,
    () => resolveLocale(preferences.locale),
    () => resolveLocale(preferences.locale)
  );

  useLayoutEffect(() => {
    applyPreferencesToDocument(preferences, systemTheme);
  }, [preferences, systemTheme, resolvedLocale]);

  useEffect(() => {
    savePreferences(preferences);
  }, [preferences]);

  // StrictMode may replay the mount effect with the same native payload.
  const lastSync = useRef<{ theme: ThemeMode; locale: ResolvedLocale } | null>(null);
  useEffect(() => {
    const last = lastSync.current;
    if (last?.theme === preferences.theme && last.locale === resolvedLocale) return;
    lastSync.current = { theme: preferences.theme, locale: resolvedLocale };
    void syncNativePreferences(preferences.theme, resolvedLocale);
  }, [preferences.theme, resolvedLocale]);

  const updatePreferences = useCallback((patch: Partial<AppPreferences>) => {
    setPreferences((prev) => ({ ...prev, ...patch }));
  }, []);

  const setThemeWithTransition = useCallback(
    (theme: ThemeMode, origin?: ThemeTransitionOrigin): void => {
      const nextResolved = resolveTheme(theme, systemTheme);
      if (
        typeof document === "undefined" ||
        typeof window === "undefined" ||
        reducedMotion ||
        nextResolved === resolvedTheme
      ) {
        updatePreferences({ theme });
        return;
      }

      const doc = document as ViewTransitionDocument;
      if (typeof doc.startViewTransition !== "function") {
        updatePreferences({ theme });
        return;
      }

      const x = origin?.x ?? window.innerWidth / 2;
      const y = origin?.y ?? window.innerHeight / 2;
      const endRadius = Math.hypot(
        Math.max(x, window.innerWidth - x),
        Math.max(y, window.innerHeight - y),
      );
      const root = document.documentElement;
      if (!root) {
        updatePreferences({ theme });
        return;
      }

      try {
        const transition = doc.startViewTransition(() => {
          flushSync(() => updatePreferences({ theme }));
          root.dataset.theme = nextResolved;
          root.classList?.toggle?.("dark", nextResolved === "dark");
          root.classList?.toggle?.("light", nextResolved === "light");
          root.style.colorScheme = nextResolved;
        });

        transition.ready
          .then(() => {
            if (typeof root.animate !== "function") return;
            const start = `circle(0px at ${x}px ${y}px)`;
            const end = `circle(${endRadius}px at ${x}px ${y}px)`;
            const toDark = nextResolved === "dark";
            root.animate(
              { clipPath: toDark ? [end, start] : [start, end] },
              {
                duration: 420,
                easing: "cubic-bezier(0.22, 1, 0.36, 1)",
                pseudoElement: toDark
                  ? "::view-transition-old(root)"
                  : "::view-transition-new(root)",
              },
            );
          })
          .catch(() => {});
      } catch {
        updatePreferences({ theme });
      }
    },
    [reducedMotion, resolvedTheme, systemTheme, updatePreferences],
  );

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
      reducedMotion,
      t,
      updatePreferences,
      setThemeWithTransition,
      resetPreferences,
    }),
    [
      preferences,
      resolvedTheme,
      resolvedLocale,
      systemTheme,
      reducedMotion,
      t,
      updatePreferences,
      setThemeWithTransition,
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
