// Extra checks for tests/web-link.sh. All data and browser profiles are disposable.
const assert = require("node:assert/strict");
const { writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { devices } = require("playwright");

module.exports = async function security({
  admin, origin, api, browser, desktop, dir, watch, live, stopService, startService, registered,
}) {
  const rows = async () => (await api("devices")).json();
  const cancel = (code, from = admin) => api("pwa/link", {
    method: "DELETE", headers: { Origin: from, "Content-Type": "application/json" }, body: JSON.stringify({ code }),
  });
  const revoke = async (row) => assert.equal((await api("devices/" + row.id, { method: "DELETE" })).status, 204);
  async function issue() {
    const response = desktop.waitForResponse(r => r.url() === admin + "/api/pwa/link" && r.request().method() === "POST");
    await desktop.click("#webInvite");
    const pair = await (await response).json();
    await desktop.waitForSelector("#webCode svg");
    return pair;
  }
  async function open(pair, init, context = browser) {
    const tab = await context.newPage();
    watch(tab);
    if (init) await tab.addInitScript(init);
    await tab.goto(pair?.pair_url || origin, { waitUntil: "commit" });
    if (pair) await tab.click("#pasteInvite .primary");
    return tab;
  }
  async function connected(pair, init) {
    const tab = await open(pair, init);
    await live(tab);
    await tab.waitForFunction(() => !!navigator.serviceWorker.controller);
    return tab;
  }
  const record = tab => tab.evaluate(async () => {
    const request = req => new Promise((ok, fail) => {
      req.onsuccess = () => ok(req.result);
      req.onerror = () => fail(req.error);
    });
    const db = await request(indexedDB.open("ace-web-device-v1"));
    const saved = await request(db.transaction("pairings").objectStore("pairings").get("current"));
    db.close();
    return saved?.secret ? saved.scope : null;
  });
  const rpc = (tab, path = "metrics", body) => tab.evaluate(async ([path, body]) =>
    (await import("/peer.js")).peerCall(path, body, body ? "POST" : "GET", { timeoutMs: 4000 }), [path, body]);
  const ended = tab => tab.waitForFunction(() => document.querySelector("#peerDialog[open] h2")?.textContent === "Pairing ended",
    null, { timeout: 32000 });
  async function rejected(pair, context = browser) {
    const tab = await open(pair, null, context);
    await tab.waitForSelector("#peerDialog[open]");
    assert.match(await tab.innerText("#peerError"), /expired or was used/);
    assert.equal(await record(tab), null);
    await tab.close();
  }
  const seedData = tab => tab.evaluate(async () => {
    const { storage } = await import("/web-link.js");
    storage.setItem("ace.retry.fixture", "pending message");
    storage.setItem("ace.genui.picked.fixture", "private decision");
    storage.setItem("ace.draft.fixture", "unsent note");
    localStorage.setItem("unrelated.preference", "preserve");
  });
  async function erased(tab, old) {
    assert.ok(await tab.evaluate(old => localStorage.getItem("unrelated.preference") === "preserve" &&
      !Object.keys(localStorage).some(k => k.startsWith("ace.web." + old + ".")), old));
  }

  for (const path of ["/", "/index.html", "/?setup=web", "/another/setup/path"]) {
    const res = await fetch(admin + path);
    assert.equal(res.status, 200);
    assert.match(res.headers.get("content-security-policy"), /frame-ancestors 'none'/);
    assert.equal(res.headers.get("x-frame-options"), "DENY");
  }
  const preview = await fetch(admin + "/preview-runner.html");
  assert.match(preview.headers.get("content-security-policy"), /frame-ancestors 'self'; sandbox allow-scripts/);
  assert.equal(preview.headers.get("x-frame-options"), null);
  // The dashboard must refuse even a same-origin embedding.
  assert.equal(await desktop.evaluate(async () => {
    const frame = document.createElement("iframe");
    frame.src = "/?setup=web";
    const loaded = new Promise(ok => { frame.onload = ok; });
    document.body.append(frame);
    await loaded;
    const blocked = !frame.contentDocument?.querySelector("#webCard");
    frame.remove();
    return blocked;
  }), true);
  console.log("PASS dashboard and fallback headers, blocked browser framing, sandbox preserved");

  const first = await issue(), current = await issue();
  assert.notEqual(first.code, current.code);
  assert.equal((await cancel(current.code, origin)).status, 403);
  assert.equal((await (await cancel(first.code)).json()).cancelled, false);
  const phone = await connected(current);
  const old = await record(phone);
  await seedData(phone);
  const sibling = await connected();
  assert.equal((await rpc(sibling)).status, 200);
  await revoke((await rows())[0]);
  await Promise.all([ended(phone), ended(sibling)]);
  assert.equal(await record(phone), null);
  await erased(phone, old);
  assert.deepEqual(await rows(), []);
  await phone.close();
  await sibling.close();
  const clean = await browser.browser().newContext(devices["Pixel 7"]);
  try { await rejected(first, clean); } finally { await clean.close(); }
  assert.deepEqual(await rows(), []);
  console.log("PASS two-tab revocation clears key and data, replaced QR rejected by an independent profile");

  const removed = await issue();
  await desktop.click("#webHide");
  await desktop.reload();
  await desktop.waitForSelector("#webCancel:visible");
  await stopService();
  await desktop.click("#webCancel");
  await desktop.getByText("Code cancelled.", { exact: true }).waitFor();
  await startService();
  await registered();
  await rejected(removed);
  console.log("PASS offline cancellation of a hidden code after dashboard reload, stale and cross-origin cancellation rejected");

  const failed = await issue();
  const fault = await open(failed, () => {
    const original = IDBObjectStore.prototype.put;
    IDBObjectStore.prototype.put = function (...args) {
      if (this.name !== "pairings") return original.apply(this, args);
      window.failedWrite = this.transaction.durability;
      this.transaction.abort();
    };
  });
  await fault.waitForSelector("#peerDialog[open]");
  assert.match(await fault.innerText("#peerError"), /storage.*new code/);
  assert.equal(await fault.evaluate(() => window.failedWrite), "strict");
  assert.equal(await record(fault), null);
  assert.ok(await fault.isHidden("#retryPeer"));
  await fault.close();
  await rejected(failed);
  assert.deepEqual(await rows(), []);
  console.log("PASS aborted credential write leaves zero devices, no saved key, no blind retry and a spent QR");

  for (const action of ["cancel", "replace"]) {
    const issued = await issue();
    const waiting = await open(issued, () => {
      const send = RTCDataChannel.prototype.send;
      const create = RTCPeerConnection.prototype.createDataChannel;
      window.types = [];
      RTCPeerConnection.prototype.createDataChannel = function (...args) {
        const channel = create.apply(this, args);
        channel.addEventListener("message", e => window.types.push(JSON.parse(new TextDecoder().decode(e.data)).type));
        return channel;
      };
      RTCDataChannel.prototype.send = function (data) {
        if (new TextDecoder().decode(data).includes('"web_stored"')) {
          window.confirmSave = () => send.call(this, data);
          return;
        }
        send.call(this, data);
      };
    });
    await waiting.waitForFunction(() => !!window.confirmSave);
    await pause(2200); // longer than a normal host telemetry interval
    assert.deepEqual(await waiting.evaluate(() => window.types), ["web_provisional"]);
    assert.deepEqual(await rows(), []);
    if (action === "cancel") {
      await desktop.reload();
      await desktop.click("#webCancel");
      await desktop.getByText("Code cancelled.", { exact: true }).waitFor();
    } else await issue();
    await waiting.evaluate(() => window.confirmSave());
    await pause(350);
    assert.deepEqual(await rows(), []);
    await waiting.reload();
    await ended(waiting);
    assert.equal(await record(waiting), null);
    await waiting.close();
    console.log("PASS " + action + " during enrolment rejects a late storage receipt, no host events before confirmation");
  }

  const tab = await connected(await issue());
  const scope = await record(tab);
  await seedData(tab);
  const active = await connected();
  const fresh = await connected(await issue());
  await Promise.all([ended(tab), ended(active)]);
  await erased(fresh, scope);
  assert.notEqual(await record(fresh), scope);
  assert.equal((await rpc(fresh)).status, 200);
  assert.equal((await rows()).length, 2);
  await tab.close();
  await active.close();
  console.log("PASS successful pairing replacement closes old tabs and clears only the retired namespace");

  const currentScope = await record(fresh);
  await seedData(fresh);
  const sleeping = await connected(null, () => {
    // Simulate a suspended document that missed the inter-tab messages.
    Object.defineProperty(window, "BroadcastChannel", { value: undefined });
    window.addEventListener("storage", e => e.stopImmediatePropagation(), true);
  });
  const suspended = await browser.newCDPSession(sleeping);
  await suspended.send("Page.setWebLifecycleState", { state: "frozen" });
  const forget = await connected();
  await stopService();
  await forget.reload({ waitUntil: "domcontentloaded" });
  await forget.waitForSelector("#webOffline:visible");
  assert.equal(await forget.locator("dialog[open]").count(), 0);
  await forget.click("#offlineDetails");
  await forget.waitForSelector("#peerDialog[open]");
  assert.equal(await forget.textContent("#useStandard"), "Change pairing");
  forget.once("dialog", d => d.accept());
  await forget.click("#useStandard");
  await forget.waitForSelector("#pairDialog[open]");
  assert.equal(await record(forget), null);
  await erased(forget, currentScope);
  await ended(fresh);
  await suspended.send("Page.setWebLifecycleState", { state: "active" });
  await sleeping.bringToFront();
  await sleeping.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
  await ended(sleeping);
  const retry = [];
  for (const t of [fresh, sleeping]) t.on("request", r => { if (r.url() === origin + "/signal") retry.push(1); });
  await startService();
  await registered();
  await pause(3500);
  assert.equal(retry.length, 0);
  assert.equal(await record(fresh), null);
  assert.equal((await rows()).length, 2);
  for (const row of await rows()) await revoke(row);
  await Promise.all([fresh.close(), sleeping.close(), forget.close()]);
  console.log("PASS offline forget closes live and suspended tabs, missed notifications handled, no reconnect or draft resurrection");

  // A genuine clarification card must acknowledge submission without retaining
  // the answer in the shared origin, including after browser reload.
  const fixture = { kind: "clarify", title: "Fixture", questions: [{ id: "note", label: "Note", type: "text" }] };
  const fence = String.fromCharCode(96).repeat(3);
  writeFileSync(dir + "/fixture", "#!/bin/sh\ncat <<'REPLY'\n" + fence + "ace-ui\n" +
    JSON.stringify(fixture) + "\n" + fence + "\nREPLY\n", { mode: 0o700 });
  const answers = await connected(await issue());
  const chat = (await rpc(answers, "chats", { provider: "custom", launcher: "fixture", completion_check: false })).body;
  const saved = await record(answers);
  const answer = "confidential free-text test answer";
  await answers.evaluate(async id => {
    const { storage } = await import("/web-link.js");
    storage.setItem("ace.active", id);
    storage.setItem("ace.genui.answered.old", "old response");
    localStorage.setItem("ace.web." + "f".repeat(32) + ".ace.draft.old", "orphan draft");
  }, chat.id);
  await answers.reload();
  await live(answers);
  await answers.waitForFunction(() => !document.getElementById("attachBtn").disabled);
  await answers.fill("#draft", "Ask the fixture");
  await answers.click("#send");
  await answers.locator(".genui-clarify .genui-input").first().fill(answer);
  await answers.locator(".genui-clarify .genui-primary").first().click();
  await answers.getByText("Answer submitted.", { exact: true }).first().waitFor();
  const history = await (await api("chats/" + chat.id + "/messages")).json();
  assert.ok(JSON.stringify(history).includes(answer));
  assert.ok(await answers.evaluate(answer => {
    const all = JSON.stringify([localStorage, sessionStorage]);
    return ![answer, "old response", "orphan draft"].some(text => all.includes(text)) &&
      Object.entries(localStorage).filter(([key, value]) =>
        key.includes("ace.genui.answered.") && value === "Answer submitted.").length === 2;
  }, answer));
  await answers.fill("#draft", "real unsent draft");
  assert.ok(await answers.evaluate(() => Object.values(localStorage).includes("real unsent draft")));
  await seedData(answers);
  await revoke((await rows())[0]);
  await ended(answers);
  assert.equal(await record(answers), null);
  await erased(answers, saved);
  await answers.click("#useStandard");
  await answers.waitForSelector("#pairDialog[open]");
  await erased(answers, saved);
  await answers.close();
  console.log("PASS submitted clarification reaches host, only acknowledgement stored, legacy text and real draft cleared");
};
