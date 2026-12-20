// Background wiring test (C-02): listeners must be registered
// synchronously at module evaluation, even while settings storage
// has not resolved yet (cold MV3 service worker wake).
import { test } from "node:test";
import assert from "node:assert/strict";

const registered: string[] = [];
const ev = (name: string) => ({
  addListener: () => registered.push(name),
});

(globalThis as any).browser = {
  runtime: {
    lastError: undefined,
    getURL: (p: string) => `moz-extension://x/${p}`,
    onMessage: ev("runtime.onMessage"),
    onStartup: ev("runtime.onStartup"),
    onInstalled: ev("runtime.onInstalled"),
    connectNative: () => { throw new Error("no host in test"); },
  },
  storage: {
    local: {
      // Never resolves: registration must not wait for settings.
      get: () => new Promise(() => undefined),
      set: (_o: unknown, cb: () => void) => cb(),
    },
    session: {
      get: (_k: string, cb: (r: unknown) => void) => cb({}),
      set: (_o: unknown, cb: () => void) => cb(),
    },
    onChanged: ev("storage.onChanged"),
  },
  downloads: {
    onCreated: ev("downloads.onCreated"),
    // Filename hold: without this, Brave (ask-where on by default)
    // opens its Save dialog before takeover can cancel.
    onDeterminingFilename: ev("downloads.onDeterminingFilename"),
  },
  webRequest: { onResponseStarted: ev("webRequest.onResponseStarted") },
  tabs: { onRemoved: ev("tabs.onRemoved"), onUpdated: ev("tabs.onUpdated") },
  contextMenus: {
    onClicked: ev("contextMenus.onClicked"),
    onShown: ev("contextMenus.onShown"),
  },
  alarms: { onAlarm: ev("alarms.onAlarm"), clear: () => undefined, create: () => undefined },
  commands: { onCommand: ev("commands.onCommand") },
  action: {
    setBadgeText: () => undefined,
    setBadgeBackgroundColor: () => undefined,
  },
};

await import("../src/background/index");

test("all background listeners registered synchronously (C-02)", () => {
  for (const name of [
    "downloads.onCreated",
    "downloads.onDeterminingFilename",
    "runtime.onMessage",
    "runtime.onStartup",
    "runtime.onInstalled",
    "webRequest.onResponseStarted",
    "contextMenus.onClicked",
    "alarms.onAlarm",
    "commands.onCommand",
    "storage.onChanged",
    "tabs.onRemoved",
    "tabs.onUpdated",
  ]) {
    assert.ok(registered.includes(name), `missing ${name}: got ${registered.join(",")}`);
  }
});
