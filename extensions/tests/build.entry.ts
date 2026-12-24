// Build/manifest tests (C-03/C-04/C-07/C-20/C-24/C-28).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

// @ts-ignore - build.mjs has no type declarations
import { manifestForTarget, parseArgs, validateManifest, zipDir, TARGETS } from "../build.mjs";

const sources = {
  chrome: JSON.parse(readFileSync("chrome/manifest.json", "utf8")),
  firefox: JSON.parse(readFileSync("firefox/manifest.json", "utf8")),
};
const pkg = JSON.parse(readFileSync("package.json", "utf8"));

test("parseArgs: strict, unknown args and channels throw (C-20)", () => {
  assert.deepEqual(parseArgs(["brave"]).targets, ["brave"]);
  assert.equal(parseArgs([]).targets.length, TARGETS.length);
  assert.equal(parseArgs(["store"]).channel, "store");
  assert.throws(() => parseArgs(["netscape"]), /unknown argument/);
  assert.throws(() => parseArgs(["--channel=foo"]), /unknown channel/);
  assert.throws(() => parseArgs(["test", "chrome"]), /test mode/);
});

test("per-browser manifests: sidePanel vs sidebar_action (C-03/C-07)", () => {
  for (const t of ["chrome", "brave", "edge", "vivaldi", "chromium"]) {
    const m = manifestForTarget(t, "direct", sources);
    assert.ok(m.side_panel, t);
    assert.ok(m.permissions.includes("sidePanel"), t);
    assert.equal(m.sidebar_action, undefined, t);
    assert.equal(m.minimum_chrome_version, "114", t);
    validateManifest(t, "direct", m, pkg.version);
  }
  const opera = manifestForTarget("opera", "direct", sources);
  assert.equal(opera.side_panel, undefined);
  assert.equal(opera.permissions.includes("sidePanel"), false);
  assert.equal(opera.sidebar_action.default_panel, "popup/sidepanel.html");
  validateManifest("opera", "direct", opera, pkg.version);

  const ff = manifestForTarget("firefox", "direct", sources);
  assert.ok(ff.permissions.includes("scripting"), "firefox scripting (C-04)");
  assert.ok(ff.sidebar_action);
  assert.equal(ff.side_panel, undefined);
  validateManifest("firefox", "direct", ff, pkg.version);
});

test("manifest minimality + store key stripping (C-06/C-24)", () => {
  for (const t of TARGETS) {
    const m = manifestForTarget(t, "direct", sources);
    assert.equal(m.permissions.includes("activeTab"), false, t);
    const store = manifestForTarget(t, "store", sources);
    assert.equal(store.key, undefined, `${t} store key`);
    assert.ok(store.content_scripts[0].exclude_matches.length > 0, t);
    validateManifest(t, "store", store, pkg.version);
  }
});

test("validateManifest catches missing sidePanel permission (mutation check)", () => {
  const m = manifestForTarget("chrome", "direct", sources);
  m.permissions = m.permissions.filter((p: string) => p !== "sidePanel");
  assert.throws(() => validateManifest("chrome", "direct", m, pkg.version), /sidePanel/);
});

test("zipDir is deterministic and sorted (C-20)", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "getrix-zip-"));
  mkdirSync(path.join(dir, "sub"), { recursive: true });
  writeFileSync(path.join(dir, "b.txt"), "b");
  writeFileSync(path.join(dir, "a.txt"), "a");
  writeFileSync(path.join(dir, "sub/c.txt"), "c");
  const out = mkdtempSync(path.join(tmpdir(), "getrix-zip-out-"));
  const z1 = path.join(out, "one.zip");
  const z2 = path.join(out, "two.zip");
  const files = zipDir(dir, z1);
  zipDir(dir, z2);
  assert.deepEqual(files, ["a.txt", "b.txt", "sub/c.txt"]);
  assert.equal(readFileSync(z1, "latin1"), readFileSync(z2, "latin1"));
});

test("validateManifest rejects fingerprinting/external surfaces (audit low)", () => {
  const war = manifestForTarget("chrome", "direct", sources);
  war.web_accessible_resources = [{ resources: ["locales/*.json"], matches: ["*://*/*"] }];
  assert.throws(() => validateManifest("chrome", "direct", war, pkg.version), /web_accessible/);
  const ext = manifestForTarget("chrome", "direct", sources);
  ext.externally_connectable = { matches: ["*://*/*"] };
  assert.throws(() => validateManifest("chrome", "direct", ext, pkg.version), /externally_connectable/);
  for (const t of TARGETS) {
    const m = manifestForTarget(t, "direct", sources);
    assert.equal(m.web_accessible_resources, undefined, t);
    assert.equal(m.permissions.includes("alarms"), false, `${t}: alarms optional`);
    assert.ok(m.optional_permissions.includes("alarms"), t);
    assert.ok(m.optional_permissions.includes("cookies"), t);
  }
});
