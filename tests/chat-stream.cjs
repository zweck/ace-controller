// Isolated loopback host, gated Codex fixture and real Chromium. No model calls.
// Inject a same-frame burst at the browser event boundary for reproducible render counts.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-chat-stream-");
const port = process.env.ACE_TEST_PORT || "17945";
const origin = "http://127.0.0.1:" + port;
const target = { provider: "codex", mode: "danger-full-access" };
let browser, host;
const fixture = String.raw`#!/usr/bin/env node
if (process.argv.includes("--version")) process.exit();
const { existsSync, appendFileSync } = require("node:fs");
const task = process.env.ACE_TASK_ID;
const threadId = task || process.env.ACE_CONTEXT_ID, turnId = String(process.pid);
const send = (msg) => console.log(JSON.stringify(msg));
const event = (method, params) => send({method, params: {threadId, turnId, ...params}});
const answer = (text) => event("item/completed", {item:{type:"agentMessage", id:"result", text}});
const done = () => event("turn/completed", {turn:{id:turnId, status:"completed"}});
const gate = (file, fn) => {
  const timer = setInterval(() => {
    if (!existsSync(__dirname + "/" + threadId + file)) return;
    clearInterval(timer);
    fn();
  }, 25);
};
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {method, id, params} = JSON.parse(line);
  if (method === "initialize") send({id, result:{}});
  if (method === "thread/start") send({id, result:{
    thread:{id:threadId}, approvalPolicy:"never",
    sandbox:{type: params.sandbox === "danger-full-access" ? "dangerFullAccess" : "workspaceWrite"}
  }});
  if (method === "turn/start") {
    send({id, result:{turn:{id:turnId}}});
    if (task) {
      event("item/started", {item:{type:"commandExecution", id:"build"}});
      event("item/agentMessage/delta", {itemId:"progress", delta:"Working."});
      gate(".resume", () => event("item/agentMessage/delta", {itemId:"progress", delta:" Resumed 🛠️."}));
    } else {
      answer("Main chat ready.");
      done();
    }
  }
  if (method === "turn/steer") {
    appendFileSync(__dirname + "/" + task + ".updates", params.input[0].text + "\n");
    gate(".accept", () => {
      send({id, result:{turnId}});
      event("item/agentMessage/delta", {itemId:"result", delta:"Applying "});
      gate(".finish", () => {
        answer("Applying the latest change. Used teal.");
        done();
      });
    });
  }
});
`;

async function api(path, data) {
  const res = await fetch(origin + "/api/" + path, {
    method: data ? "POST" : "GET", headers: {"Content-Type":"application/json"},
    body: JSON.stringify(data),
  });
  if (!res.ok) throw Error(path + " " + await res.text());
  return res.json();
}

