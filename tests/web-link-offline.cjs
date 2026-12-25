// Run against real WebRTC peers in the private web-link.sh test network.
const assert = require("node:assert/strict");
const { join } = require("node:path");

module.exports = async function offline({
  admin, origin, api, browser, watch, live, registered, stopService, startService, stopHost, startHost,
}) {
  const page = await browser.newPage();
  watch(page);
  const shot = async name => {
    if (process.env.ACE_SHOTS)
      await page.screenshot({ path: join(process.env.ACE_SHOTS, name + ".png"), scale: "css", animations: "disabled" });
  };
  const devices = async () => (await (await api("devices")).json()).map(row => row.id);
  const ready = async () => {
    await live(page);
    await page.waitForSelector("#attachBtn:enabled");
    assert.ok(await page.isHidden("#webOffline"));
    assert.equal(await page.getAttribute("#draft", "aria-describedby"), null);
    assert.ok(await page.isEnabled("#prismStage"));
    assert.equal(await page.locator("dialog[open]").count(), 0);
  };
  const offline = async () => {
    await page.waitForSelector("#webOffline:visible");
    assert.equal(await page.textContent("#connLabel"), "Offline");
    assert.equal(await page.locator("dialog[open]").count(), 0);
    assert.ok(await page.isEditable("#draft"));
    assert.equal(await page.getAttribute("#draft", "aria-describedby"), "webOfflineStatus");
    for (const id of ["send", "attachBtn", "composerOptionsBtn", "prismStage"]) assert.ok(await page.isDisabled("#" + id));
    assert.ok(!/Failed to fetch|Install a coding agent/.test(await page.innerText("body")));
  };
  const draft = "Review the pairing screen on a narrow display.";
  const packets = [];
  page.on("request", req => { if (req.url() === origin + "/signal") packets.push(req.postData()); });
  await page.addInitScript(() => {
    const send = RTCDataChannel.prototype.send;
    window.calls = [];
    RTCDataChannel.prototype.send = function (data) {
      const { path, method } = JSON.parse(new TextDecoder().decode(data));
      if (path) window.calls.push({ path, method });
      send.call(this, data);
    };
    const create = RTCPeerConnection.prototype.createDataChannel;
    RTCPeerConnection.prototype.createDataChannel = function (...args) {
      return window.dc = create.apply(this, args);
    };
  });
  const pair = await (await api("pwa/link", { method: "POST", headers: { Origin: admin } })).json();
  await page.goto(pair.pair_url, { waitUntil: "commit" });
  await page.click("#pasteInvite .primary");
  await live(page);
  await page.click("#installDialog [data-close]");
  await ready();
  const grant = await devices();
  assert.equal(grant.length, 1);
  await page.fill("#draft", "Review the pairing screen");
  await stopService();
  // An outage of the signalling service alone must leave an open channel usable.
  const readChats = () => page.evaluate(async () =>
    (await (await import("/peer.js")).peerCall("chats", null, "GET")).status);
  assert.equal(await readChats(), 200);
  await ready();
  await page.evaluate(() => window.dc.close());
  await offline();
  assert.equal(await page.inputValue("#draft"), "Review the pairing screen");
  await page.keyboard.insertText(" on a narrow display.");
  assert.equal(await page.inputValue("#draft"), draft);
  await page.evaluate(() => document.querySelector("#composer").requestSubmit());
  await page.waitForFunction(() => document.querySelector("#peerError").textContent.includes("connection service"));
  await offline();
  assert.equal(await page.inputValue("#draft"), draft);
  assert.ok(await page.evaluate(() => document.activeElement.id === "draft"));
  console.log("PASS live channel survives signal loss, then channel close preserves focus and editing, submission disabled");

  // This reproduces the installed app's cold document with the service down,
  // even though Chromium itself still has a network.
  await page.reload({ waitUntil: "domcontentloaded" });
  await offline();
  assert.ok(await page.evaluate(() => navigator.onLine && !!navigator.serviceWorker.controller));
  assert.equal(await page.inputValue("#draft"), draft);
  assert.equal(await page.getAttribute("#draft", "placeholder"), "Write a draft…");
  assert.ok(await page.isHidden("#workspace"));
  await shot("offline");
  await page.click("#offlineDetails");
  await page.waitForSelector("#peerDialog[open]");
  assert.match(await page.innerText("#peerError"), /connection service/);
  assert.doesNotMatch(await page.innerText("#peerDialog"), /Failed to fetch|UDP/);
  await shot("details");
  await page.click("#closePeerDetails");
  await offline();
  await page.click("#offlineDetails");
  const retry = page.waitForRequest(req => req.url() === origin + "/signal");
  await page.click("#retryPeer");
  await retry;
  await offline();
  console.log("PASS cached launch with service stopped and browser online, optional connection details and manual retry");

  await page.emulateMedia({ colorScheme: "dark" });
  await page.setViewportSize({ width: 344, height: 410 });
  const revised = draft + "\nCheck the keyboard layout too.";
  await page.fill("#draft", revised);
  await page.evaluate(() => document.querySelector("#draft").setSelectionRange(7, 7));
  const nav = await page.evaluate(() => performance.timeOrigin);
  const editing = () => page.evaluate(() => {
    const input = document.querySelector("#draft");
    return document.activeElement === input && input.selectionStart === 7 && input.selectionEnd === 7;
  });
  assert.ok(await page.evaluate(() => ["webOffline", "offlineDetails", "draft", "send"].every(id => {
    const el = document.getElementById(id);
    const r = el.getBoundingClientRect();
    return r.left >= 0 && r.right <= innerWidth && r.top >= 0 && r.bottom <= innerHeight &&
      el.contains(document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2));
  })));
  await shot("compact");
  await page.waitForRequest(req => req.url() === origin + "/signal", { timeout: 20000 });
  await offline();
  assert.ok(await editing());
  assert.ok(await page.evaluate(async revised => {
    const { storage } = await import("/web-link.js");
    return storage.getItem("ace.draft.new." + storage.getItem("ace.workspace")) === revised;
  }, revised));
  console.log("PASS narrow 344 × 410 dark layout, local multiline draft, focus and caret retained through automatic retry");

  const start = Date.now();
  await startService();
  await registered();
  await ready();
  await page.waitForSelector("#send:enabled");
  assert.ok(await editing());
  assert.equal(await page.inputValue("#draft"), revised);
  assert.equal(await page.evaluate(() => performance.timeOrigin), nav);
  assert.equal(await readChats(), 200);
  assert.deepEqual(await devices(), grant);
  assert.ok(await page.evaluate(() => window.calls.every(r => r.path !== "web-ui" && r.method === "GET")));
  assert.ok(packets.length && packets.every(body => !body.includes(draft)));
  assert.deepEqual(await (await api("chats")).json(), []);
  await shot("recovered");
  console.log("PASS automatic WebRTC recovery in", Date.now() - start, "ms, same document and grant, no UI transfer, no write, draft and caret intact");

  // The same UI must handle an online service that cannot reach a host.
  await stopHost();
  await page.reload({ waitUntil: "domcontentloaded" });
  await offline();
  assert.match(await page.textContent("#peerError"), /running on your computer/);
  assert.equal(await page.inputValue("#draft"), revised);
  await startHost();
  await ready();
  await page.waitForSelector("#send:enabled");
  assert.equal(await page.inputValue("#draft"), revised);
  assert.deepEqual(await devices(), grant);
  assert.deepEqual(await (await api("chats")).json(), []);
  console.log("PASS host unavailable with service online, automatic recovery and no chat created");
};
