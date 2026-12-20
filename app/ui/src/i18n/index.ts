import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import LanguageDetector from "i18next-browser-languagedetector";

import en from "./locales/en.json";
import es from "./locales/es.json";
import de from "./locales/de.json";
import fr from "./locales/fr.json";
import pt from "./locales/pt.json";
import ru from "./locales/ru.json";
import ja from "./locales/ja.json";
import zhHans from "./locales/zh-Hans.json";
import it from "./locales/it.json";
import tr from "./locales/tr.json";
import pl from "./locales/pl.json";
import ko from "./locales/ko.json";
import ar from "./locales/ar.json";
import hi from "./locales/hi.json";
import id from "./locales/id.json";
import vi from "./locales/vi.json";
import nl from "./locales/nl.json";
import uk from "./locales/uk.json";
import th from "./locales/th.json";
import fa from "./locales/fa.json";
import he from "./locales/he.json";
import sv from "./locales/sv.json";
import ro from "./locales/ro.json";
import el from "./locales/el.json";
import cs from "./locales/cs.json";

/** Languages shipped in Getrix (app + browser extension share this list). */
export const LANGUAGES = [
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

export type LangCode = (typeof LANGUAGES)[number]["code"];

export const RTL_LANGUAGES = new Set(["ar", "fa", "he"]);

export const resources = {
  en: { translation: en },
  es: { translation: es },
  de: { translation: de },
  fr: { translation: fr },
  pt: { translation: pt },
  ru: { translation: ru },
  ja: { translation: ja },
  "zh-Hans": { translation: zhHans },
  it: { translation: it },
  tr: { translation: tr },
  pl: { translation: pl },
  ko: { translation: ko },
  ar: { translation: ar },
  hi: { translation: hi },
  id: { translation: id },
  vi: { translation: vi },
  nl: { translation: nl },
  uk: { translation: uk },
  th: { translation: th },
  fa: { translation: fa },
  he: { translation: he },
  sv: { translation: sv },
  ro: { translation: ro },
  el: { translation: el },
  cs: { translation: cs },
} as const;

export function applyDocumentLanguage(lng: string): void {
  document.documentElement.lang = lng;
  document.documentElement.dir = RTL_LANGUAGES.has(lng) ? "rtl" : "ltr";
}

void i18n
  .use(LanguageDetector)
  .use(initReactI18next)
  .init({
    resources,
    fallbackLng: "en",
    supportedLngs: LANGUAGES.map((l) => l.code),
    load: "languageOnly",
    interpolation: { escapeValue: false },
    detection: {
      // Explicit ui_language is applied by setLanguage / initFromSettings;
      // localStorage keeps the choice across dialog windows before settings load.
      order: ["localStorage", "navigator", "htmlTag"],
      lookupLocalStorage: "getrix.language",
      caches: ["localStorage"],
    },
  })
  .then(() => applyDocumentLanguage(i18n.resolvedLanguage || "en"))
  .catch(() => applyDocumentLanguage("en"));

i18n.on("languageChanged", (lng) => applyDocumentLanguage(lng));

/** Apply a persisted ui_language value (from backend settings). Empty = system default. */
export async function setLanguage(lng: string): Promise<void> {
  if (!lng) {
    const nav = navigator.language || "en";
    const match = LANGUAGES.find((l) => l.code === nav || l.code === nav.split("-")[0]);
    // zh-Hans special case
    if (nav.startsWith("zh")) {
      await i18n.changeLanguage("zh-Hans");
      return;
    }
    await i18n.changeLanguage(match?.code || "en");
    return;
  }
  const code = LANGUAGES.some((l) => l.code === lng) ? lng : "en";
  await i18n.changeLanguage(code);
}

export default i18n;