async function delivery(width) {
  const page = await browser.newPage({viewport:{width, height:780}, hasTouch:width < 500,
    colorScheme:width < 500 ? "dark" : "light", serviceWorkers:"block"});
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.addInitScript(t => localStorage.setItem("ace.target", JSON.stringify(t)), target);
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  const create = Promise.withResolvers(), post = Promise.withResolvers(), history = Promise.withResolvers();
  const reject = Promise.withResolvers();
  const attempts = [];
  await page.route(origin + "/api/chats", async route => {
    if (route.request().method() === "POST") await create.promise;
    await route.continue();
  });
  await page.route(/\/api\/chats\/[^/]+\/messages$/, async route => {
    if (route.request().method() === "POST") {
      attempts.push(route.request().postDataJSON());
      if (attempts.length === 1) await post.promise;
      if (attempts.length === 2) {
        await reject.promise;
        return route.fulfill({status:429, json:{error:"Task limit reached"}});
      }
      if (attempts.length === 3) return route.abort("failed");
    } else await history.promise;
    await route.continue();
  });
  const prompt = "What is the menu for?";
  await page.fill("#draft", prompt);
  const initial = await page.evaluate(() => {
    const start = performance.now();
    document.querySelector("#send").click();
    const row = window.firstBubble = document.querySelector('#messages article.user[data-status="sending"]');
    return {ms:performance.now()-start, text:row?.querySelector(".message-body").textContent};
  });
  assert.equal(initial.text, prompt, "waited for chat creation to display the message");
  const bubble = page.locator("#messages article.user").filter({hasText:prompt});
  await bubble.getByRole("status").filter({hasText:"Sending…"}).waitFor();
  assert.equal(await page.inputValue("#draft"), "");
  assert(await page.isDisabled("#send"));
  create.resolve();
  await page.waitForFunction(() => localStorage.getItem("ace.active"));
  const next = "Checking another detail";
  await page.fill("#draft", next);
  assert(await page.isDisabled("#send"));
  assert.equal(await bubble.getAttribute("data-status"), "sending");
  const color = () => bubble.locator(".message-body").evaluate(el => getComputedStyle(el).color);
  const pendingColor = await color();
  post.resolve();
  await page.waitForSelector("#send:enabled");
  assert.equal(await bubble.getAttribute("data-status"), "completed", "waited for history after POST receipt");
  assert.equal(await bubble.getAttribute("data-id"), null);
  assert.equal(await bubble.locator(".delivery-status").count(), 0);
  await page.waitForFunction(() => getComputedStyle(window.firstBubble.querySelector(".message-body")).color ===
    getComputedStyle(document.body).color);
  assert.notEqual(await color(), pendingColor);
  history.resolve();
  await page.waitForSelector("#messages article.user[data-id]");
  assert(await bubble.evaluate(row => row === window.firstBubble), "history replaced the local bubble");
  assert.equal(await bubble.count(), 1);
  assert.equal(await page.inputValue("#draft"), next);
  await page.click("#send");
  const pending = page.locator('#messages article.user[data-status="sending"]');
  await pending.filter({hasText:next}).waitFor();
  await page.fill("#draft", "Keep this newer draft");
  reject.resolve();
  await page.locator("#notice").getByRole("button", {name:"Copy original message"}).waitFor();
  assert.equal(await page.inputValue("#draft"), "Keep this newer draft");
  assert.equal(await page.locator("#messages article.user").count(), 1);
  assert.equal(attempts.length, 2);

  // Recreate the storage left if the WebView was reclaimed between the
  // host commit and the receipt. Tapping Send must not replay the turn.
  await page.evaluate(request => {
    const id = localStorage.getItem("ace.active");
    localStorage.setItem("ace.draft." + id, request.text);
    localStorage.setItem("ace.retry." + id, JSON.stringify(request));
  }, attempts[0]);
  await page.reload();
  await bubble.waitFor();
  assert.equal(await page.inputValue("#draft"), prompt);
  await page.click("#send");
  await page.waitForFunction(() => !localStorage.getItem("ace.retry." + localStorage.getItem("ace.active")));
  assert.equal(await page.inputValue("#draft"), "");
  assert.equal(await bubble.count(), 1);
  assert.equal(attempts.length, 2, "reposted a message already saved before reload");

  // Drop the request before it reaches the host. An empty receipt lookup
  // cannot acknowledge it, and a manual retry keeps the original file.
  await page.setInputFiles("#fileUploadInput", {name:"notes.txt", mimeType:"text/plain", buffer:Buffer.from("Draft")});
  await page.waitForSelector("#attachmentBar .att-chip.is-ready");
  await page.fill("#draft", "Read the notes");
  await page.click("#send");
  await pending.locator(".user-file-chip").filter({hasText:"notes.txt"}).waitFor();
  assert(await page.isHidden("#attachmentBar"));
  await page.locator("#notice").filter({hasText:"Couldn’t confirm your message"}).waitFor();
  assert.equal(await page.inputValue("#draft"), "Read the notes");
  assert.equal(await page.locator("#attachmentBar .att-chip.is-ready").count(), 1);
  assert.equal(await page.locator("#messages article.user").count(), 1);
  await page.click("#send");
  await page.locator("#messages article.user[data-id] button.user-file-chip").filter({hasText:"notes.txt"}).waitFor();
  assert.deepEqual(attempts[3], attempts[2]);
  assert.equal(attempts.length, 4);
  assert.deepEqual(errors, []);
  await page.close();
  console.log("PASS", width, "instant first send in", Math.round(initial.ms), "ms, POST before history, newer draft on rejection");
}

