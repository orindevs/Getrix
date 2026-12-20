// Per-browser heartbeat identity: detection must not claim Chrome for
// forks or bare Chromium (the app labels unidentified contact honestly).
import { test } from "node:test";
import assert from "node:assert/strict";
import { detectBrowser } from "../src/shared/browserId";

const CHROME_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

test("detectBrowser identifies each supported browser", () => {
  assert.equal(detectBrowser({ userAgent: "Mozilla/5.0 Firefox/140.0", isFirefox: true }), "firefox");
  assert.equal(detectBrowser({ userAgent: `${CHROME_UA} Edg/140.0` }), "edge");
  assert.equal(detectBrowser({ userAgent: `${CHROME_UA} OPR/120.0` }), "opera");
  assert.equal(detectBrowser({ userAgent: `${CHROME_UA} Vivaldi/7.0` }), "vivaldi");
  assert.equal(detectBrowser({ userAgent: CHROME_UA, isBrave: true }), "brave");
  assert.equal(
    detectBrowser({ userAgent: CHROME_UA, brands: ["Chromium", "Google Chrome"] }),
    "chrome",
  );
  assert.equal(detectBrowser({ userAgent: CHROME_UA, brands: ["Chromium"] }), "chromium");
});

test("detectBrowser stays honest when identity is ambiguous", () => {
  // UA-only Chrome/ could be Chromium: never claim "chrome".
  assert.equal(detectBrowser({ userAgent: CHROME_UA }), "chromium");
  assert.equal(detectBrowser({ userAgent: "Mozilla/5.0 (X11; Linux x86_64)" }), null);
  assert.equal(detectBrowser({ userAgent: "" }), null);
});
