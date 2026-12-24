// Builds per-browser MV3 extension trees + zips from src/ (C-07/C-20).
// Usage:
//   node build.mjs                      all targets, direct, packed
//   node build.mjs chrome|brave|edge|opera|vivaldi|firefox|chromium [...]
//                                       only those targets, packed
//   node build.mjs store                all targets, store channel, packed
//   node build.mjs --channel=store chrome
//   node build.mjs pack                 all targets, direct, packed
//   node build.mjs test                 bundle unit tests (dist-test/)
// Unknown arguments are a hard error (exit 2) — never a silent
// fall-through to building everything.
//
// Per-browser manifests (C-07): chrome/brave/edge/vivaldi/chromium
// get side_panel + the sidePanel permission; opera has no
// chrome.sidePanel, so it gets sidebar_action instead and neither
// side_panel nor the sidePanel permission; firefox gets its own
// MV3 manifest (sidebar_action, scripting). JS bundles are shared
// per channel (runtime feature-detection handles the rest),
// minified, with i18n dictionaries shipped once as locales/*.json
// and loaded lazily (C-15) instead of inlined into every entry.
//
// Store channel: YouTube/front-end hosts are removed from the
// bundled allowlist and excluded from content-script matches, and
// the pinned manifest `key` is stripped (stores assign their own
// extension ID, C-06).

