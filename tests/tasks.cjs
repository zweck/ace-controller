// Real chat routes and events, disposable host and gated local provider. No model calls.
const assert = require("node:assert/strict");
const { spawn, execFileSync } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-tasks-test-");
const port = process.env.ACE_TEST_PORT || "17962";
const origin = "http://127.0.0.1:" + port;
const target = { provider: "custom", launcher: "local" };
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const cli = (...args) => JSON.parse(execFileSync(bin, ["--url",origin,...args], {encoding:"utf8"}));
let browser, host;
const fixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit();
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).split("\n\n[ACE Assumed Intent")[0].trim();
const fence = String.fromCharCode(96).repeat(3);
if (prompt.includes("answering a live read-only question")) {
  const timer = setInterval(() => {
    if (!require("node:fs").existsSync(__dirname + "/release")) return;
    clearInterval(timer);
    console.log("Check the outer screen first.");
  }, 50);
} else if (current === "Test both Fold layouts") {
  console.log("I’m checking how the conversation responds when the Fold opens.");
  const raw = require("node:child_process").execFileSync(process.env.ACE_CLI,
    ["orchestrator","ask","Which screen should I check first?"]);
  console.log("Main chat replied. " + JSON.parse(raw).answer);
} else if (current === "Verify the Android build") {
  console.log("The build passed its checks.\n\n" + fence + "ace-ui\n" + JSON.stringify({
    kind:"decision", title:"Install on the Fold?", requires_approval:true,
    options:[{name:"Install",requires_approval:true},{name:"Keep the current version"}]
  }) + "\n" + fence);
} else if (current === "Target the outer screen only") {
  console.log("The outer screen passed. No other device was changed.");
} else if (current === "Check the cover display") {
  console.log("Checking cover display");
  const timer = setInterval(() => {
    if (!require("node:fs").existsSync(__dirname + "/display-ready")) return;
    clearInterval(timer);
    console.log("Original work finished on " + process.env.ACE_TASK_ID);
  }, 40);
} else if (current === "Summarize the results") {
  if (!prompt.includes("Original work finished on " + process.env.ACE_TASK_ID) || prompt.includes("Cancelled instruction"))
    throw Error("Lost task history or replayed cancelled update");
  console.log("Queued summary ready");
} else {
  console.log("The message appeared immediately and survived a reconnect.");
}
`;

async function api(path, body) {
  const res = await fetch(origin + "/api/" + path, {
    method: body ? "POST" : "GET", headers: {"Content-Type":"application/json"}, body:JSON.stringify(body),
  });
  if (!res.ok) throw Error(path + " " + await res.text());
  return res.json();
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(dir + "/Studio");
  writeFileSync(dir + "/worker", fixture, {mode:0o700});
  writeFileSync(dir + "/home/providers.json", JSON.stringify({
    local:{ provider:"custom", command:["worker"], label:"ACE" },
  }));
  host = spawn(bin,
    ["daemon","--host","127.0.0.1","--port",port,"--workspace",dir+"/Studio","--no-qr"], {
      env:{...process.env, HOME:dir, ACE_HOME:dir+"/home", PATH:dir+":"+process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY:"1", ACE_NO_VOICE_DISCOVERY:"1"},
      stdio:"ignore",
    });
  for (let i=0; i<100 && !await api("health").catch(() => false); i++) await pause(50);
  assert.equal(host.exitCode, null);
  // A port collision must never send fixture requests to an existing host.
  assert((await api("workspaces")).items.some(w => w.path === dir + "/Studio"), "Expected the disposable test workspace");
  const create = title => api("chats", {...target, title, completion_check:false, assumed_intent:{enabled:false,timeout_minutes:15}});
  const a = await create("Message delivery"), b = await create("Desktop layout");
  const path = "chats/" + a.id;
  const send = text => api(path + "/messages", {...target, new_task:true, request_id:randomUUID(), text});
  const done = await send("Show pending messages immediately");
  const live = await send("Test both Fold layouts");
  const pending = await send("Verify the Android build");
  assert.deepEqual((await api("chats/"+b.id+"/tasks")).items, []);
  assert.deepEqual(await api("chats/"+b.id+"/messages?task_id="+live.task_id), []);
  browser = await chromium.launch({ executablePath:process.env.CHROMIUM || "/usr/bin/chromium", args:["--no-sandbox"] });
  const page = await browser.newPage({viewport:{width:1366,height:850}, hasTouch:true, colorScheme:"dark", serviceWorkers:"block"});
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  page.setDefaultTimeout(8500);
  const shot = async name => {
    if (process.env.ACE_TASK_SHOTS)
      await page.screenshot({path:process.env.ACE_TASK_SHOTS + "/" + name + ".png", animations:"disabled"});
  };
  await page.addInitScript(id => {
    if (!localStorage.getItem("ace.active")) localStorage.setItem("ace.active", id);
    window.notifications = [];
    window.AceNative = {
      haptic() {},
      notifyCompletion(heading, body, route) { window.notifications.push({heading,body,route}); },
      consumePendingChat() { return sessionStorage.getItem("destination") || ""; },
    };
  }, a.id);
  await page.goto(origin);
  await page.waitForSelector('#tasksButton.attention[data-running="1"]');
  await page.fill("#draft", "Keep this draft in the main chat");
  await page.click("#tasksButton");
  const row = task => page.locator('#taskList [data-task="' + task.task_id + '"]');
  await row(live).filter({hasText:"Asking main chat"}).waitFor();
  assert.match(await row(pending).innerText(), /Approval needed/);
  assert.equal(await page.locator("#taskList h3").first().innerText().then(s => s.toLowerCase()), "needs your input");
  assert.equal(await page.locator("#taskList .task-link").count(), 3);
  assert.equal(await page.locator("#taskList .task-link").first().getAttribute("data-task"), pending.task_id);
  // Older hosts and hosts without cgroup delegation omit memory usage.
  const samples = (await api("metrics")).workloads?.filter(w => w.task_id === live.task_id);
  const measured = samples?.some(w => w.current_bytes != null);
  if (process.env.ACE_TEST_MEMORY) assert(measured, "Expected a memory-controlled provider");
  if (measured) await row(live).filter({hasText:/MiB RAM|GiB RAM/}).waitFor();
  await shot("desktop");
  await row(live).click();
  if (measured) await page.locator("#taskMemory").filter({hasText:/MiB RAM|GiB RAM/}).waitFor();
  await page.fill("#taskDraft", "Leave desktop alone");
  for (const [width, height] of [[384,822],[802,822],[360,405],[1280,820]]) {
    await page.setViewportSize({width,height});
    await page.waitForFunction(() => {
      const panel = document.querySelector("#taskDialog");
      return panel.matches(":modal") === (innerWidth < 1080) && !panel.getAnimations().length;
    });
    assert.equal(await page.textContent("#taskGoal"), "Test both Fold layouts");
    assert.equal(await page.inputValue("#taskDraft"), "Leave desktop alone");
    assert.equal(await page.inputValue("#draft"), "Keep this draft in the main chat");
    const boxes = await page.evaluate(() => ["taskDialog","taskTranscript","taskActions","taskComposer","composer"].map(id => {
      const el = document.getElementById(id), rect = el.getBoundingClientRect();
      return {id,x:rect.x,right:rect.right,bottom:rect.bottom,h:rect.height,overflow:el.scrollWidth-el.clientWidth};
    }));
    for (const box of boxes) {
      assert(box.x >= -1 && box.right <= width+1 && box.bottom <= height+1 && box.overflow <= 1, JSON.stringify(boxes));
    }
    assert(boxes[1].h > 80, JSON.stringify(boxes));
    if (width === 802) {
      assert(boxes[0].x > 200 && Math.abs(boxes[0].right - width) < 1, JSON.stringify(boxes));
      assert.equal(await page.locator(".conversation").evaluate((el) => Math.round(el.getBoundingClientRect().width)), width);
      await shot("unfolded");
    }
    if (width === 384) {
      await shot("outer");
      await page.click("#taskBack");
      await shot("outer-list");
      await row(live).click();
    }
  }
  await page.click("#taskBack");
  await row(pending).click();
  assert.equal(await page.inputValue("#taskDraft"), "");
  assert.match(await page.innerText("#taskTranscript"), /Install on the Fold\?/);
  assert.doesNotMatch(await page.innerText("#taskTranscript"), /requires_approval/);
  await page.getByRole("button", { name:"Review in chat" }).click();
  await page.waitForSelector("article.is-needs-input .genui-decision");
  assert.equal((await api(path)).pending_inputs[0].message_id, pending.message_id);
  console.log("PASS parent handoff, approval review, Fold transitions, per-task drafts and layout");
  await page.click('#spaces [data-chat-id="' + b.id + '"]');
  await page.click("#tasksButton");
  await page.locator("#taskList").filter({hasText:"No tasks yet"}).waitFor();
  await page.fill("#draft","Keep this in the other context");
  writeFileSync(dir + "/release", "");
  const route = a.id + "#" + live.task_id;
  await page.waitForFunction(route => window.notifications.some(n => n.route === route), route);
  await page.evaluate(route => window.__aceOpenChat(route), route);
  await page.locator("#taskTranscript").filter({hasText:"Check the outer screen first."}).waitFor();
  assert.equal(await page.inputValue("#taskDraft"), "Leave desktop alone");
  assert.equal(await page.inputValue("#draft"), "Keep this draft in the main chat");
  assert.equal(await page.innerText("#taskStatus"), "Completed");
  assert.ok(await page.isHidden("#taskMemory"));
  assert.doesNotMatch(await page.innerText("#taskTranscript"), /Verify the Android build/);
  await page.fill("#taskDraft", "Target the outer screen only");
  await page.click("#taskSend");
  await page.locator("#taskTranscript").filter({hasText:"The outer screen passed."}).waitFor();
  assert.equal(await page.textContent("#taskGoal"), "Test both Fold layouts");
  assert.equal(await page.inputValue("#taskDraft"), "");
  assert.equal(await page.inputValue("#draft"), "Keep this draft in the main chat");
  assert.equal((await api(path + "/tasks")).items.length, 3);
  assert.equal((await api(path)).pending_inputs[0].message_id, pending.message_id);
  const history = await api(path + "/messages?task_id=" + live.task_id);
  assert(cli("tools").tools.find(t => t.command === "context tasks").read_only);
  const tasks = cli("context","tasks",a.id);
  assert.equal(tasks.items.length, 3);
  assert.equal(tasks.items.find(t => t.task_id === live.task_id).goal, "Test both Fold layouts");
  assert.deepEqual(cli("context","messages",a.id,"--task",live.task_id), history);
  assert.deepEqual(cli("context","messages",a.id,"--task",live.task_id,"--before",String(history[2].id)), history.slice(0,2));
  assert.deepEqual(cli("context","messages",b.id,"--task",live.task_id), []);
  // Push the original goals beyond the newest 30 messages. Reopening a
  // task must not need a scroll through unrelated chat history.
  for (let i=0; i<16; i++) {
    const request_id = randomUUID();
    await api(path + "/messages", {...target, request_id, text:"Follow-up " + i, task_id:live.task_id});
    await api(path + "/messages?request_id=" + request_id + "&wait_ms=5000");
  }
  assert(!(await api(path + "/messages")).some(m => m.task_id === done.task_id));
  assert(history.every(m => m.task_id === live.task_id));
  assert.equal(history.at(-2).text, "Target the outer screen only");
  await page.evaluate(r => sessionStorage.setItem("destination", r), a.id + "#" + done.task_id);
  await page.reload();
  await page.locator("#taskTranscript").filter({hasText:"survived a reconnect"}).waitFor();
  assert.equal(await page.textContent("#taskGoal"), "Show pending messages immediately");
  await page.evaluate(() => window.__aceTaskBack());
  await row(live).waitFor();
  assert.match(await row(live).innerText(), /Test both Fold layouts/);
  await row(live).click();
  await page.getByRole("button",{name:"Earlier activity"}).click();
  await page.locator("#taskTranscript").filter({hasText:"Check the outer screen first."}).waitFor();
  assert.doesNotMatch(await page.innerText("#taskTranscript"), /Verify the Android build/);
  // One-shot workers finish their original work before an explicit queued
  // follow-up runs. Withdrawing the update leaves the worker running.
  await page.setViewportSize({width:384,height:822});
  await page.fill("#taskDraft", "Check the cover display");
  await page.click("#taskSend");
  await page.locator("#taskTranscript").filter({hasText:"Checking cover display"}).waitFor();
  const original = (await api(path + "/messages?task_id=" + live.task_id)).at(-1);
  const queue = async draft => {
    await page.fill("#taskDraft", draft);
    await page.click("#taskSend");
    await page.waitForSelector("#adjustDialog[open] #queueUpdate");
    await shot("queue-update");
    assert(await page.locator("#adjustDialog").evaluate(el => el.scrollWidth === el.clientWidth));
    await page.click("#queueUpdate");
    await page.locator("#taskTranscript").filter({hasText:"Update queued"}).waitFor();
    assert.equal((await api(path)).active_subagents, 1);
    assert.equal((await api(path + "/tasks")).items.find(t => t.task_id === live.task_id).id, original.id);
    assert.equal((await api(path + "/messages?task_id=" + live.task_id)).at(-1).status, "queued");
  };
  await queue("Cancelled instruction");
  await page.getByRole("button",{name:"Cancel update"}).click();
  await page.locator("#taskTranscript").filter({hasText:"Queued update cancelled"}).waitFor();
  assert.deepEqual((await api(path)).active_messages, [original.id]);
  await queue("Summarize the results");
  await page.evaluate(r => sessionStorage.setItem("destination", r), route);
  await page.reload();
  await page.locator("#taskTranscript").filter({hasText:"Update queued"}).waitFor();
  await shot("queued-task");
  await page.waitForSelector("#taskActions .task-stop");
  writeFileSync(dir + "/display-ready", "");
  await page.locator("#taskTranscript").filter({hasText:"Queued summary ready"}).waitFor();
  await page.waitForFunction(() => document.querySelector("#taskStatus").textContent === "Completed");
  const completed = await api(path + "/messages?task_id=" + live.task_id);
  assert.equal(completed.find(m => m.id === original.id).status, "completed");
  assert.equal(completed.filter(m => m.text.includes("Queued summary ready")).length, 1);
  assert.equal((await api(path)).pending_inputs[0].message_id, pending.message_id);
  await page.setViewportSize({width:1280,height:820});
  console.log("PASS same-task queue, cancellation, retained result and reconnect");
  await page.evaluate(() => window.__aceTaskBack());
  await page.evaluate(() => window.__aceTaskBack());
  await page.waitForSelector("#taskDialog",{state:"hidden"});
  await page.click(".space-row.selected + .context-group .side-new");
  await page.click("#tasksButton");
  await page.locator("#taskList").filter({hasText:"No tasks yet"}).waitFor();
  await page.fill("#draft", "New task: Check the first message");
  await page.click("#send");
  await page.locator("#taskList .task-link").filter({hasText:"Check the first message"}).waitFor();
  assert.equal(await page.locator("#taskList .task-link").count(), 1);
  assert.deepEqual(errors, []);
  console.log("PASS cross-context alerts, warm and cold navigation, retained goal, targeted continuation and Back");
}

run().catch(e => {console.error(e); process.exitCode=1;}).finally(async () => {
  writeFileSync(dir + "/release", "");
  await browser?.close();
  if (host?.exitCode === null) { host.kill(); await once(host,"exit"); }
  rmSync(dir, {recursive:true,force:true});
});