async function steering(width) {
  const page = await browser.newPage({viewport:{width, height:780}, hasTouch:width < 500, serviceWorkers:"block"});
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  page.setDefaultTimeout(8000);
  const chat = await api("chats", {...target, title:"Steering", completion_check:false});
  const path = "chats/" + chat.id + "/messages";
  const start = text => api(path, {...target, text, new_task:true, request_id:randomUUID()});
  const [calendar, toolbar] = await Promise.all([start("Build the calendar"), start("Review the toolbar")]);
  await page.addInitScript(id => localStorage.setItem("ace.active", id), chat.id);
  await page.goto(origin);
  await page.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "2");
  const draft = "A separate draft 🦊";
  const change = "Use teal instead";
  await page.fill("#draft", draft);
  const row = page.locator(".task-turn").filter({hasText:"Build the calendar"});
  const adjust = async () => {
    await page.click("#tasksButton");
    await row.locator(".task-adjust").click();
  };
  await adjust();
  assert.equal(await page.inputValue("#draft"), "", "adjustment picked up an unrelated draft");
  await page.fill("#draft", change);
  await page.click("#taskRecipient");
  assert.equal(await page.inputValue("#draft"), draft);
  await adjust();
  assert.equal(await page.inputValue("#draft"), change);
  // Reject the first attempt. On manual retry lose only the HTTP receipt.
  const attempts = [];
  await page.route(origin + "/api/" + path, async route => {
    const req = route.request();
    if (req.method() === "POST" && req.postDataJSON().text === change) {
      attempts.push(req.postDataJSON().request_id);
      if (attempts.length === 1) {
        return route.fulfill({status:429, json:{error:"Task limit reached"}});
      }
      assert((await route.fetch()).ok());
      return route.abort("failed");
    }
    return route.continue();
  });
  const update = page.locator(".delegation-link").filter({hasText:"Update queued"});
  await page.click("#send");
  await page.locator('#notice[data-open="true"]').filter({hasText:"Task limit reached"}).waitFor();
  assert.equal(await page.locator("#messages article.user").filter({hasText:change}).count(), 0);
  await page.waitForSelector("#send:enabled");
  assert.equal(await page.inputValue("#draft"), change);
  await page.click("#taskRecipient");
  assert.equal(await page.inputValue("#draft"), draft);
  await page.fill("#draft", "Any progress?");
  await page.click("#send");
  await page.locator("article.assistant").filter({hasText:"Main chat ready."}).waitFor();
  await page.fill("#draft", draft);
  await adjust();
  await page.click("#send");
  await update.waitFor();
  await page.waitForSelector("#taskRecipient", {state:"hidden"});
  assert.equal(await page.locator('#notice[data-open="true"]').count(), 0);
  assert.equal(attempts.length, 2);
  assert.equal(attempts[0], attempts[1], "unrelated send lost the retry key");
  assert.equal(await page.inputValue("#draft"), draft);
  await page.click("#tasksButton");
  await row.getByText(/Update queued/).waitFor();
  await page.locator(".task-turn").filter({hasText:"Review the toolbar"}).getByText(/Running a command/).waitFor();
  assert(await page.locator("#taskList").evaluate(el => el.scrollWidth <= el.clientWidth));
  await row.locator(".task-link").click();
  writeFileSync(dir + "/" + calendar.task_id + ".accept", "");
  await page.locator("#taskStatus").filter({hasText:"Update accepted"}).waitFor();
  await page.reload();
  await page.locator(".delegation-link").filter({hasText:"Update accepted"}).waitFor();
  assert.equal(await page.inputValue("#draft"), draft);
  writeFileSync(dir + "/" + calendar.task_id + ".finish", "");
  await page.locator("article.assistant").filter({hasText:"Applying the latest change. Used teal."}).waitFor();
  const history = await api(path);
  assert.equal(history.filter(m => m.text === change).length, 1);
  assert.equal(history.find(m => m.text === change).task_id, calendar.task_id);
  assert.equal(history.find(m => m.id === calendar.message_id).status, "adjusted");
  assert.equal(history.find(m => m.id === toolbar.message_id).status, "running");
  assert.equal(history.filter(m => m.text.includes("Used teal.")).length, 1);
  // Steer the other live task directly in the panel. Neither its original
  // goal nor the unrelated main-chat draft should change on acknowledgement.
  await page.click("#tasksButton");
  await page.locator('.task-link[data-task="' + toolbar.task_id + '"]').click();
  await page.fill("#taskDraft", "Keep the toolbar compact");
  await page.click("#taskSend");
  await page.locator("#taskStatus").filter({hasText:"Update queued"}).waitFor();
  await page.locator("#taskFeedback").filter({hasText:"Sent"}).waitFor();
  assert.equal(await page.inputValue("#taskDraft"), "");
  assert.equal(await page.inputValue("#draft"), draft);
  writeFileSync(dir + "/" + toolbar.task_id + ".accept", "");
  await page.locator("#taskStatus").filter({hasText:"Update accepted"}).waitFor();
  assert.equal(await page.innerText("#taskGoal"), "Review the toolbar");
  assert.equal((await api(path)).find(m => m.text === "Keep the toolbar compact").task_id, toolbar.task_id);
  writeFileSync(dir + "/" + toolbar.task_id + ".finish", "");
  await page.locator("#taskStatus").filter({hasText:"Completed"}).waitFor();
  await page.click("#taskBack");
  assert.equal(await page.locator("#taskList .task-link").count(), 2);
  assert.deepEqual(errors, []);
  await page.close();
  console.log("PASS", width, "independent drafts, lost acknowledgement, live receipt and final delivery");
}

