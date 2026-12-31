// Loopback only. Requires OpenSSL, Chromium and Playwright. If installed,
// zbarimg additionally verifies the actual QR pixels shown on the desktop.
const assert = require("node:assert/strict");
const { execFileSync, spawn, spawnSync } = require("node:child_process");
const { createHash, X509Certificate } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const https = require("node:https");
const net = require("node:net");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium, devices } = require("playwright");

const dir = mkdtempSync(join(tmpdir(), "ace-pwa-"));
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
// An optional previous PWA build exercises a real upgrade on the same origin.
const before = process.env.ACE_TEST_BEFORE_BIN;
const env = {
  HOME: dir, ACE_HOME: dir + "/home", PATH: dir + ":" + process.env.PATH,
  ACE_NO_VOICE_DISCOVERY: "1", ACE_NO_DESKTOP_NOTIFY: "1",
};
let host, browser, admin, origin, ca, port, args;
const errors = [];
const live = (page) => page.waitForSelector('#connection[data-state="live"]');
const api = (path, init) => fetch(admin + "/api/" + path, init);
const redeem = (token) => ({
  method: "POST",
  headers: { "Content-Type": "application/json", Origin: origin },
  body: JSON.stringify({ token, label: "Test phone" }),
});

async function freePort() {
  const socket = net.createServer().listen(0, "127.0.0.1");
  await once(socket, "listening");
  const port = socket.address().port;
  socket.close();
  return port;
}

function secure(path, init = {}) {
  return new Promise((resolve, reject) => {
    const req = https.request(origin + path, {
      ca, servername: "localhost", family: 4, agent: false, timeout: 4000, ...init,
    }, (res) => {
      res.resume();
      resolve(res.statusCode);
    });
    req.on("timeout", () => req.destroy(Error("HTTPS timeout")));
    req.on("error", reject);
    req.end(init.body);
  });
}

async function start(flags, binary = bin) {
  host = spawn(binary, [...args, ...flags], { env, stdio: ["ignore", "ignore", "inherit"] });
  for (let i = 0; i < 120; i++) {
    assert.equal(host.exitCode, null);
    if ((await api("health").catch(() => null))?.ok) return;
    await pause(50);
  }
  throw Error("Daemon did not start");
}

async function stop() {
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}

async function pageIn(context) {
  const page = await context.newPage();
  page.on("pageerror", (e) => errors.push(e.message));
  page.setDefaultTimeout(10000);
  return page;
}

