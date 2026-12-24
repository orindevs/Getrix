// Options page: every ExtensionSettings field bound to a control.

import {
  api,
  permissionsContains,
  permissionsRemove,
  permissionsRequest,
} from "../shared/platform";
import { hello, openApp, NmRequestError } from "../shared/protocol";
import { ensureExtLanguage, extT } from "../shared/i18n";
import {
  DEFAULT_SETTINGS,
  loadSettings,
  onSettingsChanged,
  saveSettings,
  wireSettingsListener,
  type BadgeMode,
  type ExtensionSettings,
  type PillCorner,
  type SiteMode,
} from "../shared/settings";

const $ = (id: string) => document.getElementById(id)!;
const MB = 1024 * 1024;

function bindToggle(id: string, key: keyof ExtensionSettings): void {
  const el = $(id) as HTMLInputElement;
  el.addEventListener("change", () => {
    void saveSettings({ [key]: el.checked } as Partial<ExtensionSettings>);
  });
}

function applyLanguage(lang: string): void {
  document.documentElement.lang = lang === "zh-Hans" ? "zh-Hans" : lang;
  document.documentElement.dir = ["ar", "fa", "he"].includes(lang) ? "rtl" : "ltr";
  document.title = extT(lang, "opt.title");
  document.querySelectorAll<HTMLElement>("[data-i18n]").forEach((el) => {
    const key = el.getAttribute("data-i18n");
    if (key) el.textContent = extT(lang, key);
  });
}

function renderSites(s: ExtensionSettings): void {
  const list = $("siteList");
  list.innerHTML = "";
  const entries = Object.entries(s.siteOverrides).sort(([a], [b]) =>
    a.localeCompare(b),
  );
  if (entries.length === 0) {
    const p = document.createElement("p");
    p.className = "small muted";
    p.textContent = extT(s.language, "opt.site_none");
    list.appendChild(p);
    return;
  }
  for (const [host, mode] of entries) {
    const row = document.createElement("div");
    row.className = "site-row";
    const name = document.createElement("span");
    name.className = "mono grow";
    name.textContent = host;
    const sel = document.createElement("select");
    sel.setAttribute("aria-label", `Mode for ${host}`);
    for (const [value, label] of [
      ["bypass", "Keep in browser"],
      ["takeover", "Take over"],
    ] as Array<[SiteMode, string]>) {
      const opt = document.createElement("option");
      opt.value = value;
      opt.textContent = value === "bypass" ? extT(s.language, "opt.site_keep") : extT(s.language, "opt.site_take");
      opt.selected = value === mode;
      sel.appendChild(opt);
    }
    sel.addEventListener("change", () => {
      void saveSettings({
        siteOverrides: { ...s.siteOverrides, [host]: sel.value as SiteMode },
      });
    });
    const del = document.createElement("button");
    del.type = "button";
    del.className = "btn ghost";
    del.textContent = "Remove";
    del.addEventListener("click", () => {
      const next = { ...s.siteOverrides };
      delete next[host];
      void saveSettings({ siteOverrides: next });
    });
    row.append(name, sel, del);
    list.appendChild(row);
  }
}

function applyToControls(s: ExtensionSettings): void {
  ($("takeoverEnabled") as HTMLInputElement).checked = s.takeoverEnabled;
  ($("sendCookies") as HTMLInputElement).checked = s.sendCookies;
  ($("sendUserAgent") as HTMLInputElement).checked = s.sendUserAgent;
  ($("minSizeMb") as HTMLInputElement).value = String(
    Math.round(s.minSizeBytes / MB),
  );
  ($("denyExtensions") as HTMLInputElement).value = s.denyExtensions.join(", ");
  ($("pillEnabled") as HTMLInputElement).checked = s.pillEnabled;
  ($("pillCorner") as HTMLSelectElement).value = s.pillCorner;
  ($("pillMinDuration") as HTMLInputElement).value = String(
    s.pillMinDurationSec,
  );
  ($("mediaDetectEnabled") as HTMLInputElement).checked = s.mediaDetectEnabled;
  ($("autoProbeEnabled") as HTMLInputElement).checked = s.autoProbeEnabled;
  ($("badgeMode") as HTMLSelectElement).value = s.badgeMode;
  ($("notifyOnTakeoverFailure") as HTMLInputElement).checked =
    s.notifyOnTakeoverFailure;
  renderSites(s);
}

declare const __CHANNEL__: "store" | "direct" | undefined;

function renderAbout(lang: string): void {
  try {
    $("aboutVersion").textContent = api.runtime.getManifest().version;
  } catch {
    $("aboutVersion").textContent = "—";
  }
  const channel = typeof __CHANNEL__ !== "undefined" ? __CHANNEL__ : "direct";
  $("aboutChannel").textContent = extT(
    lang,
    channel === "store" ? "opt.ch_store" : "opt.ch_direct",
  );
}

