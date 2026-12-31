const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { devices } = require("playwright");
const hash = data => createHash("sha256").update(data).digest("hex");

module.exports = async function delivery({ admin, origin, api, browser, watch, live }) {
  const issue = async () => (await api("pwa/link", { method: "POST", headers: { Origin: admin } })).json();
  const devicesList = async () => (await api("devices")).json();
  const paths = readFileSync(join(__dirname, "../launcher/assets.txt"), "utf8").trim().split("\n");
  const expected = { "/ACE.LICENSE": readFileSync(join(__dirname, "../LICENSE")) };
  for (const path of paths) expected["/" + path] = readFileSync(join(__dirname, "../web", path));
  const shell = ["/", "/boot.js", "/web-link.js", "/peer.js", "/sw.js"];
  let shellBytes = 0;
  for (const path of shell) {
    const res = await fetch(origin + path);
    assert.equal(res.status, 200);
    shellBytes += (await res.arrayBuffer()).byteLength;
  }
  for (const path of [...Object.keys(expected), "/api/web-ui", "/web-ui", "/.ace-ui", "/assets.txt"]) {
    if (shell.includes(path)) continue;
    assert.equal((await fetch(origin + path)).status, 404, path);
  }
  assert.equal((await api("web-ui")).status, 404);
  console.log("PASS five HTTPS launcher resources,", shellBytes, "bytes. No UI or transfer endpoint via HTTPS");
  const desktop = await browser.browser().newContext(devices["Desktop Chrome"]);
  try {
    const tab = await desktop.newPage();
    watch(tab);
    await tab.goto(origin, { waitUntil: "commit" });
    await tab.waitForSelector("#pairDialog[open]");
    assert.ok(await tab.isHidden("#androidHint"));
  } finally {
    await desktop.close();
  }
  const pair = await issue();
  const page = await browser.newPage();
  watch(page);
  const browserFetches = [];
  page.on("response", r => {
    if (r.request().method() === "GET" && !r.fromServiceWorker())
      browserFetches.push(new URL(r.url()).pathname);
  });
  await page.addInitScript(() => {
    const create = RTCPeerConnection.prototype.createDataChannel;
    window.trace = [];
    RTCPeerConnection.prototype.createDataChannel = function (...args) {
      const dc = create.apply(this, args);
      const channel = { name: dc.label, paths: [], bytes: 0, messages: 0 };
      window.trace.push(channel);
      dc.addEventListener("message", e => { channel.bytes += e.data.byteLength; channel.messages++; });
      const send = dc.send.bind(dc);
      dc.send = data => {
        const row = JSON.parse(new TextDecoder().decode(data));
        channel.paths.push(row.path || (row.web_stored && "stored") || "control");
        send(data);
      };
      return dc;
    };
  });
  await page.goto(pair.pair_url, { waitUntil: "commit" });
  await page.waitForSelector("#pairDialog[open]");
  assert.equal(await page.evaluate(() => window.trace.length), 0);
  assert.equal(await page.locator('link[rel="manifest"],#draft').count(), 0);
  const normal = page.viewportSize();
  await page.setViewportSize({ width: 344, height: 690 });
  await page.emulateMedia({ colorScheme: "dark" });
  assert.ok(await page.isVisible("#androidHint"));
  assert.ok(await page.evaluate(() => {
    const dialog = document.getElementById("pairDialog");
    const button = dialog.querySelector(".primary").getBoundingClientRect();
    return dialog.scrollWidth <= dialog.clientWidth && button.bottom < innerHeight && button.top >= 0;
  }));
  if (process.env.ACE_SHOTS) await page.screenshot({ path: join(process.env.ACE_SHOTS, "narrow.png"), scale: "css" });
  await page.setViewportSize(normal);
  await page.emulateMedia({ colorScheme: "light" });
  console.log("PASS Android hint and pairing button fit narrow dark screen, desktop hides Android guidance");
  await page.click("#pasteInvite .primary");
  await live(page);
  await page.waitForSelector("#installDialog[open]");
  await page.waitForSelector("#nativeInstall:visible");
  if (process.env.ACE_SHOTS) await page.screenshot({ path: join(process.env.ACE_SHOTS, "install.png") });
  await page.click("#installDialog [data-close]");
  assert.equal(await page.evaluate(async () => (await (await import("/peer.js")).peerCall("chats", null, "GET")).status), 200);
  const trace = await page.evaluate(() => window.trace);
  assert.equal(trace.length, 1);
  const [dc] = trace;
  assert.equal(dc.name, "ace-chat");
  assert.deepEqual(dc.paths.slice(0, 2), ["stored", "web-ui"]);
  assert.ok(dc.paths.slice(2).includes("chats"));
  assert.equal(dc.paths.filter(p => p === "web-ui").length, 1);
  assert.ok(browserFetches.every(path => shell.includes(path)), browserFetches.join(","));
  console.log("PASS receipt, UI transfer and chat on one ace-chat channel,", dc.messages, "incoming frames,", dc.bytes, "bytes");
  const stored = await page.evaluate(async () => {
    const name = (await caches.keys()).find(k => k.startsWith("ace-ui-"));
    const cache = await caches.open(name);
    const keys = await cache.keys();
    if (keys.length !== 1) throw Error("Expected a single atomic UI package");
    return { name, text: await (await cache.match(keys[0])).text() };
  });
  const files = JSON.parse(stored.text);
  assert.equal(stored.name, "ace-ui-" + hash(stored.text));
  assert.deepEqual(Object.keys(files), Object.keys(expected));
  assert.ok(dc.bytes > stored.text.length);
  let bytes = 0;
  for (const [path, data] of Object.entries(expected)) {
    assert.equal(hash(Buffer.from(files[path], "base64")), hash(data), path);
    bytes += data.length;
  }
  console.log("PASS", Object.keys(expected).length, "individual file hashes,", bytes, "raw bytes,", stored.text.length, "wire JSON bytes, SHA-256", hash(stored.text));
  const cdp = await browser.newCDPSession(page);
  const app = await cdp.send("Page.getAppManifest");
  assert.deepEqual(app.errors, []);
  assert.equal(app.url, origin + "/manifest.json");
  const manifest = JSON.parse(app.data);
  assert.equal(manifest.display, "standalone");
  for (const field of ["id", "start_url", "scope"]) assert.equal(manifest[field], "/");
  assert.ok(await page.evaluate(async icons => (await Promise.all(icons.map(async ({ src, sizes }) => {
    const icon = new Image();
    icon.src = src;
    await icon.decode();
    return sizes === icon.naturalWidth + "x" + icon.naturalHeight;
  }))).every(Boolean), manifest.icons));
  assert.deepEqual((await cdp.send("Page.getInstallabilityErrors")).installabilityErrors, []);
  console.log("PASS Chromium found standalone manifest, start URL, scope, decoded icons, native install offer and zero installability errors");
  const preview = await page.evaluate(async () => {
    const res = await fetch("/preview-runner.html");
    const module = await import("/html-preview.js");
    const result = await new Promise(resolve => {
      const controller = new AbortController();
      const frame = module.scriptedFrame("<script>parent.parent.postMessage('preview-ran','*')</script>",
        controller.signal, () => resolve("runner failed"));
      window.addEventListener("message", function handler(e) {
        if (e.data !== "preview-ran") return;
        window.removeEventListener("message", handler);
        controller.abort();
        frame.remove();
        resolve(e.origin);
      });
      document.body.append(frame);
    });
    return [res.headers.get("Content-Security-Policy"), result];
  });
  assert.deepEqual(preview, ["frame-ancestors 'self'; sandbox allow-scripts", "null"]);
  console.log("PASS worker-served preview remained sandboxed with an opaque origin");
  const deny = await page.evaluate(async () => {
    const name = (await caches.keys()).find(k => k.startsWith("ace-ui-"));
    const cache = await caches.open(name);
    const [key] = await cache.keys();
    const text = await (await cache.match(key)).text();
    const send = text => new Promise(resolve => {
      const ports = new MessageChannel();
      ports.port1.onmessage = e => { ports.port1.close(); resolve(e.data); };
      navigator.serviceWorker.controller.postMessage({ type: "ace-ui", text }, [ports.port2]);
    });
    const result = [await send(text.slice(1)), await send(text.replace("app.js", "bad.js"))];
    return [...result, (await (await cache.match(key)).text()) === text];
  });
  assert.deepEqual(deny, ["mismatch", "mismatch", true]);
  console.log("PASS truncated package and substituted path rejected without overwriting verified cache");

  const isolated = await browser.browser().newContext(devices["Pixel 7"]);
  try {
    const fault = await isolated.newPage();
    watch(fault);
    await fault.addInitScript(() => {
      const post = ServiceWorker.prototype.postMessage;
      ServiceWorker.prototype.postMessage = function (data, ...args) {
        if (data.type === "ace-ui" && !window.corrupted) {
          window.corrupted = true;
          data.text = data.text.replace(/(":")([A-Za-z])/, (_, prefix, c) => prefix + (c === "a" ? "b" : "a"));
        }
        return post.call(this, data, ...args);
      };
    });
    await fault.goto((await issue()).pair_url, { waitUntil: "commit" });
    await fault.click("#pasteInvite .primary");
    await fault.waitForSelector("#peerDialog[open]");
    assert.match(await fault.innerText("#peerError"), /failed verification/);
    assert.ok(await fault.isHidden("#androidHelp"));
    assert.equal(await fault.locator("#draft").count(), 0);
    assert.equal(await fault.evaluate(async () => (await caches.keys()).some(k => k.startsWith("ace-ui-"))), false);
    assert.equal((await devicesList()).length, 2);
    await fault.click("#retryPeer");
    await live(fault);
    assert.equal((await devicesList()).length, 2);
    console.log("PASS one-byte change on first transfer blocked before caching or running UI, retry used the saved device");
  } finally {
    await isolated.close();
  }
};
