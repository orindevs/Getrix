// Store-channel assertion (docs/05 §11.4): the store bundle must
// contain no YouTube hostnames and no YouTube mirror/front-end
// hostnames (Invidious, Piped, similar) in bundled JS, content-
// script `matches`, or the allowlist. (Manifest `exclude_matches`
// entries are the exclusion mechanism itself, not targeting, and
// are the one place the hostnames legitimately appear; this check
// also asserts the front-end exclusions are present there.)
//
// Usage: node build.mjs store && node tests/store-check.mjs
// Expects dist/chrome + dist/firefox (direct) to already exist too,
// to sanity-check that the direct channel DOES carry the allowlist.

import { readdirSync, readFileSync, existsSync } from "node:fs";
import { join } from "node:path";

const HOST_RE = /youtube\.com|youtu\.be|youtube-nocookie/i;
const FRONTEND_RE = /yewtu\.be|piped\.video|kavin\.rocks/i;
const EXCLUDED_RE = new RegExp(`${HOST_RE.source}|${FRONTEND_RE.source}`, "i");
let failures = 0;

function walk(dir) {
  const out = [];
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name);
    if (e.isDirectory()) out.push(...walk(p));
    else out.push(p);
  }
  return out;
}

function checkStore(target) {
  const dir = `dist/${target}-store`;
  if (!existsSync(dir)) {
    console.error(`FAIL ${target}-store: missing (run node build.mjs store)`);
    failures++;
    return;
  }
  for (const file of walk(dir)) {
    if (file.endsWith(".js")) {
      const text = readFileSync(file, "utf8");
      if (EXCLUDED_RE.test(text)) {
        console.error(`FAIL ${file}: contains a YouTube/mirror/front-end hostname`);
        failures++;
      }
    }
  }
  const manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
  for (const cs of manifest.content_scripts ?? []) {
    for (const m of cs.matches ?? []) {
      if (EXCLUDED_RE.test(m)) {
        console.error(`FAIL ${target}-store manifest matches contains ${m}`);
        failures++;
      }
    }
    if (!(cs.exclude_matches ?? []).some((m) => HOST_RE.test(m))) {
      console.error(`FAIL ${target}-store manifest: no YouTube exclude_matches`);
      failures++;
    }
    if (!(cs.exclude_matches ?? []).some((m) => FRONTEND_RE.test(m))) {
      console.error(`FAIL ${target}-store manifest: no front-end exclude_matches`);
      failures++;
    }
  }
  console.log(`ok ${target}-store`);
}

function checkDirect(target) {
  const dir = `dist/${target}`;
  if (!existsSync(dir)) return; // direct build is optional for this check
  const bg = readFileSync(join(dir, "background/index.js"), "utf8");
  const pill = readFileSync(join(dir, "content/pill.js"), "utf8");
  if (!HOST_RE.test(bg + pill)) {
    console.error(`FAIL ${target} (direct): allowlist missing YouTube hosts`);
    failures++;
  } else {
    console.log(`ok ${target} direct carries allowlist`);
  }
}

checkStore("chrome");
checkStore("firefox");
checkDirect("chrome");
checkDirect("firefox");

if (failures > 0) {
  console.error(`store-check: ${failures} failure(s)`);
  process.exit(1);
}
console.log("store-check: all assertions passed");
