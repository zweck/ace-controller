// Run with isolated ACE homes and network, an existing trusted HTTPS chain
// and a test name that resolves to ACE_TEST_IP for Chromium and the daemon.
const assert = require("node:assert/strict");
const { spawn, spawnSync } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const net = require("node:net");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium, devices } = require("playwright");
const name = process.env.ACE_TEST_HOST, ip = process.env.ACE_TEST_IP || "10.21.53.1";
const chain = process.env.ACE_TEST_CERT, pem = process.env.ACE_TEST_KEY;
assert.ok(name && chain && pem, "Supply ACE_TEST_HOST, ACE_TEST_CERT and ACE_TEST_KEY");
const dir = mkdtempSync(join(tmpdir(), "ace-link-"));
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const webBin = process.env.ACE_TEST_WEB || "./target/debug/ace-web";
const env = { HOME: dir, ACE_HOME: dir + "/home", PATH: dir + ":" + process.env.PATH,
  ACE_NO_VOICE_DISCOVERY: "1", ACE_NO_DESKTOP_NOTIFY: "1" };
let host, service, browser, admin, origin, port, page;
const errors = [], sent = [], sockets = [];
const live = (tab) => tab.waitForSelector('#connection[data-state="live"]', { timeout: 30000 });
const api = (path, init) => fetch(admin + "/api/" + path, init);
async function freePort(address) {
  const server = net.createServer().listen(0, address);
  await once(server, "listening");
  const port = server.address().port;
  server.close();
  return port;
}
async function until(check, label) {
  for (let i = 0; i < 160; i++) {
    if (await check()) return;
    await pause(100);
  }
  throw Error("Timed out waiting for " + label);
}
async function stop(proc) {
  if (proc?.exitCode === null && proc.signalCode === null) {
    proc.kill();
    await once(proc, "exit");
  }
}
function watch(tab) {
  tab.on("pageerror", (e) => { errors.push(e.message); console.error(e.message); });
  tab.setDefaultTimeout(12000);
}
async function startService() {
  service = spawn(webBin, [], { env: {
    HOME: dir, ACE_WEB_BIND: ip + ":" + port, ACE_WEB_HOST: name,
    ACE_WEB_CERT: chain, ACE_WEB_KEY: pem,
  }, stdio: ["ignore", "ignore", "inherit"] });
  await until(async () => {
    assert.equal(service.exitCode, null);
    return (await fetch(origin + "/").catch(() => null))?.ok;
  }, "HTTPS server");
}
async function startHost() {
  host = spawn(bin, ["daemon", "--host", "127.0.0.1", "--port", new URL(admin).port,
    "--workspace", dir, "--no-qr"], {
    env: { ...env, ACE_WEB_ORIGIN: origin }, stdio: ["ignore", "ignore", "inherit"],
  });
  await registered();
}
async function registered() {
  await until(async () => {
    assert.equal(host.exitCode, null);
    return (await api("pwa/link").then((r) => r.json()).catch(() => null))?.online;
  }, "outbound WSS");
}
async function run() {
  mkdirSync(env.ACE_HOME, { mode: 0o700 });
  writeFileSync(dir + "/fixture", "#!/bin/sh\necho web-fixture-reply\n", { mode: 0o700 });
  writeFileSync(env.ACE_HOME + "/providers.json", JSON.stringify({
    fixture: { provider: "custom", label: "Test", command: ["fixture"] },
  }));
  port = await freePort(ip);
  origin = "https://" + name + ":" + port;
  admin = "http://127.0.0.1:" + await freePort("127.0.0.1");
  await startService();
  await startHost();
  for (const path of ["/api/session", "/api/chats", "/api/devices", "/api/pwa/link", "/api/health", "/ws"]) {
    assert.equal((await fetch(origin + path)).status, 404);
  }
  assert.equal((await api("pwa/link", { method: "POST", headers: { Origin: origin } })).status, 403);
  assert.equal((await fetch(origin + "/signal", { method: "POST", headers: { Origin: admin } })).status, 403);
  assert.equal((await fetch(origin + "/signal", { method: "POST" })).status, 403);
  console.log("PASS HTTPS, outbound WSS, origin restrictions and separation from host APIs");
  browser = await chromium.launchPersistentContext(dir + "/chromium", {
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox", "--no-proxy-server", "--host-resolver-rules=MAP " + name + " " + ip],
    ...devices["Pixel 7"],
  });
  const desktop = await browser.newPage();
  watch(desktop);
  await desktop.setViewportSize({ width: 1280, height: 960 });
  await desktop.goto(admin + "/?setup=web");
  await live(desktop);
  await desktop.waitForSelector("#webInvite:visible");
  assert.equal(await desktop.innerText("#webStatus"), "Signalling ready");
  assert.equal(await desktop.innerText("#webNetwork"), "Automatic UDP · First local address " + ip);
  await desktop.click("#webTrouble summary");
  assert.match(await desktop.innerText("#webTrouble"), /Nearby devices/);
  assert.match(await desktop.innerText("#webTrouble"), /LAN-only mode/);
  await desktop.click("#webTrouble summary");
  console.log("PASS desktop shows the preferred LAN address, UDP mode and troubleshooting steps");
  if (process.argv.includes("--offline")) {
    await require("./web-link-offline.cjs")({
      admin, origin, api, browser, watch, live, registered,
      stopService: () => stop(service), startService, stopHost: () => stop(host), startHost,
    });
    assert.deepEqual(errors, []);
    return;
  }
  if (process.argv.includes("--delivery")) {
    await require("./web-link-delivery.cjs")({ admin, origin, api, browser, watch, live });
    assert.deepEqual(errors, []);
    return;
  }
  if (process.argv.includes("--security")) {
    await require("./web-link-security.cjs")({
      admin, origin, api, browser, desktop, dir, env, watch, live,
      stopService: () => stop(service), startService, registered,
    });
    assert.deepEqual(errors, []);
    return;
  }
  const response = desktop.waitForResponse((r) => r.url() === admin + "/api/pwa/link" && r.request().method() === "POST");
  await desktop.click("#webInvite");
  const pair = await (await response).json();
  assert.ok(pair.pair_url.startsWith(origin + "/#ace-v1="));
  assert.ok(Date.parse(pair.expires_at) - Date.now() <= 300000);
  const qr = await desktop.locator("#webCode").screenshot();
  const decode = spawnSync("zbarimg", ["--quiet", "--raw", "-"], { input: qr, encoding: "utf8" });
  if (decode.error?.code !== "ENOENT") assert.ok(decode.stdout.trim() === pair.pair_url, "QR did not decode");
  await desktop.click("#webHide");
  assert.equal(await desktop.locator("#webCode svg").count(), 0);
  console.log("PASS desktop QR and one-time fragment");
  page = await browser.newPage();
  watch(page);
  page.on("request", (r) => sent.push({ url: r.url(), body: r.postData(), headers: r.headers() }));
  page.on("websocket", (ws) => sockets.push(ws.url()));
  await page.addInitScript(() => {
    const create = RTCPeerConnection.prototype.createDataChannel;
    RTCPeerConnection.prototype.createDataChannel = function(...args) {
      window.peer = this;
      window.channel = create.apply(this, args);
      return window.channel;
    };
  });
  await page.goto(pair.pair_url, { waitUntil: "commit" });
  await page.waitForSelector("#pairDialog[open]");
  assert.equal(page.url(), origin + "/");
  assert.deepEqual(await (await api("devices")).json(), []);
  if (process.env.ACE_SHOTS) await page.screenshot({ path: join(process.env.ACE_SHOTS, "pair.png") });
  await page.click("#pasteInvite .primary");
  await live(page);
  assert.equal(await page.textContent("#connLabel"), "P2P");
  await page.waitForSelector("#installDialog[open]");
  await page.click("#installDialog [data-close]");
  console.log("PASS direct connection and first-run install guide");
  const rows = async () => (await api("devices")).json();
  assert.equal((await rows()).length, 1);
  await page.waitForFunction(() => !!navigator.serviceWorker.controller);
  const cdp = await browser.newCDPSession(page);
  const result = await cdp.send("Page.getInstallabilityErrors");
  assert.deepEqual(result.installabilityErrors, []);
  assert.deepEqual(await browser.cookies(origin), []);
  const info = await page.evaluate(async () => {
    const req = indexedDB.open("ace-web-device-v1");
    const db = await new Promise((resolve) => { req.onsuccess = () => resolve(req.result); });
    const read = db.transaction("pairings").objectStore("pairings").get("current");
    const entry = await new Promise((resolve) => { read.onsuccess = () => resolve(read.result); });
    db.close();
    const paths = (await Promise.all((await caches.keys()).map(async (k) =>
      (await (await caches.open(k)).keys()).map((r) => new URL(r.url).pathname)))).flat();
    return [entry.kind, entry.secret.extractable, entry.secret.algorithm.name, paths];
  });
  assert.deepEqual(info.slice(0, 3), ["device", false, "HKDF"]);
  assert.ok(info[3].includes("/web-link.js") && info[3].includes("/")
      && info[3].every((p) => !p.startsWith("/api") && !p.startsWith("/signal")));
  assert.ok(await page.evaluate((key) => !JSON.stringify([localStorage, sessionStorage]).includes(key), pair.token));
  console.log("PASS Chromium installability, protected browser key and static-only service worker cache");
  const first = sent.filter((r) => r.body).map((r) => JSON.parse(r.body)).find((r) => r.packet);
  assert.equal(first.packet.kind, "invite");
  const post = (body) => fetch(origin + "/signal", {
    method: "POST", body: JSON.stringify(body), headers: { "Content-Type": "application/json", Origin: origin },
  });
  assert.equal((await post(first)).status, 401);
  const altered = structuredClone(first);
  altered.packet.request = "8".repeat(32);
  assert.equal((await post(altered)).status, 401);
  altered.packet.body = "0".repeat(100);
  assert.equal((await post(altered)).status, 401);
  const again = await browser.newPage();
  watch(again);
  await again.goto(pair.pair_url, { waitUntil: "commit" });
  await again.click("#pasteInvite .primary");
  await again.waitForSelector("#peerDialog[open]");
  assert.match(await again.innerText("#peerError"), /expired or was used/);
  assert.ok(await again.isHidden("#androidHelp"));
  await again.close();
  assert.equal((await rows()).length, 1);
  console.log("PASS reused QR, forged ciphertext, altered request identity and replay all rejected");
  const rpc = (path, body, method = body ? "POST" : "GET") => page.evaluate(async ([path, body, method]) =>
    (await import("/peer.js")).peerCall(path, body, method, { timeoutMs: 4000 }), [path, body, method]);
  for (const path of ["devices", "pwa/link", "internet", "pair", "session"]) assert.equal((await rpc(path)).status, 404);
  for (const path of ["metrics", "chats/permissions", "loops", "workspaces", "chats"]) assert.equal((await rpc(path)).status, 200);
  const target = { provider: "custom", launcher: "fixture" };
  const chat = (await rpc("chats", { ...target, completion_check: false })).body;
  assert.ok(chat?.id);
  await page.evaluate(async (id) => (await import("/web-link.js")).storage.setItem("ace.active", id), chat.id);
  await page.reload();
  await live(page);
  await page.waitForFunction(() => !document.getElementById("attachBtn").disabled);
  const secretText = "Local WebRTC test message";
  await page.fill("#draft", secretText);
  await page.click("#send");
  await page.locator("#messages").getByText("web-fixture-reply", { exact: true }).first().waitFor();
  const conversation = await (await api("chats/" + chat.id + "/messages")).json();
  assert.ok(JSON.stringify(conversation).includes(secretText));
  if (process.env.ACE_SHOTS) await page.screenshot({ path: join(process.env.ACE_SHOTS, "chat.png") });
  const draft = "Keep this unsent draft";
  await page.fill("#draft", draft);
  assert.equal((await rows()).length, 1);
  assert.ok(await page.evaluate(async () => (await indexedDB.databases()).every((d) => d.name !== "ace-local-cache-v1")));
  assert.ok(sent.every((r) => new URL(r.url).origin === origin && !new URL(r.url).pathname.startsWith("/api/")));
  assert.ok(sent.filter((r) => r.body).every((r) => r.url === origin + "/signal"));
  assert.deepEqual(sockets, []);
  for (const text of [secretText, draft, pair.token, "web-fixture-reply", "a=fingerprint", "v=0", "ice-ufrag", "candidate:"]) {
    assert.ok(!JSON.stringify(sent).includes(text), "Private data in requests");
  }
  console.log("PASS UI send and streamed reply, data-channel controls, no browser WebSocket or plaintext signaling");
  const alteredAnswer = await browser.newPage();
  watch(alteredAnswer);
  await alteredAnswer.addInitScript(() => {
    const fetch = window.fetch;
    window.fetch = async (url, init) => {
      const response = await fetch(url, init);
      if (url === "/signal" && JSON.parse(init.body).packet && response.ok) {
        const { answer } = await response.json();
        window.tampered = true;
        return Response.json({ answer: (answer.startsWith("a") ? "b" : "a") + answer.slice(1) });
      }
      return response;
    };
    const original = RTCPeerConnection.prototype.setRemoteDescription;
    RTCPeerConnection.prototype.setRemoteDescription = function(...args) {
      window.accepted = true;
      return original.apply(this, args);
    };
  });
  await alteredAnswer.goto(origin);
  await alteredAnswer.waitForSelector("#peerDialog[open]");
  assert.ok(await alteredAnswer.evaluate(() => window.tampered && !window.accepted));
  await alteredAnswer.close();
  console.log("PASS modified host answer rejected before applying the remote fingerprint");
  await stop(service);
  assert.equal((await rpc("chats")).status, 200);
  await startService();
  await registered();
  await page.evaluate(() => { window.previous = window.channel; window.channel.close(); });
  await page.waitForFunction(() => window.previous !== window.channel && window.channel.readyState === "open");
  await live(page);
  assert.equal(await page.inputValue("#draft"), draft);
  console.log("PASS live chat survives signaling outage and the client reconnects after data-channel loss");
  await page.evaluate(() => { window.previous = window.channel; });
  await stop(host);
  await startHost();
  await page.waitForFunction(() => window.previous !== window.channel && window.channel.readyState === "open"
    && document.getElementById("connection").dataset.state === "live", null, { timeout: 30000 });
  assert.equal((await rpc("metrics")).status, 200);
  await live(page);
  assert.equal(await page.inputValue("#draft"), draft);
  assert.equal((await rows()).length, 1);
  assert.equal((await post(first)).status, 401);
  console.log("PASS host restart, durable pairing and rejection of prior-epoch traffic");
  await browser.setOffline(true);
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.waitForSelector("#webOffline:visible");
  assert.equal(await page.locator("dialog[open]").count(), 0);
  assert.equal(await page.inputValue("#draft"), draft);
  assert.ok(!(await page.innerText("#messages")).includes(secretText));
  const edited = draft + " with changes made offline";
  await page.fill("#draft", edited);
  assert.ok(await page.isDisabled("#send"));
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.waitForSelector("#webOffline:visible");
  assert.equal(await page.inputValue("#draft"), edited);
  await browser.setOffline(false);
  await live(page);
  await page.waitForSelector("#send:enabled");
  assert.ok(await page.isHidden("#webOffline"));
  assert.equal(await page.inputValue("#draft"), edited);
  assert.ok(await page.evaluate(async id => (await import("/web-link.js")).storage.getItem("ace.active") === id, chat.id));
  assert.ok(!JSON.stringify(await (await api("chats/" + chat.id + "/messages")).json()).includes(edited));
  console.log("PASS browser offline, edited draft restored to the same chat across reload, automatic recovery without submission");
  const device = (await rows())[0];
  assert.equal((await api("devices/" + device.id, { method: "DELETE" })).status, 204);
  await page.waitForFunction(() => window.channel?.readyState !== "open", null, { timeout: 20000 });
  await page.waitForFunction(() => document.getElementById("peerError").textContent.includes("revoked"), null, { timeout: 25000 });
  assert.deepEqual(await rows(), []);
  assert.ok(await page.evaluate(() => !Object.keys(localStorage).some(k => k.startsWith("ace.web."))));
  // Authenticated denial erases the unusable key. No further action is required.
  await page.reload();
  await page.waitForSelector("#pairDialog[open]");
  assert.deepEqual(await rows(), []);
  await page.fill("#pairInput", "https://other.invalid/" + new URL(pair.pair_url).hash);
  await page.click("#pasteInvite .primary");
  assert.match(await page.textContent("#pairIssue"), /fresh HTTPS link/);
  assert.equal(await page.inputValue("#pairInput"), "");
  const fresh = await (await api("pwa/link", { method: "POST", headers: { Origin: admin } })).json();
  await page.fill("#pairInput", fresh.pair_url);
  await page.click("#pasteInvite .primary");
  await live(page);
  await page.waitForFunction(() => !document.getElementById("attachBtn").disabled);
  assert.equal(await page.inputValue("#draft"), "");
  assert.ok((await rows())[0].id !== device.id);
  assert.deepEqual(errors, []);
  console.log("PASS device revocation closes the channel, blocks renegotiation and allows fresh pairing");

}
run().catch(async (e) => {
  console.error(String(e.stack).replace(/#ace-v1=[a-f0-9.]+/ig, "#[private]"));
  if (page) console.error(await page.evaluate(() => [
    document.querySelector("#connLabel").textContent, document.querySelector("#peerError").textContent,
    window.peer?.connectionState, window.channel?.readyState,
  ]).catch(() => "page closed"));
  process.exitCode = 1;
}).finally(async () => {
  await browser?.close();
  await stop(host);
  await stop(service);
  rmSync(dir, { recursive: true, force: true });
});