async function init(): Promise<void> {
  wireSettingsListener();
  let current = await loadSettings();
  await ensureExtLanguage(current.language);
  applyLanguage(current.language ?? "en");
  renderAbout(current.language ?? "en");
  applyToControls(current);
  onSettingsChanged((s) => {
    current = s;
    void ensureExtLanguage(s.language).then(() => {
      applyLanguage(s.language ?? "en");
      renderAbout(s.language ?? "en");
    });
    renderAbout(s.language ?? "en");
    applyToControls(s);
  });

  bindToggle("takeoverEnabled", "takeoverEnabled");
  bindToggle("sendUserAgent", "sendUserAgent");
  bindToggle("pillEnabled", "pillEnabled");
  bindToggle("mediaDetectEnabled", "mediaDetectEnabled");
  bindToggle("autoProbeEnabled", "autoProbeEnabled");
  $("badgeMode").addEventListener("change", async () => {
    const v = ($("badgeMode") as HTMLSelectElement).value as BadgeMode;
    // alarms is optional: only active-count badge modes need it.
    if (v === "active" || v === "both") {
      await permissionsRequest({ permissions: ["alarms"] }).catch(() => false);
    }
    void saveSettings({ badgeMode: v });
  });
  // C-12: notifications is an optional permission — request it when
  // the toggle is enabled (user gesture), revert if declined, and
  // reflect the real grant state on open.
  const notifyToggle = $("notifyOnTakeoverFailure") as HTMLInputElement;
  notifyToggle.addEventListener("change", async () => {
    if (notifyToggle.checked) {
      const granted = await permissionsRequest({ permissions: ["notifications"] });
      if (!granted) {
        notifyToggle.checked = false;
        await saveSettings({ notifyOnTakeoverFailure: false });
        return;
      }
    }
    void saveSettings({ notifyOnTakeoverFailure: notifyToggle.checked });
  });
  permissionsContains({ permissions: ["notifications"] }).then((granted) => {
    if (!granted) notifyToggle.checked = false;
  });

  const cookiesToggle = $("sendCookies") as HTMLInputElement;
  cookiesToggle.addEventListener("change", async () => {
    if (cookiesToggle.checked) {
      const granted = await permissionsRequest({ permissions: ["cookies"] });
      if (!granted) {
        cookiesToggle.checked = false;
        return;
      }
    } else {
      // Turning cookies off revokes the optional permission too,
      // so the grant does not linger after the feature is off.
      await permissionsRemove({ permissions: ["cookies"] }).catch(() => false);
    }
    void saveSettings({ sendCookies: cookiesToggle.checked });
  });
  permissionsContains({ permissions: ["cookies"] }).then((granted) => {
    if (!granted && cookiesToggle.checked) cookiesToggle.checked = false;
  });

  ($("minSizeMb") as HTMLInputElement).addEventListener("change", (e) => {
    const mb = Number.parseInt((e.target as HTMLInputElement).value || "0", 10);
    void saveSettings({
      minSizeBytes: Number.isFinite(mb) && mb > 0 ? mb * MB : 0,
    });
  });
  ($("denyExtensions") as HTMLInputElement).addEventListener("change", (e) => {
    const raw = (e.target as HTMLInputElement).value;
    const list = raw
      .split(",")
      .map((x) => x.trim().replace(/^\./, "").toLowerCase().split(".").pop() ?? "")
      .filter((x) => x.length > 0);
    void saveSettings({ denyExtensions: [...new Set(list)] });
  });
  ($("pillCorner") as HTMLSelectElement).addEventListener("change", (e) => {
    void saveSettings({
      pillCorner: (e.target as HTMLSelectElement).value as PillCorner,
    });
  });
  ($("pillMinDuration") as HTMLInputElement).addEventListener(
    "change",
    (e) => {
      const sec = Number.parseInt(
        (e.target as HTMLInputElement).value || "0",
        10,
      );
      void saveSettings({
        pillMinDurationSec: Number.isFinite(sec) && sec > 0 ? sec : 0,
      });
    },
  );

  $("siteAdd").addEventListener("click", () => {
    const hostInput = $("siteHost") as HTMLInputElement;
    const rawHost = hostInput.value.trim().toLowerCase();
    let host = rawHost;
    try {
      host = new URL(rawHost.includes("://") ? rawHost : `https://${rawHost}`).hostname;
    } catch {
      host = rawHost.split("/")[0]!.split(":")[0]!;
    }
    if (!host) return;
    const mode = ($("siteMode") as HTMLSelectElement).value as SiteMode;
    hostInput.value = "";
    void saveSettings({
      siteOverrides: { ...current.siteOverrides, [host]: mode },
    }).then((next) => renderSites(next));
  });

  $("testBtn").addEventListener("click", async () => {
    const status = $("connStatus");
    status.textContent = extT(current.language, "opt.conn_testing");
    try {
      const ack = await hello(4000);
      status.textContent = extT(current.language, "opt.conn_ok")
        .replace("{protocol}", String(ack.protocol))
        .replace("{features}", ack.features.join(", "));
    } catch (e) {
      status.textContent =
        e instanceof NmRequestError && e.code === "app_unreachable"
          ? extT(current.language, "opt.conn_unreachable")
          : extT(current.language, "opt.conn_fail").replace("{error}", e instanceof Error ? e.message : String(e));
    }
  });
  $("openAppBtn").addEventListener("click", () => {
    void openApp().catch(() => undefined);
  });
  $("resetBtn").addEventListener("click", async () => {
    const next = await saveSettings({
      ...DEFAULT_SETTINGS,
      onboarded: current.onboarded,
      language: current.language,
    });
    applyToControls(next);
    $("savedNote").textContent = extT(current.language, "opt.reset_ok");
  });
}

void init();
