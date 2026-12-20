import { test } from "node:test";
import assert from "node:assert/strict";

let granted = false;
let cookieLookups = 0;
let requestHeaderSubscriptions = 0;
let responseSubscriptions: unknown[] = [];
(globalThis as any).browser = {
  runtime: {},
  permissions: { contains: (_: unknown, cb: (value: boolean) => void) => cb(granted) },
  cookies: { getAll: (_: unknown, cb: (value: unknown) => void) => { cookieLookups++; cb([{ name: "sid", value: "sensitive" }]); } },
  webRequest: {
    onResponseStarted: { addListener: (...args: unknown[]) => { responseSubscriptions.push(args); } },
    onBeforeSendRequest: { addListener: () => { requestHeaderSubscriptions++; } },
  },
  tabs: { onRemoved: { addListener: () => {} }, onUpdated: { addListener: () => {} } },
};
const { buildHeaders } = await import("../src/shared/headers");
const { DEFAULT_SETTINGS } = await import("../src/shared/settings");
const { wireMediaDetection } = await import("../src/background/media");

test("cookies require opt-in AND current browser permission, including revocation", async () => {
  const url = "https://example.invalid/download";
  const noCookies = { ...DEFAULT_SETTINGS, sendCookies: false, sendUserAgent: false };
  granted = true;
  assert.deepEqual(await buildHeaders(url, { settings: noCookies }), {});
  assert.equal(cookieLookups, 0);
  const optedIn = { ...noCookies, sendCookies: true };
  granted = false;
  assert.deepEqual(await buildHeaders(url, { settings: optedIn }), {});
  assert.equal(cookieLookups, 0);
  granted = true;
  assert.deepEqual(await buildHeaders(url, { settings: optedIn }), { Cookie: "sid=sensitive" });
  assert.equal(cookieLookups, 1);
  granted = false;
  assert.deepEqual(await buildHeaders(url, { settings: optedIn }), {});
  assert.equal(cookieLookups, 1);
});

test("media observation subscribes to responseHeaders only (C-05)", () => {
  wireMediaDetection();
  assert.equal(requestHeaderSubscriptions, 0);
  assert.equal(responseSubscriptions.length, 1);
  const [, filter, extra] = responseSubscriptions[0] as [unknown, unknown, unknown];
  assert.deepEqual(filter, { urls: ["<all_urls>"] });
  assert.deepEqual(extra, ["responseHeaders"]);
});