import * as esbuild from "esbuild";
import {
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { deflateRawSync } from "node:zlib";

const root = path.dirname(fileURLToPath(import.meta.url));

export const TARGETS = [
  "chrome",
  "brave",
  "edge",
  "opera",
  "vivaldi",
  "firefox",
  "chromium",
];
const SIDEPANEL_TARGETS = new Set(["chrome", "brave", "edge", "vivaldi", "chromium"]);

const YOUTUBE_HOSTS = ["youtube.com", "youtu.be", "youtube-nocookie.com"];
const YOUTUBE_MATCHES = [
  "*://*.youtube.com/*",
  "*://youtube.com/*",
  "*://youtu.be/*",
  "*://*.youtube-nocookie.com/*",
];
const FRONTEND_HOSTS = ["yewtu.be", "piped.video", "kavin.rocks"];
const FRONTEND_MATCHES = [
  "*://*.yewtu.be/*",
  "*://yewtu.be/*",
  "*://*.piped.video/*",
  "*://piped.video/*",
  "*://*.kavin.rocks/*",
  "*://kavin.rocks/*",
];
const FRONTEND_SUBSTRINGS = ["invidious", "piped"];

function isStoreExcludedHost(host) {
  if (YOUTUBE_HOSTS.some((y) => host === y || host.endsWith(`.${y}`))) return true;
  if (FRONTEND_HOSTS.some((y) => host === y || host.endsWith(`.${y}`))) return true;
  return FRONTEND_SUBSTRINGS.some((s) => host.includes(s));
}

const ENTRIES = [
  ["src/background/index.ts", "background/index.js"],
  ["src/content/pill.ts", "content/pill.js"],
  ["src/popup/popup.ts", "popup/popup.js"],
  ["src/options/options.ts", "options/options.js"],
  ["src/picker/picker.ts", "picker/picker.js"],
  ["src/first-run/first-run.ts", "first-run/first-run.js"],
];

/** Bundle-size budgets (C-15): fail the build rather than regress. */
export const BUNDLE_BUDGETS = {
  "content/pill.js": 80_000,
  "background/index.js": 120_000,
};
const DEFAULT_BUNDLE_BUDGET = 160_000;

const PAGES = [
  "src/popup/index.html",
  "src/popup/sidepanel.html",
  "src/options/index.html",
  "src/picker/index.html",
  "src/first-run/index.html",
];

/** Strict argument parsing (C-20). Throws on anything unknown. */
export function parseArgs(args) {
  let channel = "direct";
  let test = false;
  const targets = [];
  for (const arg of args) {
    if (arg === "test") test = true;
    else if (arg === "pack") {
      /* explicit pack; packing is the default for builds */
    } else if (arg === "store") channel = "store";
    else if (arg.startsWith("--channel=")) {
      const v = arg.slice("--channel=".length);
      if (v !== "direct" && v !== "store") {
        throw new Error(`unknown channel "${v}" (expected direct|store)`);
      }
      channel = v;
    } else if (TARGETS.includes(arg)) {
      if (!targets.includes(arg)) targets.push(arg);
    } else {
      throw new Error(
        `unknown argument "${arg}" (targets: ${TARGETS.join(" ")}; or store|pack|test|--channel=direct|store)`,
      );
    }
  }
  if (test && (targets.length || channel !== "direct")) {
    throw new Error("test mode takes no target/channel arguments");
  }
  return { test, channel, targets: targets.length ? targets : [...TARGETS] };
}

/**
 * Per-browser manifest transform (C-07). Pure: takes the parsed
 * chrome/firefox source manifests, returns the target manifest.
 */
export function manifestForTarget(target, channel, sources) {
  const base = target === "firefox" ? sources.firefox : sources.chrome;
  const manifest = JSON.parse(JSON.stringify(base));
  if (target === "opera") {
    // Opera: no chrome.sidePanel; sidebar is sidebar_action.
    delete manifest.side_panel;
    delete manifest.minimum_chrome_version;
    manifest.permissions = (manifest.permissions ?? []).filter(
      (p) => p !== "sidePanel",
    );
    manifest.sidebar_action = {
      default_title: "Getrix",
      default_panel: "popup/sidepanel.html",
      default_icon: "icons/icon-48.png",
    };
  } else if (SIDEPANEL_TARGETS.has(target)) {
    manifest.side_panel = { default_path: "popup/sidepanel.html" };
    if (!manifest.permissions.includes("sidePanel")) {
      manifest.permissions.push("sidePanel");
    }
    manifest.minimum_chrome_version = "114";
    delete manifest.sidebar_action;
  }
  if (channel === "store") {
    // Stores assign their own ID; a pinned key is rejected/stripped
    // there and must not ship (C-06).
    delete manifest.key;
    for (const cs of manifest.content_scripts ?? []) {
      cs.exclude_matches = [...YOUTUBE_MATCHES, ...FRONTEND_MATCHES];
    }
  }
  return manifest;
}

/** Manifest assertions run for every built target (C-20/C-24/C-28). */
export function validateManifest(target, channel, manifest, pkgVersion) {
  const errors = [];
  const perms = manifest.permissions ?? [];
  if (manifest.manifest_version !== 3) errors.push("manifest_version must be 3");
  if (manifest.version !== pkgVersion) {
    errors.push(`version ${manifest.version} != package.json ${pkgVersion}`);
  }
  if ((manifest.description ?? "").length > 132) {
    errors.push("description exceeds 132 chars (store limit)");
  }
  if (!perms.includes("scripting")) errors.push("missing scripting permission");
  if (perms.includes("activeTab")) {
    errors.push("activeTab is redundant with <all_urls> host access");
  }
  // Least-privilege allowlists (phase2 permissions audit): every
  // shipped permission is justified in PERMISSIONS.md against a
  // concrete API call in src/. Adding one must update both, not
  // slip in via a manifest edit. cookies/notifications/alarms stay
  // optional (runtime-requested); nothing else may move to
  // optional either, because no runtime request flow exists for
  // the required set and takeover/native messaging would break.
  const ALLOWED_PERMS = new Set([
    "downloads", "contextMenus", "storage",
    "nativeMessaging", "scripting", "webRequest", "sidePanel",
    "clipboardWrite",
  ]);
  for (const p of perms) {
    if (!ALLOWED_PERMS.has(p)) errors.push(`unjustified permission: ${p}`);
  }
  const ALLOWED_OPTIONAL = new Set(["cookies", "notifications", "alarms"]);
  for (const p of manifest.optional_permissions ?? []) {
    if (!ALLOWED_OPTIONAL.has(p)) {
      errors.push(`unjustified optional_permission: ${p}`);
    }
  }
  for (const p of manifest.optional_host_permissions ?? []) {
    errors.push(`unjustified optional_host_permission: ${p}`);
  }
  // Host access is exactly <all_urls> (webRequest filter, cookies,
  // scripting, picker HEAD as coded) — no more, no silent widening
  // via a second pattern.
  const hostPerms = manifest.host_permissions ?? [];
  if (hostPerms.length !== 1 || hostPerms[0] !== "<all_urls>") {
    errors.push(`host_permissions must be exactly ["<all_urls>"], got ${JSON.stringify(hostPerms)}`);
  }
  // Content script: http/https only. <all_urls> here would also
  // inject into file:// pages if the user enables file-URL
  // access; the pill has no file:// role.
  for (const cs of manifest.content_scripts ?? []) {
    if (JSON.stringify(cs.matches ?? []) !== JSON.stringify(["*://*/*"])) {
      errors.push(`content_scripts matches must be ["*://*/*"], got ${JSON.stringify(cs.matches)}`);
    }
    if (cs.world && cs.world !== "ISOLATED") {
      errors.push(`content_scripts world must stay ISOLATED, got ${cs.world}`);
    }
  }
  // No web-accessible resources at all (audit low): locales are
  // served to content scripts by the background, so no site can
  // fingerprint the extension by probing locale URLs.
  if ((manifest.web_accessible_resources ?? []).length) {
    errors.push("web_accessible_resources must be absent (fingerprinting)");
  }
  // No external messaging surface, no remote code / eval CSP, no
  // update URL override, no sandbox pages.
  if (manifest.externally_connectable) {
    errors.push("externally_connectable must be absent");
  }
  if (manifest.update_url) errors.push("update_url must be absent");
  if (manifest.sandbox) errors.push("sandbox must be absent");
  const csp = JSON.stringify(manifest.content_security_policy ?? "");
  if (/unsafe-eval|unsafe-inline|https?:\/\//.test(csp)) {
    errors.push(`content_security_policy must not allow eval/inline/remote: ${csp}`);
  }
  if (manifest.declarative_net_request) {
    errors.push("declarative_net_request is unjustified");
  }
  if (manifest.incognito !== "not_allowed") {
    errors.push("incognito must stay not_allowed (takeover must not run in private windows)");
  }
  if (SIDEPANEL_TARGETS.has(target)) {
    if (!manifest.side_panel) errors.push("missing side_panel");
    if (!perms.includes("sidePanel")) errors.push("missing sidePanel permission");
    if (manifest.sidebar_action) errors.push("sidebar_action must not ship here");
  }
  if (target === "opera" || target === "firefox") {
    if (manifest.side_panel) errors.push("side_panel not supported here");
    if (perms.includes("sidePanel")) errors.push("sidePanel permission not supported here");
    if (!manifest.sidebar_action) errors.push("missing sidebar_action");
  }
  if (channel === "store" && manifest.key) errors.push("store build must not carry key");
  if (errors.length) {
    throw new Error(`manifest validation failed for ${target} (${channel}): ${errors.join("; ")}`);
  }
}

/** Every file the manifest references must exist in the tree. */
function validateTree(target, outDir, manifest) {
  const refs = new Set();
  const add = (v) => {
    if (typeof v === "string" && !v.includes("*")) refs.add(v);
  };
  Object.values(manifest.icons ?? {}).forEach(add);
  add(manifest.background?.service_worker);
  (manifest.background?.scripts ?? []).forEach(add);
  add(manifest.action?.default_popup);
  Object.values(manifest.action?.default_icon ?? {}).forEach(add);
  add(manifest.side_panel?.default_path);
  add(manifest.sidebar_action?.default_panel);
  add(manifest.options_ui?.page);
  add(manifest.options_page);
  for (const cs of manifest.content_scripts ?? []) (cs.js ?? []).forEach(add);
  const missing = [...refs].filter((r) => !existsSync(path.join(outDir, r)));
  if (missing.length) {
    throw new Error(`${target}: manifest references missing files: ${missing.join(", ")}`);
  }
}

/** Store-channel allowlist module: full list minus YouTube hosts. */
function storeAllowlistModule() {
  const src = readFileSync(path.join(root, "src/shared/siteAllowlist.ts"), "utf8");
  const hosts = [...src.matchAll(/"([a-z0-9.-]+\.[a-z]{2,})"/gi)].map((m) => m[1].toLowerCase());
  const filtered = [...new Set(hosts)].filter((h) => !isStoreExcludedHost(h));
  if (!filtered.length || filtered.some(isStoreExcludedHost)) {
    throw new Error("store allowlist generation failed");
  }
  const body = filtered.map((h) => `  ${JSON.stringify(h)},`).join("\n");
  return `export const SITE_HOSTS: readonly string[] = [\n${body}\n];\nconst HOST_SET = new Set(SITE_HOSTS);\nexport function isAllowlisted(url: string): boolean {\n  let host: string;\n  try { host = new URL(url).hostname.toLowerCase(); } catch { return false; }\n  if (HOST_SET.has(host)) return true;\n  const parts = host.split(".");\n  for (let i = 1; i + 1 < parts.length; i++) {\n    if (HOST_SET.has(parts.slice(i).join("."))) return true;\n  }\n  return false;\n}\n`;
}

function channelPlugin(channel) {
  if (channel !== "store") return [];
  const contents = storeAllowlistModule();
  return [
    {
      name: "store-allowlist",
      setup(build) {
        build.onResolve({ filter: /siteAllowlist$/ }, () => ({
          path: "siteAllowlist.store",
          namespace: "getrix-store",
        }));
        build.onLoad({ filter: /.*/, namespace: "getrix-store" }, () => ({
          contents,
          loader: "ts",
        }));
      },
    },
  ];
}

async function bundleAll(channel, stagingDir) {
  rmSync(stagingDir, { recursive: true, force: true });
  mkdirSync(stagingDir, { recursive: true });
  const sizes = {};
  for (const [entry, rel] of ENTRIES) {
    const outfile = path.join(stagingDir, rel);
    await esbuild.build({
      entryPoints: [path.join(root, entry)],
      outfile,
      bundle: true,
      format: "iife",
      platform: "browser",
      target: ["es2022"],
      minify: true,
      legalComments: "none",
      logLevel: "warning",
      define: { __CHANNEL__: JSON.stringify(channel) },
      plugins: channelPlugin(channel),
    });
    sizes[rel] = statSync(outfile).size;
    const budget = BUNDLE_BUDGETS[rel] ?? DEFAULT_BUNDLE_BUDGET;
    if (sizes[rel] > budget) {
      throw new Error(`bundle budget exceeded: ${rel} is ${sizes[rel]} B (budget ${budget} B)`);
    }
  }
  return sizes;
}

function readSources() {
  return {
    chrome: JSON.parse(readFileSync(path.join(root, "chrome/manifest.json"), "utf8")),
    firefox: JSON.parse(readFileSync(path.join(root, "firefox/manifest.json"), "utf8")),
    pkg: JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")),
  };
}

async function buildTargets(targets, channel) {
  const suffix = channel === "store" ? "-store" : "";
  const sources = readSources();
  const staging = path.join(root, "dist", `.staging${suffix}`);
  const sizes = await bundleAll(channel, staging);
  const built = [];
  try {
    for (const target of targets) {
      const out = path.join(root, "dist", `${target}${suffix}`);
      rmSync(out, { recursive: true, force: true });
      mkdirSync(out, { recursive: true });
      cpSync(staging, out, { recursive: true });
      for (const page of PAGES) {
        const rel = page.replace(/^src\//, "");
        mkdirSync(path.dirname(path.join(out, rel)), { recursive: true });
        cpSync(path.join(root, page), path.join(out, rel));
      }
      cpSync(path.join(root, "src/shared/pages.css"), path.join(out, "shared/pages.css"));
      cpSync(path.join(root, "shared/icons"), path.join(out, "icons"), { recursive: true });
      cpSync(path.join(root, "src/shared/locales"), path.join(out, "locales"), {
        recursive: true,
      });
      const manifest = manifestForTarget(target, channel, sources);
      validateManifest(target, channel, manifest, sources.pkg.version);
      writeFileSync(path.join(out, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
      validateTree(target, out, manifest);
      built.push(target);
      console.log(`built dist/${target}${suffix} (${channel})`);
    }
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
  console.log(
    `bundles (${channel}, minified): ` +
      Object.entries(sizes).map(([k, v]) => `${k}=${v}B`).join(" "),
  );
  return built;
}

async function buildTests() {
  const out = path.join(root, "dist-test");
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  const entries = readdirSync(path.join(root, "tests"))
    .filter((f) => f.endsWith(".entry.ts"))
    .sort();
  for (const entry of entries) {
    await esbuild.build({
      entryPoints: [path.join(root, "tests", entry)],
      outfile: path.join(out, entry.replace(/\.entry\.ts$/, ".test.mjs")),
      bundle: true,
      format: "esm",
      platform: "node",
      target: ["es2022"],
      external: ["esbuild"],
      define: { __CHANNEL__: JSON.stringify("direct") },
      logLevel: "warning",
    });
  }
  console.log(`built extension unit tests (${entries.join(", ")})`);
}

// ---- deterministic zip packaging (C-20) -------------------------------

function crc32(buf) {
  let table = crc32.table;
  if (!table) {
    table = crc32.table = new Int32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
      table[n] = c;
    }
  }
  let c = -1;
  for (let i = 0; i < buf.length; i++) c = table[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ -1) >>> 0;
}

/**
 * Deterministic zip: sorted entries, fixed 2021-01-01 timestamps,
 * fixed external attrs, deflate level 9. Same tree => same bytes.
 */
export function zipDir(srcDir, zipPath) {
  const files = [];
  const walk = (dir, rel) => {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const r = rel ? `${rel}/${e.name}` : e.name;
      if (e.isDirectory()) walk(path.join(dir, e.name), r);
      else files.push(r);
    }
  };
  walk(srcDir, "");
  files.sort();
  const locals = [];
  const central = [];
  let offset = 0;
  for (const rel of files) {
    const data = readFileSync(path.join(srcDir, rel));
    const comp = deflateRawSync(data, { level: 9 });
    const crc = crc32(data);
    const name = Buffer.from(rel, "utf8");
    const lh = Buffer.alloc(30);
    lh.writeUInt32LE(0x04034b50, 0);
    lh.writeUInt16LE(20, 4);
    lh.writeUInt16LE(0x0800, 6); // UTF-8 names
    lh.writeUInt16LE(8, 8);
    lh.writeUInt16LE(0, 10);
    lh.writeUInt16LE((41 << 9) | (1 << 5), 12); // 2021-01-01
    lh.writeUInt32LE(crc, 14);
    lh.writeUInt32LE(comp.length, 18);
    lh.writeUInt32LE(data.length, 22);
    lh.writeUInt16LE(name.length, 26);
    lh.writeUInt16LE(0, 28);
    locals.push(lh, name, comp);
    const ch = Buffer.alloc(46);
    ch.writeUInt32LE(0x02014b50, 0);
    ch.writeUInt16LE(20, 4);
    ch.writeUInt16LE(20, 6);
    ch.writeUInt16LE(0x0800, 8);
    ch.writeUInt16LE(8, 10);
    ch.writeUInt16LE(0, 12);
    ch.writeUInt16LE((41 << 9) | (1 << 5), 14);
    ch.writeUInt32LE(crc, 16);
    ch.writeUInt32LE(comp.length, 20);
    ch.writeUInt32LE(data.length, 24);
    ch.writeUInt16LE(name.length, 28);
    ch.writeUInt32LE((0o100644 << 16) >>> 0, 38);
    ch.writeUInt32LE(offset, 42);
    central.push(ch, name);
    offset += lh.length + name.length + comp.length;
  }
  const cdStart = offset;
  let cdSize = 0;
  for (const c of central) cdSize += c.length;
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(files.length, 8);
  eocd.writeUInt16LE(files.length, 10);
  eocd.writeUInt32LE(cdSize, 12);
  eocd.writeUInt32LE(cdStart, 16);
  writeFileSync(zipPath, Buffer.concat([...locals, ...central, eocd]));
  return files;
}

function packZips(channel, built, { cleanAll }) {
  const suffix = channel === "store" ? "-store" : "";
  const outDir = path.join(root, "dist-zips");
  if (cleanAll) rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });
  const packed = [];
  for (const target of built) {
    const src = path.join(root, "dist", `${target}${suffix}`);
    const zipName = `getrix-${target}${suffix}.zip`;
    rmSync(path.join(outDir, zipName), { force: true });
    zipDir(src, path.join(outDir, zipName));
    packed.push(`${zipName}=${statSync(path.join(outDir, zipName)).size}B`);
  }
  console.log(`packed ${packed.length} zips into dist-zips/ (${packed.join(", ")})`);
}

async function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (e) {
    console.error(`build.mjs: ${e.message}`);
    process.exit(2);
  }
  if (opts.test) {
    await buildTests();
    return;
  }
  const built = await buildTargets(opts.targets, opts.channel);
  // A full build cleans dist-zips so stale channel/target zips
  // cannot masquerade as fresh (C-20).
  packZips(opts.channel, built, {
    cleanAll: opts.targets.length === TARGETS.length,
  });
}

const isMain =
  process.argv[1] &&
  path.basename(process.argv[1]) === "build.mjs" &&
  path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) await main();
