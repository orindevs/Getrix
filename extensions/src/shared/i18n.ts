// Shared extension strings for the 25 Getrix languages (C-15).
// Only English is bundled (sync fallback). Other dictionaries ship as
// locales/<code>.json in each build tree and are fetched lazily, once,
// by the context that needs them — the all-frames content script and
// the MV3 service worker no longer parse ~300 KB of unused languages.
// Language code is synced from the app (ui_language) via get_settings.

import enJson from "./locales/en.json";
import { api } from "./platform";

export const EXT_LANGUAGES = [
  { code: "en", label: "English" },
  { code: "es", label: "Español" },
  { code: "de", label: "Deutsch" },
  { code: "fr", label: "Français" },
  { code: "pt", label: "Português" },
  { code: "ru", label: "Русский" },
  { code: "ja", label: "日本語" },
  { code: "zh-Hans", label: "简体中文" },
  { code: "it", label: "Italiano" },
  { code: "tr", label: "Türkçe" },
  { code: "pl", label: "Polski" },
  { code: "ko", label: "한국어" },
  { code: "ar", label: "العربية" },
  { code: "hi", label: "हिन्दी" },
  { code: "id", label: "Bahasa Indonesia" },
  { code: "vi", label: "Tiếng Việt" },
  { code: "nl", label: "Nederlands" },
  { code: "uk", label: "Українська" },
  { code: "th", label: "ไทย" },
  { code: "fa", label: "فارسی" },
  { code: "he", label: "עברית" },
  { code: "sv", label: "Svenska" },
  { code: "ro", label: "Română" },
  { code: "el", label: "Ελληνικά" },
  { code: "cs", label: "Čeština" },
] as const;
export type ExtLangCode = (typeof EXT_LANGUAGES)[number]["code"];

type Dict = Record<string, string>;
const en: Dict = enJson as Dict;
const CODES = new Set<string>(EXT_LANGUAGES.map((l) => l.code));
const loaded = new Map<string, Dict>([["en", en]]);
const inflight = new Map<string, Promise<void>>();

export function normalizeExtLang(code: string | undefined | null): ExtLangCode {
  if (!code) return "en";
  if (CODES.has(code)) return code as ExtLangCode;
  const base = code.split("-")[0] ?? "";
  if (base === "zh") return "zh-Hans";
  if (CODES.has(base)) return base as ExtLangCode;
  return "en";
}

/** Loaded dictionary for `code`, if any (background serves these
 *  to content scripts so locales need no web-accessible entry). */
export function extDict(code: string | undefined | null): Dict | undefined {
  return loaded.get(normalizeExtLang(code));
}

/** Registers a dictionary (used by tests; runtime loads via fetch). */
export function registerExtDict(code: string, dict: Dict): void {
  loaded.set(normalizeExtLang(code), dict);
}

export function extLanguageLoaded(code: string | undefined | null): boolean {
  return loaded.has(normalizeExtLang(code));
}

/**
 * Loads locales/<code>.json for `lang` if not already loaded.
 * Never rejects: on any failure extT falls back to English.
 * Extension contexts fetch it directly; content scripts ask the
 * background (no web_accessible_resources fingerprint).
 */
export function ensureExtLanguage(
  lang: string | undefined | null,
): Promise<void> {
  const code = normalizeExtLang(lang);
  if (loaded.has(code)) return Promise.resolve();
  const pending = inflight.get(code);
  if (pending) return pending;
  const p = (async () => {
    try {
      const url = api?.runtime?.getURL?.(`locales/${code}.json`);
      if (url && typeof fetch === "function") {
        const res = await fetch(url).catch(() => null);
        if (res?.ok) {
          const dict = (await res.json()) as Dict;
          if (dict && typeof dict === "object") loaded.set(code, dict);
        }
      }
      if (!loaded.has(code) && typeof document !== "undefined" && api?.runtime?.sendMessage) {
        // Content scripts cannot fetch extension resources without a
        // web_accessible_resources entry — which would also let any
        // site fingerprint the extension (audit low). Ask the
        // background instead; it can fetch its own resources.
        const r = (await api.runtime
          .sendMessage({ type: "get-locale", lang: code })
          .catch(() => null)) as { dict?: unknown } | null;
        if (r?.dict && typeof r.dict === "object" && !Array.isArray(r.dict)) {
          const dict: Dict = {};
          for (const [k, v] of Object.entries(r.dict as Record<string, unknown>).slice(0, 500)) {
            if (typeof v === "string" && k.length <= 64 && v.length <= 1000) dict[k] = v;
          }
          if (Object.keys(dict).length) loaded.set(code, dict);
        }
      }
    } catch {
      /* English fallback stays */
    } finally {
      inflight.delete(code);
    }
  })();
  inflight.set(code, p);
  return p;
}

export function extT(lang: string | undefined | null, key: string): string {
  const code = normalizeExtLang(lang);
  const d = loaded.get(code) ?? en;
  return d[key] ?? en[key] ?? key;
}
