// Security audit 2026-12-24 regression tests: findings 16-19 and
// extension lows (sender/schema helpers, registry bounds, cookies).
import { test } from "node:test";
import assert from "node:assert/strict";

let cookieLookups = 0;
(globalThis as any).browser = {
  runtime: { getURL: (p: string) => `moz-extension://x/${p}` },
  permissions: { contains: (_: unknown, cb: (v: boolean) => void) => cb(true) },
  cookies: {
    getAll: (_: unknown, cb: (v: unknown) => void) => {
      cookieLookups++;
      cb([{ name: "sid", value: "sensitive" }, { name: "bad;name", value: "x" }]);
    },
  },
  storage: { onChanged: { addListener: () => undefined } },
  tabs: { onRemoved: { addListener: () => undefined }, onUpdated: { addListener: () => undefined } },
  webRequest: { onResponseStarted: { addListener: () => undefined } },
  action: { setBadgeText: () => undefined },
};

const {
  isPrivateHost,
  isSendableManualUrl,
  isSendablePageUrl,
  sameSite,
  trimReferrer,
} = await import("../src/shared/urlSafety");
const { buildHeaders } = await import("../src/shared/headers");
const { DEFAULT_SETTINGS, normalizeSettings } = await import("../src/shared/settings");
const { registerMedia, mediaForTab, clearTab } = await import("../src/background/media");

test("private/LAN hosts are recognised incl. mapped and local names", () => {
  for (const h of [
    "localhost", "x.localhost", "nas.local", "router.home.arpa", "intranet",
    "127.0.0.1", "10.0.0.5", "172.16.1.1", "192.168.1.1", "169.254.1.1",
    "100.64.1.1", "0.0.0.0", "224.0.0.1", "::1", "fe80::1", "fd00::1",
    "::ffff:127.0.0.1",
  ]) assert.equal(isPrivateHost(h), true, h);
  for (const h of ["example.com", "8.8.8.8", "172.32.0.1", "192.0.3.1", "2606:4700:4700::1111"]) {
    assert.equal(isPrivateHost(h), false, h);
  }
});

test("page-derived sends: scheme allowlist + no cross-site LAN (19)", () => {
  const page = "https://news.example.com/story";
  assert.equal(isSendablePageUrl("https://cdn.example.com/f.zip", page), true);
  assert.equal(isSendablePageUrl("file:///etc/passwd", page), false);
  assert.equal(isSendablePageUrl("ftp://example.com/f", page), false);
  assert.equal(isSendablePageUrl("javascript:alert(1)", page), false);
  assert.equal(isSendablePageUrl("http://192.168.1.1/admin", page), false);
  assert.equal(isSendablePageUrl("http://127.0.0.1:8080/", page), false);
  assert.equal(isSendablePageUrl("https://user:pass@example.com/f", page), false);
  // User already browsing that LAN site: same-host target allowed.
  assert.equal(
    isSendablePageUrl("http://192.168.1.10:8096/video.mkv", "http://192.168.1.10:8096/web"),
    true,
  );
  // Explicit manual sends keep LAN + magnet, still no file/ftp.
  assert.equal(isSendableManualUrl("http://192.168.1.10/f.zip"), true);
  assert.equal(isSendableManualUrl("magnet:?xt=urn:btih:abc"), true);
  assert.equal(isSendableManualUrl("file:///etc/passwd"), false);
  assert.equal(isSendableManualUrl("ftp://example.com/f"), false);
});

test("same-site uses registrable domain, not shared public suffix", () => {
  assert.equal(sameSite("https://cdn.example.com/", "https://www.example.com/"), true);
  assert.equal(sameSite("https://evil.co.uk/", "https://victim.co.uk/"), false);
  assert.equal(sameSite("https://example.com.evil.com/", "https://example.com/"), false);
});

test("referrer trimmed: same-site path, cross-site origin, no tokens (17)", () => {
  assert.equal(
    trimReferrer("https://www.example.com/watch?v=secret#t", "https://cdn.example.com/f"),
    "https://www.example.com/watch",
  );
  assert.equal(
    trimReferrer("https://news.example.com/story?token=secret", "https://other.com/f"),
    "https://news.example.com/",
  );
  assert.equal(trimReferrer("file:///etc/passwd", "https://example.com/f"), undefined);
});

test("cookies only same-site with initiating page (17)", async () => {
  const s = { ...DEFAULT_SETTINGS, sendCookies: true, sendUserAgent: false };
  cookieLookups = 0;
  const cross = await buildHeaders("https://cdn.other.com/f.zip", {
    referer: "https://news.example.com/story?token=secret",
    initiator: "https://news.example.com/story",
    settings: s,
  });
  assert.equal(cross.Cookie, undefined);
  assert.equal(cross.Referer, "https://news.example.com/");
  assert.equal(cookieLookups, 0, "cross-site must not even look up cookies");
  const same = await buildHeaders("https://cdn.example.com/f.zip", {
    referer: "https://www.example.com/watch?v=secret",
    initiator: "https://www.example.com/watch",
    settings: s,
  });
  assert.equal(same.Cookie, "sid=sensitive"); // bad;name dropped
  assert.equal(same.Referer, "https://www.example.com/watch");
  assert.equal(cookieLookups, 1);
});

test("auto-probe is opt-in by default (16)", () => {
  assert.equal(DEFAULT_SETTINGS.autoProbeEnabled, false);
  assert.equal(normalizeSettings({}).autoProbeEnabled, false);
  assert.equal(normalizeSettings({ autoProbeEnabled: true }).autoProbeEnabled, true);
});

test("media registry validates and bounds entries (low)", () => {
  clearTab(7);
  registerMedia({ url: "file:///etc/passwd", kind: "file", pageUrl: "https://e.com/", tabId: 7 });
  registerMedia({ url: "http://192.168.1.1/v.mp4", kind: "video", pageUrl: "https://e.com/", tabId: 7 });
  registerMedia({ url: "https://e.com/v.mp4", kind: "video", pageUrl: "https://e.com/", tabId: 7 });
  assert.deepEqual(mediaForTab(7).map((m) => m.url), ["https://e.com/v.mp4"]);
  for (let i = 0; i < 300; i++) {
    registerMedia({ url: `https://e.com/${i}.mp4`, kind: "video", pageUrl: "https://e.com/", tabId: 7 });
  }
  assert.ok(mediaForTab(7).length <= 200, `bounded: ${mediaForTab(7).length}`);
  clearTab(7);
});