async function journey(width) {
  const page = await browser.newPage({ viewport: {width, height: 780}, hasTouch: width < 500, serviceWorkers: "block" });
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  page.setDefaultTimeout(9000);
  const chat = await api("chats", {...target, title:"Concurrent work", completion_check:false});
  const path = "chats/" + chat.id + "/messages";
  const start = text => api(path, {...target, text, new_task:true, request_id:randomUUID()});
  const a = await start("Build the calendar");
  const b = await start("Review the toolbar");
  await page.addInitScript(id => {
    localStorage.setItem("ace.active", id);
    window.WebSocket = class extends WebSocket {
      constructor(...args) { super(...args); if (this.url.endsWith("/ws")) window.socket = this; }
    };
  }, chat.id);
  await page.goto(origin);
  const first = page.locator('.delegation[data-task="' + a.task_id + '"]');
  await first.locator("summary").first().click();
  await first.locator(".progress-output").getByText("Working.", {exact:true}).waitFor();
  const draft = "A separate draft 🦊";
  await page.fill("#draft", draft);
  const metrics = await page.evaluate(async ({chat_id, message_id}) => {
    const {chatEvent} = await import("/chat.js");
    const node = document.querySelector(".delegation[open] .progress-output");
    let paints = 0;
    const observer = new MutationObserver(list => { paints += list.length; });
    observer.observe(node, {childList:true});
    const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
    await frame();
    const start = performance.now();
    let expected = "Working.";
    for (let i = 0; i < 120; i++) {
      const text = " **Step " + i + "** 🛠️\n";
      const evt = {type:"chat_delta", chat_id, message_id, text, offset:expected.length};
      chatEvent(evt);
      chatEvent(evt); // Replay a duplicate chunk.
      expected += text;
    }
    const handlerMs = performance.now() - start;
    await frame();
    await frame();
    observer.disconnect();
    return { handlerMs, frameMs:performance.now()-start, paints, steps:node.querySelectorAll("strong").length };
  }, {chat_id:chat.id, message_id:a.message_id});
  console.log(width, metrics);
  assert.equal(metrics.steps, 120);
  assert.equal(await page.inputValue("#draft"), draft);
  assert.ok(metrics.paints <= 2, "redrew an open task for every delta");
  const reading = await first.locator(".progress-body").evaluate(async (panel, {chat_id, message_id}) => {
    const {chatEvent} = await import("/chat.js");
    const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
    const tail = " **Step 119** 🛠️\n";
    const prefix = "Working." + Array.from({length:119}, (_, i) => " **Step " + i + "** 🛠️\n").join("");
    const end = panel.scrollHeight - panel.clientHeight;
    panel.scrollTop = end - 24;
    await frame();
    const before = panel.scrollTop;
    // A partially overlapping replay must append just its new UTF-16 suffix.
    chatEvent({type:"chat_delta", chat_id, message_id, text:tail + "**Step 120**", offset:prefix.length});
    await frame();
    return {before, after:panel.scrollTop, steps:panel.querySelectorAll("strong").length};
  }, {chat_id:chat.id, message_id:a.message_id});
  console.log(width, reading);
  assert.equal(reading.steps, 121);
  assert.ok(reading.before > 0);

  // Lose a real worker update. Replay its tail while the host snapshot is
  // in flight, on a link slower than the gap recovery timer.
  const second = page.locator('.delegation[data-task="' + b.task_id + '"]');
  await second.locator("summary").first().click();
  const output = second.locator(".progress-output");
  await output.getByText("Working.", {exact:true}).waitFor();
  await page.evaluate(() => window.socket.close());
  await page.waitForSelector('#connection[data-state=offline]', {state:"attached"});
  writeFileSync(dir + "/" + b.task_id + ".resume", "");
  const resumed = "Working. Resumed 🛠️.";
  for (let i = 0; i < 80; i++) {
    if ((await api(path)).some(m => m.id === b.message_id && m.text === resumed)) break;
    await pause(10);
  }
  let reads = 0;
  await page.route(origin + "/api/" + path, async route => {
    const response = await route.fetch();
    if (++reads <= 2) {
      await page.evaluate(async evt => (await import("/chat.js")).chatEvent(evt), {
        type:"chat_delta", chat_id:chat.id, message_id:b.message_id, offset:"Working. Resumed ".length, text:"🛠️.",
      });
      await pause(350);
    }
    await route.fulfill({response});
  });
  await page.locator("#connection").evaluate(button => {
    window.reconnectingAt = performance.now();
    button.click();
  });
  const reconnect = await page.waitForFunction(({id, resumed}) => {
    const body = document.querySelector('.delegation[data-task="' + id + '"] .progress-output');
    return body?.textContent.trim() === resumed && performance.now() - window.reconnectingAt;
  }, {id:b.task_id, resumed});
  console.log(width, {reconnectMs:Math.round(await reconnect.jsonValue()), reads});
  assert.equal(await page.inputValue("#draft"), draft);
  assert.equal(reads, 1, "duplicate gaps starved a valid reconnect snapshot");
  assert.equal(reading.after, reading.before, "streaming pulled a reader back to the end");
  assert.deepEqual(errors, []);
  await page.close();
}

async function run() {
  mkdirSync(dir + "/home");
  writeFileSync(dir + "/codex", fixture, {mode:0o700});
  host = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"], {
      env: {...process.env, HOME:dir, ACE_HOME:dir+"/home", PATH:dir+":"+process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY:"1", ACE_NO_VOICE_DISCOVERY:"1"},
      stdio:"ignore",
    });
  for (let i=0; i<100; i++) {
    assert.equal(host.exitCode, null);
    if (await api("health").catch(() => false)) break;
    await pause(50);
  }
  browser = await chromium.launch({executablePath:process.env.CHROMIUM || "/usr/bin/chromium", args:["--no-sandbox"]});
  for (const width of [384, 1280]) {
    await delivery(width);
    await journey(width);
    await steering(width);
  }
}
run().catch(e => { console.error(e); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
  rmSync(dir, {recursive:true, force:true});
});
