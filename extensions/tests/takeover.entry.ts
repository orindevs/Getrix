// Takeover tests (C-08/C-28): finalUrl wins, junk filename never
// sent, determined filename kept, pause/cancel ordering.
import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = { v: number; id: string; type: string; payload: any };
let messageListener: ((m: Msg) => void) | null = null;
const sent: Msg[] = [];
const calls: string[] = [];
let nmFail = false;
let searchDanger: string | undefined = "safe";
const stored: Record<string, unknown> = {};

(globalThis as any).browser = {
  runtime: {
    lastError: undefined,
    getURL: (p: string) => `moz-extension://x/${p}`,
    connectNative: () => ({
      postMessage: (m: Msg) => {
        sent.push(m);
        queueMicrotask(() =>
          messageListener?.(
            nmFail
              ? { v: 1, id: m.id, type: "error", payload: { code: "app_error", message: "nope", retryable: true } }
              : {
                  v: 1, id: m.id, type: "add_download_result",
                  payload: { id: "row1", url: m.payload.url, state: "queued" },
                },
          ),
        );
      },
      disconnect: () => undefined,
      onMessage: { addListener: (f: (m: Msg) => void) => (messageListener = f) },
      onDisconnect: { addListener: () => undefined },
    }),
  },
  storage: {
    local: {
      get: (key: string, cb: (r: unknown) => void) => cb({ [key]: stored[key] }),
      set: (obj: Record<string, unknown>, cb: () => void) => { Object.assign(stored, obj); cb(); },
    },
    session: {
      get: (key: string, cb: (r: unknown) => void) => cb({ [key]: stored[key] }),
      set: (obj: Record<string, unknown>, cb: () => void) => { Object.assign(stored, obj); cb(); },
    },
    onChanged: { addListener: () => undefined },
  },
  downloads: {
    pause: (id: number, cb: () => void) => { calls.push(`pause:${id}`); cb(); },
    resume: (id: number, cb: () => void) => { calls.push(`resume:${id}`); cb(); },
    cancel: (id: number, cb: () => void) => { calls.push(`cancel:${id}`); cb(); },
    erase: (_q: unknown, cb: () => void) => { calls.push("erase"); cb(); },
    search: (_q: unknown, cb: (r: unknown) => void) => cb([{ id: 1, state: "in_progress", danger: searchDanger }]),
    removeFile: (_id: number, cb: () => void) => cb(),
  },
  permissions: { contains: (_p: unknown, cb: (v: boolean) => void) => cb(false) },
  cookies: { getAll: (_q: unknown, cb: (v: unknown) => void) => cb([]) },
  notifications: { create: () => undefined },
};

const { dangerVerdict, handleDeterminingFilename, handleDownloadCreated, takeoverTarget, waitForDangerVerdict } =
  await import("../src/background/takeover");

test("takeoverTarget: finalUrl wins, unknown filename omitted", () => {
  assert.deepEqual(
    takeoverTarget({ id: 1, url: "https://e.example.com/download?file=a.zip", finalUrl: "https://cdn.example.com/signed", filename: "" }),
    { url: "https://cdn.example.com/signed" },
  );
  assert.deepEqual(
    takeoverTarget({ id: 1, url: "https://e.example.com/a.zip", filename: "/home/u/Downloads/a.zip" }),
    { url: "https://e.example.com/a.zip", filename: "a.zip" },
  );
});

test("handoff sends finalUrl and no junk filename; pause before send, cancel after", async () => {
  sent.length = 0; calls.length = 0;
  await handleDownloadCreated({
    id: 7,
    url: "https://e.example.com/download?file=a.zip",
    finalUrl: "https://cdn.example.com/signed-token",
    filename: "",
    referrer: "https://e.example.com/page",
  });
  assert.equal(sent.length, 1);
  assert.equal(sent[0]!.type, "add_download");
  assert.equal(sent[0]!.payload.url, "https://cdn.example.com/signed-token");
  assert.equal("filename" in sent[0]!.payload, false);
  assert.deepEqual(calls, ["pause:7", "cancel:7", "erase"]);
});

