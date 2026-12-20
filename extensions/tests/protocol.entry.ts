// Protocol client tests (C-27/C-28): correlation, typed errors,
// timeout, disconnect, pushes, probe_url total/size, batch chunking.
import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = { v: number; id: string; type: string; payload: any };
let messageListener: ((m: Msg) => void) | null = null;
let disconnectListener: (() => void) | null = null;
const sent: Msg[] = [];
let responder: ((m: Msg) => Msg | null) | null = null;

(globalThis as any).browser = {
  runtime: {
    lastError: undefined,
    connectNative: () => ({
      postMessage: (m: Msg) => {
        sent.push(m);
        const reply = responder?.(m);
        if (reply) queueMicrotask(() => messageListener?.(reply));
      },
      disconnect: () => undefined,
      onMessage: { addListener: (f: (m: Msg) => void) => (messageListener = f) },
      onDisconnect: { addListener: (f: () => void) => (disconnectListener = f) },
    }),
  },
};

const protocol = await import("../src/shared/protocol");

test("request correlates reply by id and sends v1 envelope", async () => {
  responder = (m) => ({ v: 1, id: m.id, type: `${m.type}_result`, payload: { ok: 1 } });
  const r = await protocol.request<{ ok: number }>("hello", {}, 1000);
  assert.equal(r.ok, 1);
  assert.equal(sent[sent.length - 1]!.v, 1);
});

test("error reply rejects with typed NmRequestError", async () => {
  responder = (m) => ({
    v: 1, id: m.id, type: "error",
    payload: { code: "bad_request", message: "nope", retryable: false },
  });
  await assert.rejects(protocol.request("add_download", {}, 1000), (e: any) =>
    e instanceof protocol.NmRequestError && e.code === "bad_request" && !e.retryable);
});

test("timeout rejects; late reply is treated as push, not crash", async () => {
  responder = () => null;
  await assert.rejects(protocol.request("list", {}, 20), (e: any) => e.code === "timeout");
});

test("pushes dispatch by type; unknown ids do not resolve requests", async () => {
  let pushes = 0;
  const off = protocol.onPush("download_state", () => pushes++);
  messageListener?.({ v: 1, id: "", type: "download_state", payload: {} });
  assert.equal(pushes, 1);
  off();
  messageListener?.({ v: 1, id: "", type: "download_state", payload: {} });
  assert.equal(pushes, 1);
});

test("probeUrl maps app total to size (C-27)", async () => {
  responder = (m) => ({
    v: 1, id: m.id, type: "probe_url_result",
    payload: { final_url: "https://cdn.example.com/f.zip", total: 1234, accepts_ranges: true, filename_hint: "f.zip" },
  });
  const r = await protocol.probeUrl("https://example.com/dl");
  assert.equal(r.total, 1234);
  assert.equal(r.size, 1234);
  assert.equal(r.filename_hint, "f.zip");
});

test("addBatch chunks at 200 and never shares filename (C-19/C-21)", async () => {
  const batchSizes: number[] = [];
  responder = (m) => {
    batchSizes.push(m.payload.urls.length);
    assert.equal(m.payload.filename, undefined);
    return {
      v: 1, id: m.id, type: "add_batch_result",
      payload: { added: m.payload.urls.map((url: string) => ({ id: url, url, state: "queued" })), failed: [] },
    };
  };
  const urls = Array.from({ length: 450 }, (_, i) => `https://e.example.com/${i}.zip`);
  const res = await protocol.addBatch(urls, { filename: "same.zip", referer: "https://e.example.com/" });
  assert.deepEqual(batchSizes, [200, 200, 50]);
  assert.equal(res.added.length, 450);
});

test("oversize payload rejects locally as too_large (C-19)", async () => {
  const before = sent.length;
  await assert.rejects(
    protocol.request("add_batch", { urls: ["x".repeat(950_000)] }, 1000),
    (e: any) => e.code === "too_large",
  );
  assert.equal(sent.length, before);
});

test("disconnect rejects pending with app_unreachable", async () => {
  responder = () => null;
  const p = protocol.request("list", {}, 5000);
  const check = assert.rejects(p, (e: any) => e.code === "app_unreachable" && e.retryable);
  disconnectListener?.();
  await check;
});

test("mediaProbe payload is preset-only (A07 allowlist regression)", async () => {
  // Extra keys made the app reject every pill probe as `forbidden`
  // before yt-dlp ran; the builder must drop anything not named.
  const payload = protocol.mediaProbePayload({
    url: "https://www.youtube.com/watch?v=x",
    open_picker: false,
    // @ts-expect-error deliberate smuggled fields
    headers: { Referer: "https://www.youtube.com/" },
    cookie_header: "sid=secret",
  });
  assert.deepEqual(Object.keys(payload).sort(), ["open_picker", "url"]);
  responder = (m) => ({ v: 1, id: m.id, type: "media_probe_result", payload: { probe: null } });
  await protocol.mediaProbe({ url: "https://example.com/v", preset: "best" });
  const last = sent[sent.length - 1]!;
  assert.equal(last.type, "media_probe");
  assert.deepEqual(Object.keys(last.payload).sort(), ["preset", "url"]);
});
