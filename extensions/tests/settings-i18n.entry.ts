// Settings validation (C-18) + lazy i18n (C-15) tests.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";

(globalThis as any).browser = {
  runtime: { getURL: (p: string) => `moz-extension://x/${p}` },
  storage: {
    local: { get: (_k: string, cb: (r: unknown) => void) => cb({}), set: (_o: unknown, cb: () => void) => cb() },
    onChanged: { addListener: () => undefined },
  },
};

const { normalizeSettings, DEFAULT_SETTINGS } = await import("../src/shared/settings");
const { extT, normalizeExtLang, registerExtDict, EXT_LANGUAGES } = await import("../src/shared/i18n");

test("normalizeSettings coerces corrupt stored values (C-18)", () => {
  const s = normalizeSettings({
    siteOverrides: null,
    denyExtensions: "zip",
    pillOffHosts: "example.com",
    takeoverEnabled: "yes",
    minSizeBytes: -5,
    pillCorner: "middle",
    badgeMode: "loud",
    language: 42,
  });
  assert.deepEqual(s.siteOverrides, {});
  assert.deepEqual(s.denyExtensions, []);
  assert.deepEqual(s.pillOffHosts, []);
  assert.equal(s.takeoverEnabled, DEFAULT_SETTINGS.takeoverEnabled);
  assert.equal(s.minSizeBytes, 0);
  assert.equal(s.pillCorner, "top-right");
  assert.equal(s.language, "en");
});

test("normalizeSettings keeps valid values, normalizes lists", () => {
  const s = normalizeSettings({
    denyExtensions: [".ZIP", "tar.gz", 7],
    siteOverrides: { "EXAMPLE.com": "bypass", "x.example.com": "bogus" },
    badgeMode: undefined,
    mediaBadgeEnabled: false,
  });
  assert.deepEqual(s.denyExtensions, ["zip", "gz"]);
  assert.deepEqual(s.siteOverrides, { "example.com": "bypass" });
  assert.equal(s.badgeMode, "off");
});

test("i18n: English bundled, other languages lazy with fallback (C-15)", () => {
  assert.equal(normalizeExtLang("zh-CN"), "zh-Hans");
  assert.equal(normalizeExtLang("xx"), "en");
  assert.ok(extT("en", "menu.link").length > 0);
  // Not loaded yet: falls back to English, never the raw key.
  assert.equal(extT("de", "menu.link"), extT("en", "menu.link"));
  registerExtDict("de", { "menu.link": "Link herunterladen" });
  assert.equal(extT("de", "menu.link"), "Link herunterladen");
  assert.equal(extT("de", "no.such.key"), "no.such.key");
});

test("locale files: 25 languages, exact key parity (C-15)", () => {
  const files = readdirSync("src/shared/locales").filter((f) => f.endsWith(".json")).sort();
  assert.equal(files.length, 25);
  assert.deepEqual(
    files.map((f) => f.replace(".json", "")).sort(),
    EXT_LANGUAGES.map((l) => l.code).sort(),
  );
  const en = JSON.parse(readFileSync("src/shared/locales/en.json", "utf8"));
  const enKeys = Object.keys(en).sort();
  assert.equal(enKeys.length, 185);
  for (const f of files) {
    const dict = JSON.parse(readFileSync(`src/shared/locales/${f}`, "utf8"));
    assert.deepEqual(Object.keys(dict).sort(), enKeys, f);
  }
});