test("determined filename is forwarded", async () => {
  sent.length = 0;
  await handleDownloadCreated({
    id: 8, url: "https://e.example.com/a.zip", filename: "C:\\Users\\u\\a.zip",
  });
  assert.equal(sent[0]!.payload.filename, "a.zip");
});

// Brave duplicate-Save-dialog regression: Brave defaults "Ask where
// to save each file" ON, so filename determination opens the native
// Save dialog unless suggest() is held until the takeover verdict.
test("filename hold: taken download never suggests (no Save dialog)", async () => {
  sent.length = 0; calls.length = 0;
  let suggests = 0;
  const item = { id: 21, url: "https://e.example.com/7z2606.exe", filename: "C:\\Users\\u\\Downloads\\7z2606.exe" };
  const done = handleDownloadCreated(item);
  // Determining fires while the verdict is still pending.
  assert.equal(handleDeterminingFilename(item, () => suggests++), true);
  assert.equal(suggests, 0);
  await done;
  assert.deepEqual(calls, ["pause:21", "cancel:21", "erase"]);
  assert.equal(suggests, 0, "suggest after cancel would open Brave's Save dialog");
  // Late determining (after verdict) must not suggest either.
  assert.equal(handleDeterminingFilename(item, () => suggests++), true);
  assert.equal(suggests, 0);
});

test("filename hold: skipped download releases suggest exactly once", async () => {
  let suggests = 0;
  const item = { id: 22, url: "blob:https://e.example.com/abc", filename: "" };
  assert.equal(handleDeterminingFilename(item, () => suggests++), true);
  await handleDownloadCreated(item);
  assert.equal(suggests, 1);
});

test("filename hold: app failure releases suggest and resumes", async () => {
  calls.length = 0;
  let suggests = 0;
  const item = { id: 23, url: "https://e.example.com/a.zip", filename: "C:\\Users\\u\\a.zip" };
  assert.equal(handleDeterminingFilename(item, () => suggests++), true);
  nmFail = true;
  try {
    await handleDownloadCreated(item);
  } finally {
    nmFail = false;
  }
  assert.equal(suggests, 1, "browser keeps the download: it must prompt/save normally");
  assert.deepEqual(calls, ["pause:23", "resume:23"]);
});

test("danger verdict: dangerous downloads stay with the browser (18)", async () => {
  sent.length = 0; calls.length = 0;
  let suggests = 0;
  const item = { id: 31, url: "https://e.example.com/evil.exe", filename: "evil.exe", danger: "content" };
  assert.equal(handleDeterminingFilename(item, () => suggests++), true);
  await handleDownloadCreated(item);
  assert.equal(sent.length, 0, "never handed to the app");
  assert.deepEqual(calls, [], "never paused/cancelled/erased");
  assert.equal(suggests, 1, "browser filename/danger flow proceeds");
});

test("danger verdict wait: polls until safe/dangerous, bounded unknown", async () => {
  assert.equal(dangerVerdict("uncommon"), "dangerous");
  assert.equal(dangerVerdict("safe"), "safe");
  assert.equal(dangerVerdict(undefined), "unknown");
  let n = 0;
  const v = await waitForDangerVerdict(1, undefined, {
    search: async () => [{ id: 1, danger: ++n < 2 ? undefined : "url" }],
    sleep: async () => undefined,
    waitMs: 1000,
  });
  assert.equal(v, "dangerous");
  const unknown = await waitForDangerVerdict(1, undefined, {
    search: async () => [{ id: 1, state: "in_progress" }],
    sleep: async () => undefined,
    waitMs: 1,
  });
  assert.equal(unknown, "unknown");
});

test("redirect to LAN from a public page is not taken over (19)", async () => {
  sent.length = 0; calls.length = 0;
  await handleDownloadCreated({
    id: 32,
    url: "https://e.example.com/get",
    finalUrl: "http://192.168.1.1/admin.bin",
    filename: "admin.bin",
    referrer: "https://e.example.com/page",
    danger: "safe",
  });
  assert.equal(sent.length, 0);
  assert.deepEqual(calls, []);
});
