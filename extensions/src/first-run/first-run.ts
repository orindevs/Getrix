// First-run onboarding (docs/05 section 8): 3 steps — welcome,
// optional cookies permission, connection test.

import { permissionsRequest } from "../shared/platform";
import { hello, openApp, request, NmRequestError } from "../shared/protocol";
import { loadSettings, saveSettings, wireSettingsListener } from "../shared/settings";
import { ensureExtLanguage, extT } from "../shared/i18n";

const $ = (id: string) => document.getElementById(id)!;
let lang = "en";

function T(key: string): string {
  return extT(lang, key);
}

function applyLanguage(): void {
  document.title = T("fr.welcome");
  document.querySelectorAll<HTMLElement>("[data-i18n]").forEach((el) => {
    const key = el.getAttribute("data-i18n");
    if (key) el.textContent = T(key);
  });
}

function showStep(n: 1 | 2 | 3): void {
  for (const i of [1, 2, 3] as const) {
    $(`step${i}`).classList.toggle("hidden", i !== n);
    $(`stepBar${i}`).classList.toggle("done", i <= n);
  }
}

async function finish(): Promise<void> {
  await saveSettings({ onboarded: true });
  window.close();
}

async function init(): Promise<void> {
  wireSettingsListener();
  const settings = await loadSettings();
  lang = settings.language || "en";
  await ensureExtLanguage(lang);
  applyLanguage();
  showStep(1);

  $("toStep2").addEventListener("click", async () => {
    // C-12: takeover-failure notifications need the optional
    // notifications permission; ask here (user gesture) and turn
    // the setting off if declined.
    const granted = await permissionsRequest({ permissions: ["notifications"] });
    if (!granted) await saveSettings({ notifyOnTakeoverFailure: false });
    showStep(2);
  });

  $("allowCookies").addEventListener("click", async () => {
    const granted = await permissionsRequest({ permissions: ["cookies"] });
    if (granted) {
      await saveSettings({ sendCookies: true });
      $("cookieResult").textContent = T("fr.cookies_ok");
    } else {
      $("cookieResult").textContent = T("fr.cookies_denied");
    }
    $("allowCookies").classList.add("hidden");
    $("skipCookies").classList.add("hidden");
    $("toStep3").classList.remove("hidden");
  });
  $("skipCookies").addEventListener("click", () => showStep(3));
  $("toStep3").addEventListener("click", () => showStep(3));

  $("testConn").addEventListener("click", async () => {
    const out = $("connResult");
    out.textContent = T("fr.testing");
    try {
      await hello(4000);
      out.textContent = T("fr.conn_ok");
    } catch (e) {
      out.textContent =
        e instanceof NmRequestError && e.code === "app_unreachable"
          ? T("fr.app_unreachable")
          : T("fr.conn_fail").replace(
              "{error}",
              e instanceof Error ? e.message : String(e),
            );
    }
  });
  // G5: ask the app to rewrite its native-messaging manifests
  // (docs/05 §5 — the Repair button from the first-run checklist).
  $("repairBtn").addEventListener("click", async () => {
    const out = $("connResult");
    out.textContent = T("fr.repair");
    try {
      const r = await request<{ repaired?: number }>("repair", {}, 15000);
      out.textContent = T("fr.repair_done").replace(
        "{n}",
        String(r?.repaired ?? 0),
      );
    } catch (e) {
      out.textContent = T("fr.conn_fail").replace(
        "{error}",
        e instanceof Error ? e.message : String(e),
      );
    }
  });
  $("openApp").addEventListener("click", () => {
    void openApp().catch(() => undefined);
  });
  $("finishBtn").addEventListener("click", () => void finish());
}

void init();