async function run() {
  mkdirSync(env.ACE_HOME);
  writeFileSync(dir + "/fixture", "#!/bin/sh\necho test\n", { mode: 0o700 });
  writeFileSync(env.ACE_HOME + "/providers.json", JSON.stringify({
    fixture: { provider: "custom", label: "Test", command: ["fixture"] },
  }));
  const adminPort = await freePort();
  do { port = await freePort(); } while (port === adminPort);
  admin = "http://127.0.0.1:" + adminPort;
  origin = "https://localhost:" + port;
  args = ["daemon", "--host", "127.0.0.1", "--port", String(adminPort), "--workspace", dir, "--no-qr"];
  const cert = dir + "/localhost.crt", key = dir + "/localhost.key";
  execFileSync("openssl", ["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
    "-nodes", "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
    "-addext", "subjectAltName=DNS:localhost"], { stdio: "ignore" });
  ca = readFileSync(cert);
  const spki = new X509Certificate(ca).publicKey.export({ type: "spki", format: "der" });
  const pin = createHash("sha256").update(spki).digest("base64");
  const flags = ["--pwa-bind", "127.0.0.1:" + port, "--pwa-host", "localhost", "--pwa-cert", cert, "--pwa-key", key];
  for (const [options, error] of [
    [flags.slice(0, 2), /required/],
    [flags.with(1, "0.0.0.0:" + port), /specific private/],
    [flags.with(1, "203.0.113.1:" + port), /specific private/],
    [flags.with(3, "other.test"), /certificate does not cover/],
  ]) {
    const result = spawnSync(bin, [...args, ...options], { env, encoding: "utf8", timeout: 5000 });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, error);
  }
  await start([]);
  assert.equal((await (await api("pwa")).json()).origin, null);
  assert.equal((await api("pwa/pair")).status, 400);
  await stop();
  await start(flags, before || bin);
  assert.deepEqual(await (await api("pwa")).json(), { origin, local_only: true });
  const stalled = net.connect(port, "127.0.0.1");
  await once(stalled, "connect");
  try {
    assert.equal(await secure("/"), 200);
  } finally { stalled.destroy(); }
  await assert.rejects(secure("/", { ca: [] }));
  for (const path of ["/api/session", "/api/chats", "/api/metrics", "/api/host/resources"]) {
    assert.equal(await secure(path, { headers: { "X-Forwarded-For": "127.0.0.1" } }), 401);
  }
  for (const path of ["/api/pair", "/api/devices", "/api/internet", "/api/pwa", "/api/pwa/pair"]) {
    assert.equal(await secure(path), 403);
  }
  assert.equal(await secure("/", { headers: { Host: "evil.test" } }), 403);
  assert.equal(await secure("/ws", { headers: { Origin: admin } }), 403);
  assert.equal(await secure("/ws"), 403);
  assert.equal((await api("session", { headers: { Origin: origin, "X-Forwarded-Proto": "https" } })).status, 403);
  const cli = execFileSync(bin, ["--url", admin, "pair", "--pwa"], { env, encoding: "utf8" });
  assert.ok(cli.includes("Pair URL: " + origin + "/#pair="));
  console.log("PASS opt-in private TLS, trust and name checks, concurrent handshake, host and origin rules, CLI");

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox", "--no-proxy-server", "--ignore-certificate-errors-spki-list=" + pin],
  });
  const desktop = await pageIn(await browser.newContext({ viewport: { width: 1260, height: 900 } }));
  await desktop.goto(admin + "/?setup=iphone");
  await live(desktop);
  const response = desktop.waitForResponse(admin + "/api/pwa/pair");
  await desktop.click("#pwaInvite");
  const pair = await (await response).json();
  await desktop.waitForSelector("#pwaCode svg");
  assert.equal(pair.pair_url, origin + "/#pair=" + pair.token);
  assert.match(pair.token, /^[0-9a-f]{48}$/);
  const qr = await desktop.locator("#pwaCode").screenshot();
  const decode = spawnSync("zbarimg", ["--quiet", "--raw", "-"], { input: qr, encoding: "utf8" });
  if (decode.error?.code !== "ENOENT") {
    assert.equal(decode.stdout.trim(), pair.pair_url);
    console.log("PASS displayed QR pixels decode to the exact HTTPS link");
  }
  await desktop.click("#pwaHide");
  assert.equal(await desktop.locator("#pwaCode svg").count(), 0);
  if (process.env.ACE_PWA_SHOTS) await desktop.locator("#pwaCard").screenshot({
    path: join(process.env.ACE_PWA_SHOTS, "desktop.png"),
  });
  const post = redeem(pair.token);
  assert.equal(await secure("/api/pair/redeem", { ...post, headers: { ...post.headers, Origin: admin } }), 403);
  assert.equal(await secure("/api/pair/redeem", { ...post, headers: { "Content-Type": "application/json" } }), 403);
  assert.equal((await api("pair/redeem", { ...post, headers: { "Content-Type": "application/json" } })).status, 401);

  const phone = await browser.newContext(devices["iPhone 13"]);
  const safari = await pageIn(phone);
  await safari.goto(pair.pair_url);
  await safari.waitForSelector("#installDialog[open]");
  await live(safari);
  assert.equal(safari.url(), origin + "/");
  assert.equal(await safari.textContent("#installHost"), "localhost:" + port);
  assert.match(await safari.innerText("#installDialog"), /Add to Home Screen/);
  assert.equal(await safari.isVisible("#phoneSetup"), false);
  assert.equal(await secure("/api/pair/redeem", post), 401);
  const cookies = await phone.cookies(origin);
  assert.equal(cookies.length, 1);
  const [cookie] = cookies;
  assert.equal(cookie.name, "__Host-ace_device");
  assert.ok(cookie.secure && cookie.httpOnly && cookie.sameSite === "Strict");
  assert.equal(await secure("/api/session", { headers: { Cookie: "ace_device=" + cookie.value } }), 401);
  const headers = { Cookie: cookie.name + "=" + cookie.value };
  assert.equal(await secure("/api/session", { headers }), 204);
  if (!before) assert.equal(await secure("/api/host/resources", { headers }), 200);
  assert.equal(await secure("/api/devices", { headers }), 403);
  assert.equal(await secure("/api/chats", { headers: { ...headers, Origin: "http://localhost:" + port } }), 403);
  assert.ok(await safari.evaluate(() => document.cookie === "" && window.isSecureContext));
  assert.ok(await safari.evaluate((token) => !JSON.stringify([localStorage, sessionStorage]).includes(token), pair.token));
  if (process.env.ACE_PWA_SHOTS) await safari.screenshot({ path: join(process.env.ACE_PWA_SHOTS, "guide.png") });
  await safari.click("#installDialog button");
  await safari.waitForFunction(() => !!navigator.serviceWorker.controller);
  console.log("PASS Safari-sized pairing, single use, cookie isolation, WSS and installation guidance");
  await phone.close();

  // Simulate an iOS 17.2+ launch. Transfer only cookies to a fresh storage container.
  const installed = await browser.newContext(devices["iPhone 13"]);
  await installed.addCookies(cookies);
  await installed.addInitScript(() => Object.defineProperty(navigator, "standalone", { value: true }));
  const app = await pageIn(installed);
  const ws = app.waitForEvent("websocket");
  const navigation = await app.goto(origin);
  assert.match(navigation.headers()["content-security-policy"], /frame-ancestors 'none'/);
  assert.equal((await ws).url(), origin.replace("https:", "wss:") + "/ws");
  await live(app);
  assert.equal(await app.isVisible("#installDialog"), false);
  assert.equal(await app.isVisible("#showInstall"), false);
  const manifest = await app.evaluate(async () => {
    const res = await fetch(document.querySelector("link[rel=manifest]").href);
    if (res.headers.get("Content-Type") !== "application/manifest+json") throw Error("Unexpected manifest type");
    return res.json();
  });
  assert.equal(manifest.display, "standalone");
  for (const key of ["id", "start_url", "scope"]) assert.equal(manifest[key], "/");
  assert.equal(await app.locator('link[rel=apple-touch-icon]').getAttribute("href"), "/icon.png");
  await app.waitForFunction(() => !!navigator.serviceWorker.controller);
  const paths = await app.evaluate(async () => {
    const cache = await caches.open((await caches.keys())[0]);
    return (await cache.keys()).map((req) => new URL(req.url).pathname);
  });
  for (const path of ["/", "/pwa.js", "/app.js", "/manifest.json", "/icon.png"]) assert.ok(paths.includes(path));
  assert.ok(paths.every((path) => !path.startsWith("/api") && path !== "/ws"));
  await installed.setOffline(true);
  await app.reload();
  assert.ok(await app.isVisible("#connection"));
  await installed.setOffline(false);
  await live(app);
  console.log("PASS standalone cookie handoff, manifest, shell-only cache, offline launch and recovery");

  const chat = await app.evaluate(async () => {
    const response = await fetch("/api/chats", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ provider: "custom", launcher: "fixture", title: "Mobile update" }),
    });
    if (!response.ok) throw Error("Could not create a chat over HTTPS");
    return (await response.json()).id;
  });
  // Exercise the full host upgrade if available. Otherwise simulate a
  // stale document while retaining the current host and its real worker.
  await app.addInitScript(({ id, simulate }) => {
    if (window !== top || sessionStorage.simulated) return;
    sessionStorage.simulated = "yes";
    localStorage.setItem("ace.active", id);
    if (simulate) document.addEventListener("readystatechange", () => {
      document.querySelector('meta[name="ace-ui"]').content = "a".repeat(64);
    }, { once: true });
  }, { id: chat, simulate: !before });
  await app.reload();
  await live(app);
  await app.waitForFunction((id) => localStorage.getItem("ace.active") === id &&
    !document.getElementById("attachBtn").disabled, chat);
  const draft = "Keep this iPhone draft";
  await app.fill("#draft", draft);
  if (before) {
    await stop();
    await app.waitForSelector('#connection[data-state="offline"]');
    await start(flags);
    await live(app);
  }
  const expected = (await api("metrics")).headers.get("x-ace-ui");
  assert.match(expected, /^[a-f0-9]{64}$/);
  assert.notEqual(await app.locator('meta[name="ace-ui"]').getAttribute("content"), expected);
  if (!before) {
    const script = await app.evaluate(async () => (await navigator.serviceWorker.getRegistration()).active.scriptURL);
    assert.equal(script, origin + "/sw.js");
  }
  // Await the top-level navigation outside the document being replaced.
  await app.waitForEvent("framenavigated", {
    predicate: (frame) => frame === app.mainFrame(), timeout: 30000,
  });
  await app.waitForLoadState("domcontentloaded");
  assert.equal(await app.locator('meta[name="ace-ui"]').getAttribute("content"), expected);
  await live(app);
  await app.waitForFunction(async (revision) => {
    if (navigator.serviceWorker.controller?.scriptURL !== location.origin + "/sw.js") return false;
    const keys = (await caches.keys()).filter((key) => key.startsWith("ace-prism-"));
    if (keys.length !== 1 || keys[0] !== "ace-prism-" + revision) return false;
    const offline = await caches.match("/", { cacheName: keys[0] });
    return offline && (await offline.text()).includes(revision);
  }, expected, { timeout: 30000 });
  assert.equal(await app.inputValue("#draft"), draft);
  assert.equal(await app.evaluate(() => localStorage.getItem("ace.active")), chat);
  assert.deepEqual(await (await api("chats/" + chat + "/messages")).json(), []);
  console.log("PASS mobile host revision update, current offline shell and unsent draft preservation");

  const report = '<h1>Offline preview</h1><script>document.querySelector("h1").textContent = "Active"</script>';
  writeFileSync(dir + "/fixture", "#!/bin/sh\necho '[Preview sample](preview.html)'\n");
  writeFileSync(dir + "/preview.html", report);
  await app.fill("#draft", "Show report");
  await app.click("#send");
  await app.getByRole("button", { name: "Preview sample", exact: true }).first().click();
  await app.frameLocator("#linkedFile iframe").getByText("Offline preview").waitFor();
  const policy = path => app.evaluate(async path =>
    (await caches.match(path))?.headers.get("content-security-policy"), path);
  assert.match(await policy("/"), /script-src 'self'/);
  assert.match(await policy("/preview-runner.html"), /frame-ancestors 'self'; sandbox allow-scripts/);
  await installed.setOffline(true);
  await app.getByRole("button", { name: "Run scripts" }).click();
  const runner = app.frameLocator('#linkedFile iframe[title="Interactive HTML preview"]');
  await runner.frameLocator("iframe").getByText("Active").waitFor();
  assert.equal(await runner.locator("body").evaluate(() => origin), "null");
  assert.equal(await runner.locator("iframe").getAttribute("sandbox"), "allow-scripts");
  await app.getByRole("button", { name: "Close file" }).click();
  await installed.setOffline(false);
  await live(app);
  console.log("PASS offline HTTPS script preview, isolated runner and unchanged app policy");

  const rows = await (await api("devices")).json();
  assert.equal(rows.length, 1);
  assert.equal(rows[0].label, "iOS · ACE Web");
  assert.equal((await api("devices/" + rows[0].id, { method: "DELETE" })).status, 204);
  await app.waitForSelector("#pairDialog[open]");
  assert.equal(await secure("/api/session", { headers }), 401);
  const fresh = await (await api("pwa/pair")).json();
  await app.fill("#pairInput", fresh.pair_url.replace("localhost", "wrong.test"));
  await app.click("#pasteInvite button");
  assert.match(await app.innerText("#pairIssue"), /fresh pairing link/);
  await app.fill("#pairInput", fresh.pair_url);
  await app.click("#pasteInvite button");
  await live(app);
  assert.equal(await app.isVisible("#installDialog"), false);
  assert.deepEqual(errors, []);
  console.log("PASS live revocation and standalone re-pairing with a fresh same-origin invitation");
}

run().catch((e) => { console.error(e); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  await stop();
  rmSync(dir, { recursive: true, force: true });
});
