// Local unit-ish tests: node worker-shortcut/test.mjs  (mock fetch, no network)
import worker, { __test } from "./src/index.js";
let pass = 0, fail = 0;
const ok = (name, cond) => { cond ? pass++ : (fail++, console.error("FAIL:", name)); };
const env = { GETRIX_TOKEN: "test-token-123" };
const req = (path, opts = {}) => new Request("https://worker.example" + path, opts);
const post = (body, headers = {}) => req("/extract", { method: "POST",
  headers: { "content-type": "application/json", "x-getrix-token": env.GETRIX_TOKEN, ...headers },
  body: JSON.stringify(body) });

// URL validation / host matching
ok("evil-tiktok rejected as platform", __test.platformOf("eviltiktok.com") === null);
ok("tiktok subdomain ok", __test.platformOf("vm.tiktok.com") === "tiktok");
ok("pinterest country ok", __test.platformOf("www.pinterest.co.uk") === "pinterest");
ok("pinterest suffix attack rejected", __test.platformOf("pinterest.com.evil.com") === null);
ok("http rejected", __test.parsePublicHttps("http://www.tiktok.com/x") === null);
ok("metadata IP rejected", __test.parsePublicHttps("https://169.254.169.254/latest") === null);
ok("private IP rejected", __test.parsePublicHttps("https://192.168.1.1/x") === null);
ok("localhost rejected", __test.parsePublicHttps("https://localhost/x") === null);
ok("credentials rejected", __test.parsePublicHttps("https://a:b@www.tiktok.com/x") === null);
ok("odd port rejected", __test.parsePublicHttps("https://www.tiktok.com:8443/x") === null);
ok("cdn dot boundary", __test.isCdnHost("v16.tiktokcdn.com") && !__test.isCdnHost("eviltiktokcdn.com"));
ok("constant-time token", await __test.tokenOk("abc", "abc") && !(await __test.tokenOk("abd", "abc")));

// Sealed payload round-trip + tamper
const sealed = await __test.sealDl(env.GETRIX_TOKEN, { u: "https://v.tiktokcdn.com/a.mp4", c: "session=secret" });
ok("sealed hides cookie/token", !sealed.includes("secret") && !sealed.includes(env.GETRIX_TOKEN));
ok("unseal round-trip", (await __test.unsealDl(env.GETRIX_TOKEN, sealed))?.c === "session=secret");
ok("unseal tamper rejected", (await __test.unsealDl(env.GETRIX_TOKEN, sealed.slice(0, -2) + "AA")) === null);
ok("unseal wrong key rejected", (await __test.unsealDl("other", sealed)) === null);

// Fail closed without secret
let r = await worker.fetch(post({ url: "https://www.tiktok.com/@a/video/1" }), {});
ok("no secret -> 503 extract", r.status === 503);
r = await worker.fetch(req("/dl?u=" + encodeURIComponent("https://v.tiktokcdn.com/a.mp4")), {});
ok("no secret -> 503 dl", r.status === 503);
// Bad token
r = await worker.fetch(post({ url: "https://www.tiktok.com/@a/video/1" }, { "x-getrix-token": "wrong" }), env);
ok("bad token -> 401", r.status === 401);
// Legacy plaintext params rejected
r = await worker.fetch(req("/dl?t=" + env.GETRIX_TOKEN + "&u=" + encodeURIComponent("https://v.tiktokcdn.com/a.mp4") + "&c=x"), env);
ok("legacy ?t=&c= rejected", r.status === 401);
// Private generic URL rejected before any fetch
let fetched = [];
const realFetch = globalThis.fetch;
globalThis.fetch = async (u, o) => { fetched.push(String(u)); return new Response("nope", { status: 404 }); };
r = await worker.fetch(post({ url: "https://169.254.169.254/latest/meta-data" }), env);
ok("metadata extract -> 400, no fetch", r.status === 400 && fetched.length === 0);
// Oversized body
r = await worker.fetch(req("/extract", { method: "POST",
  headers: { "x-getrix-token": env.GETRIX_TOKEN }, body: JSON.stringify({ url: "https://x.com/" + "a".repeat(30000) }) }), env);
ok("oversized body -> 400", r.status === 400);

// TikTok happy path with mock upstream + sealed /dl + header filtering
fetched = [];
globalThis.fetch = async (u, o) => {
  const s = String(u); fetched.push(s);
  if (s.includes("tiktok.com/@")) return new Response(
    `<meta property="og:title" content="hi"><script>{"playAddr":"https://v16.tiktokcdn.com/v.mp4","desc":"hi"}</script>`,
    { status: 200, headers: { "set-cookie": "tt_session=abc; Path=/" } });
  if (s.includes("tiktokcdn.com")) return new Response("VIDEOBYTES", { status: 206, headers: {
    "content-type": "video/mp4", "content-range": "bytes 0-9/10", "set-cookie": "evil=1",
    "cache-control": "public, max-age=99999", "x-upstream": "leak" } });
  return new Response("nope", { status: 404 });
};
r = await worker.fetch(post({ url: "https://www.tiktok.com/@a/video/123" }), env);
const j = await r.json();
ok("tiktok extract ok", j.ok === true && j.platform === "tiktok");
ok("download is sealed, no token/cookie plaintext",
  j.download.includes("/dl?d=") && !j.download.includes(env.GETRIX_TOKEN) && !j.download.includes("tt_session"));
const dlPath = new URL(j.download).pathname + new URL(j.download).search;
r = await worker.fetch(req(dlPath, { headers: { range: "bytes=0-9" } }), env);
ok("dl proxies 206", r.status === 206 && (await r.text()) === "VIDEOBYTES");
ok("dl strips set-cookie/cache/x-upstream",
  !r.headers.get("set-cookie") && r.headers.get("cache-control") === "no-store" && !r.headers.get("x-upstream"));
// /dl redirect to non-CDN blocked
globalThis.fetch = async () => new Response(null, { status: 302, headers: { location: "https://evil.example/x.mp4" } });
r = await worker.fetch(req(dlPath), env);
ok("dl redirect off-CDN blocked", r.status === 403);
// Generic redirect to private blocked
globalThis.fetch = async (u) => String(u).includes("example.com")
  ? new Response(null, { status: 302, headers: { location: "https://127.0.0.1/admin" } })
  : new Response("nope", { status: 404 });
r = await worker.fetch(post({ url: "https://example.com/page" }), env);
ok("generic redirect-to-private blocked", r.status === 422);
// PWA: CSP + fragment token + no javascript: sink
globalThis.fetch = realFetch;
r = await worker.fetch(req("/"), env);
const html = await r.text();
ok("pwa CSP nonce", (r.headers.get("content-security-policy") || "").includes("script-src 'nonce-"));
ok("pwa fragment+sessionStorage", html.includes("location.hash") && html.includes("sessionStorage") && !html.includes("localStorage"));
ok("pwa https-validates href", html.includes("safeHttps"));

console.log(`worker tests: ${pass} passed, ${fail} failed`);
process.exit(fail ? 1 : 0);
