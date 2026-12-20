// Unit tests for the pure takeover/filter logic (node:test).
// Bundled by build.mjs into dist-test/filters.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  basename,
  classifyLink,
  decideTakeover,
  extOf,
  formatBytes,
  hostOf,
  isStreamUrl,
  isMagnetLink,
  mediaKindFromMime,
  type TakeoverCandidate,
} from "../src/shared/filters";
import { DEFAULT_SETTINGS, type ExtensionSettings } from "../src/shared/settings";

function settings(patch: Partial<ExtensionSettings> = {}): ExtensionSettings {
  return { ...DEFAULT_SETTINGS, ...patch };
}

const cand = (patch: Partial<TakeoverCandidate> = {}): TakeoverCandidate => ({
  url: "https://files.example.com/releases/app-1.2.zip",
  filename: "app-1.2.zip",
  mime: "application/zip",
  fileSize: 50_000_000,
  ...patch,
});

test("default verdict is takeover", () => {
  assert.equal(decideTakeover(cand(), settings(), false).action, "takeover");
});

test("master switch off skips", () => {
  const v = decideTakeover(cand(), settings({ takeoverEnabled: false }), false);
  assert.equal(v.action, "skip");
});

test("alt-click bypass skips", () => {
  const v = decideTakeover(cand(), settings(), true);
  assert.equal(v.action, "skip");
  if (v.action === "skip") assert.match(v.reason, /bypass/);
});

test("blob and data URLs are left to the browser", () => {
  assert.equal(
    decideTakeover(cand({ url: "blob:https://x/123" }), settings(), false).action,
    "skip",
  );
  assert.equal(
    decideTakeover(cand({ url: "data:text/plain;base64,SGVsbG8=" }), settings(), false).action,
    "skip",
  );
});

test("per-site bypass wins", () => {
  const s = settings({ siteOverrides: { "files.example.com": "bypass" } });
  assert.equal(decideTakeover(cand(), s, false).action, "skip");
});

test("denied extension skips (from filename or URL)", () => {
  const s = settings({ denyExtensions: ["zip"] });
  assert.equal(decideTakeover(cand(), s, false).action, "skip");
  assert.equal(
    decideTakeover(cand({ filename: "noext" }), s, false).action,
    "skip",
  );
});

test("minimum size skips small files only", () => {
  const s = settings({ minSizeBytes: 10_000_000 });
  assert.equal(decideTakeover(cand({ fileSize: 5 }), s, false).action, "skip");
  assert.equal(decideTakeover(cand({ fileSize: 0 }), s, false).action, "takeover");
  assert.equal(decideTakeover(cand({ fileSize: undefined }), s, false).action, "takeover");
});

test("hostOf / extOf / basename edge cases", () => {
  assert.equal(hostOf("https://Files.Example.COM/a/b.zip?x=1"), "files.example.com");
  assert.equal(hostOf("not a url"), "");
  assert.equal(extOf("https://x.example/a/File.ZIP?dl=1"), "zip");
  assert.equal(extOf("no-extension"), "");
  assert.equal(extOf(".hidden"), "");
  assert.equal(basename("C:\\Users\\x\\My File.zip"), "My File.zip");
  assert.equal(basename("/home/x/a%20b.zip"), "a b.zip");
});

test("classifyLink buckets", () => {
  assert.equal(classifyLink("https://x/v.mp4"), "video");
  assert.equal(classifyLink("https://x/a.mp3"), "audio");
  assert.equal(classifyLink("https://x/i.PNG"), "image");
  assert.equal(classifyLink("https://x/a.tar.gz"), "archive");
  assert.equal(classifyLink("https://x/doc.pdf"), "document");
  assert.equal(classifyLink("https://x/setup.exe"), "executable");
  assert.equal(classifyLink("https://x/page"), "other");
});

test("stream detection", () => {
  assert.equal(isStreamUrl("https://x/master.m3u8?token=1"), true);
  assert.equal(isStreamUrl("https://x/manifest.mpd"), true);
  assert.equal(isStreamUrl("https://x/video.mp4"), false);
  assert.equal(mediaKindFromMime("application/x-mpegurl", "https://x/a"), "stream");
  assert.equal(mediaKindFromMime("application/dash+xml", "https://x/a"), "stream");
  assert.equal(mediaKindFromMime("video/mp4; codecs=avc", "https://x/a"), "video");
  assert.equal(mediaKindFromMime("audio/mpeg", "https://x/a"), "audio");
  assert.equal(mediaKindFromMime("text/html", "https://x/a"), null);
  assert.equal(mediaKindFromMime(undefined, "https://x/a.m3u8"), "stream");
});

test("formatBytes", () => {
  assert.equal(formatBytes(undefined), "—");
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(2048), "2.0 KiB");
  assert.equal(formatBytes(5 * 1024 * 1024), "5.0 MiB");
});

test("magnet forwarding identifies bounded magnet links", () => {
  assert.equal(isMagnetLink("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"), true);
  assert.equal(isMagnetLink("https://example.test/a.torrent"), false);
  assert.equal(isMagnetLink(`magnet:?${"x".repeat(65536)}`), false);
});
