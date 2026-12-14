import React, { createContext, useCallback, useContext, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export interface LanguageInfo {
  code: string;
  label: string;
}

interface I18nContextValue {
  language: string;
  languages: LanguageInfo[];
  tr: (text: string) => string;
  setLanguage: (code: string) => Promise<string>;
  reloadTranslations: () => Promise<number>;
  ready: boolean;
}

const DEFAULT_LANGUAGES: LanguageInfo[] = [
  { code: "en", label: "English" },
  { code: "zh_TW", label: "\u7e41\u9ad4\u4e2d\u6587" },
  { code: "zh_CN", label: "\u7b80\u4f53\u4e2d\u6587" },
];

const I18nContext = createContext<I18nContextValue>({
  language: "en",
  languages: DEFAULT_LANGUAGES,
  tr: (text: string) => text,
  setLanguage: async (code: string) => code,
  reloadTranslations: async () => 0,
  ready: false,
});

export function I18nProvider({ children }: { children: React.ReactNode }) {
  const [language, setLanguageState] = useState<string>("en");
  const [languages, setLanguages] = useState<LanguageInfo[]>(DEFAULT_LANGUAGES);
  const [table, setTable] = useState<Record<string, string>>({});
  const [ready, setReady] = useState<boolean>(false);

  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const [langs, current, tbl] = await Promise.all([
          invoke<LanguageInfo[]>("i18n_languages_cmd"),
          invoke<string>("i18n_get_language_cmd"),
          invoke<Record<string, string>>("i18n_get_table_cmd", { code: null }),
        ]);
        if (!active) return;
        if (langs && langs.length > 0) setLanguages(langs);
        setLanguageState(current || "en");
        setTable(tbl || {});
      } catch {
        // Non-Tauri browser preview fallback
      } finally {
        if (active) setReady(true);
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  const tr = useCallback(
    (text: string): string => {
      if (!text) return text;
      const mapped = table[text];
      return mapped && mapped.length > 0 ? mapped : text;
    },
    [table],
  );

  const setLanguage = useCallback(async (code: string): Promise<string> => {
    try {
      const applied = await invoke<string>("i18n_set_language_cmd", { code });
      const tbl = await invoke<Record<string, string>>("i18n_get_table_cmd", { code: applied });
      setLanguageState(applied);
      setTable(tbl || {});
      return applied;
    } catch {
      setLanguageState(code);
      return code;
    }
  }, []);

  const reloadTranslations = useCallback(async (): Promise<number> => {
    try {
      const count = await invoke<number>("i18n_reload_cmd");
      const [current, tbl] = await Promise.all([
        invoke<string>("i18n_get_language_cmd"),
        invoke<Record<string, string>>("i18n_get_table_cmd", { code: null }),
      ]);
      setLanguageState(current || "en");
      setTable(tbl || {});
      return count;
    } catch {
      return 0;
    }
  }, []);

  const value = useMemo<I18nContextValue>(
    () => ({
      language,
      languages,
      tr,
      setLanguage,
      reloadTranslations,
      ready,
    }),
    [language, languages, tr, setLanguage, reloadTranslations, ready],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  return useContext(I18nContext);
}
