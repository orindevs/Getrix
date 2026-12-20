// Unit tests for the probe → format-menu rows (node:test).
// Bundled by build.mjs into dist-test/probeMenu.test.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";
import { buildMenuRows, type ProbeInfo } from "../src/shared/probeMenu";
import { formatBytes } from "../src/shared/filters";

test("no probe falls back to the fixed preset list", () => {
  const rows = buildMenuRows(null);
  assert.deepEqual(
    rows.map((r) => r.preset),
    ["best", "1080p", "720p", "audio", "more"],
  );
  assert.equal(rows.at(-1)?.hint, undefined, "no format count without a probe");
});

test("rich probe yields sized rows and a format count", () => {
  const probe: ProbeInfo = {
    title: "Big Buck Bunny",
    extractor: "youtube",
    formats: [
      { format_id: "313", height: 2160, vcodec: "vp9", acodec: "none", filesize: 400_000_000 },
      { format_id: "137", height: 1080, vcodec: "avc1", acodec: "none", filesize: 82_400_000 },
      { format_id: "136", height: 720, vcodec: "avc1", acodec: "none", filesize: 41_200_000 },
      { format_id: "140", height: 0, vcodec: "none", acodec: "mp4a", abr: 128, filesize: 4_800_000 },
      { format_id: "251", height: 0, vcodec: "none", acodec: "opus", abr: 160, filesize: 5_100_000 },
    ],
  };
  const rows = buildMenuRows(probe);
  const byPreset = Object.fromEntries(rows.map((r) => [r.preset, r]));
  assert.equal(rows[0]?.preset, "best");
  assert.equal(rows[0]?.hint, formatBytes(400_000_000), "best hint = largest filesize");
  assert.equal(byPreset["1080p"]?.label, "1080p");
  assert.equal(byPreset["1080p"]?.hint, formatBytes(82_400_000));
  assert.equal(byPreset["720p"]?.label, "720p");
  assert.equal(byPreset["audio"]?.hint, "160 kbps", "best audio bitrate");
  assert.equal(byPreset["more"]?.hint, "5", "format count");
});

test("sub-1080 source labels the real height on the 720p row", () => {
  const probe: ProbeInfo = {
    formats: [
      { format_id: "a", height: 900, vcodec: "avc1", acodec: "none", filesize: 10 },
      { format_id: "b", height: 0, vcodec: "none", acodec: "aac", filesize: 5 },
    ],
  };
  const rows = buildMenuRows(probe);
  const presets = rows.map((r) => r.preset);
  assert.ok(!presets.includes("1080p"), "no 1080p row when nothing ≥1080p");
  const mid = rows.find((r) => r.preset === "720p");
  assert.equal(mid?.label, "720p", "min(900,720) → 720p");
});

test("odd-height source is labelled with its real height", () => {
  const probe: ProbeInfo = {
    formats: [{ format_id: "a", height: 540, vcodec: "avc1", acodec: "none" }],
  };
  const rows = buildMenuRows(probe);
  const mid = rows.find((r) => r.preset === "720p");
  assert.equal(mid?.label, "540p");
});

test("audio-only probe keeps audio row but skips video rows", () => {
  const probe: ProbeInfo = {
    formats: [
      { format_id: "m4a", height: 0, vcodec: "none", acodec: "mp4a", abr: 96, filesize: 1_000_000 },
    ],
  };
  const rows = buildMenuRows(probe);
  const presets = rows.map((r) => r.preset);
  assert.ok(!presets.includes("1080p"));
  assert.ok(!presets.includes("720p"));
  assert.ok(presets.includes("audio"));
  assert.equal(rows.find((r) => r.preset === "audio")?.hint, "96 kbps");
});

import { probeErrorView, sanitizeProbeMessage } from "../src/shared/probeMenu";

test("probe errors never duplicate the headline (screenshot regression)", () => {
  for (const code of [undefined, "generic", "forbidden", "login_required",
    "no_js_runtime", "components_missing", "app_unreachable", "timeout",
    "extractor_broken", "geo_blocked", "rate_limited", "unsupported"]) {
    const v = probeErrorView(code, "Couldn't fetch formats");
    assert.ok(v.title !== v.detail, code);
    assert.ok(v.detail.length > 10, code);
  }
});

test("bot-check maps to sign-in guidance with retry + open-app", () => {
  const v = probeErrorView("login_required", "Sign in to confirm you're not a bot");
  assert.match(v.title, /Sign-in/);
  assert.match(v.detail, /Sign in to YouTube/);
  assert.equal(v.retryable, true);
  assert.equal(v.openApp, true);
});

test("forbidden (allowlist rejection) is explained, not generic", () => {
  const v = probeErrorView("forbidden", "field not available: media_probe.headers");
  assert.match(v.detail, /rejected/);
});

test("sanitize strips URLs and caps length", () => {
  const out = sanitizeProbeMessage("see https://x.example/a?token=secret " + "y".repeat(300));
  assert.ok(!out.includes("http"));
  assert.ok(out.length <= 160);
});
