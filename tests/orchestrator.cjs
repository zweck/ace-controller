// End-to-end verification for main-thread orchestrator coordination (live queries,
// orchestrator answers & send-back, orchestrator-led Auto-check) and per-chat subagent model UI/CLI.
const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-orchestrator-");
const workspace = dir + "/Studio";
const port = process.env.ACE_TEST_PORT || "17929";
const origin = "http://127.0.0.1:" + port;
const bin = process.env.ACE_TEST_BIN || "./target/debug/ace";
const shot = process.env.ACE_ORCH_SHOT || "";
let browser, host;
const errors = [];

const orchFixture = String.raw`#!/usr/bin/env node
const { argv } = process;
const prompt = argv.at(-1);
if (prompt === "--version") process.exit(0);
const mi = argv.indexOf("--model");
const model = mi >= 0 ? argv[mi + 1] : "default";
if (prompt.includes("You are the ACE main-thread orchestrator answering a live read-only question")) {
  console.log("Use emerald-flat theme tokens (from " + model + ").");
} else if (prompt.includes("You are the ACE main-thread orchestrator supervising a delegated subagent")) {
  const m = prompt.match(/\[\[ACE_ORCH_ANSWER_[a-f0-9]+\]\]/);
  if (m && prompt.includes("Which spacing scale")) {
    console.log(m[0] + "\nUse the compact 8px spacing scale and finish the component.");
  } else {
    const e = prompt.match(/\[\[ACE_ORCH_ESCALATE_[a-f0-9]+\]\]/);
    console.log(e ? e[0] : "Escalate to user.");
  }
} else if (prompt.includes("ACE completion check:")) {
  const m = prompt.match(/\[\[ACE_ORCH_CONTINUE_[a-f0-9]+\]\]/);
  const latestReply = (prompt.split("Previous response (possibly truncated):\n")[1] || "").split("\n\nACE completion check:")[0];
  if (m && latestReply.includes("DRAFT_MISSING_TEST")) {
    console.log(m[0] + "\nAdd the missing light-mode test before finishing.");
  } else {
    console.log("Verified by orchestrator (" + model + ").");
  }
} else if (prompt.includes("main ACE chat")) {
  const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).trim();
  const del = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/);
  if (del && current.includes("Delegate ")) {
    console.log(del[0]);
  } else {
    console.log("Orchestrator direct answer (" + model + ").");
  }
} else {
  console.log("Orchestrator reply (" + model + ").");
}
`;

const workerFixture = String.raw`#!/usr/bin/env node
const { execFileSync } = require("node:child_process");
const { argv } = process;
const prompt = argv.at(-1);
if (prompt === "--version") process.exit(0);
const mi = argv.indexOf("--model");
const model = mi >= 0 ? argv[mi + 1] : "default";
const fence = String.fromCharCode(96).repeat(3);

const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).trim();
if (current.includes("Orchestrator answer & instructions:") && current.includes("compact 8px spacing scale")) {
  console.log("Continued by " + model + ": applied compact 8px spacing scale.");
} else if (current.includes("Orchestrator review & instructions:") && current.includes("Add the missing light-mode test")) {
  console.log("Completed by " + model + ": added light-mode test and re-ran checks.");
} else if (current.includes("Delegate live query")) {
  const raw = execFileSync(process.env.ACE_CLI, ["orchestrator", "ask", "Which theme tokens should I use?"], {
    encoding: "utf8",
  });
  const res = JSON.parse(raw);
  if (res.action !== "answer") throw Error("Expected orchestrator answer, got " + raw);
  console.log("Worker(" + model + ") asked orchestrator and got: " + res.answer);
} else if (current.includes("Delegate spacing decision")) {
  console.log(
    "Which spacing scale should I apply?\n\n" +
      fence +
      "ace-ui\n" +
      JSON.stringify({
        kind: "decision",
        title: "Spacing scale",
        options: [{ name: "Compact 8px" }, { name: "Airy 16px" }],
      }) +
      "\n" +
      fence,
  );
} else if (current.includes("Delegate gap check")) {
  console.log("DRAFT_MISSING_TEST implemented card layout (" + model + ").");
} else {
  console.log("Worker(" + model + ") finished.");
}
`;

async function api(path, body, method = body !== undefined ? "POST" : "GET") {
  const res = await fetch(origin + "/api/" + path, {
    method,
    headers: { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return { ok: res.ok, status: res.status, data: res.status === 204 ? null : await res.json().catch(() => null) };
}

async function mustApi(path, body, method) {
  const r = await api(path, body, method);
  assert(r.ok, `${path} failed (${r.status}): ${JSON.stringify(r.data)}`);
  return r.data;
}

function cli(...args) {
  const out = execFileSync(bin, ["--url", origin, ...args], { encoding: "utf8" });
  return JSON.parse(out);
}

async function start() {
  host = spawn(bin, ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", workspace, "--no-qr"], {
    env: {
      ...process.env,
      HOME: dir,
      ACE_HOME: dir + "/home",
      PATH: dir + ":" + process.env.PATH,
      ACE_NO_DESKTOP_NOTIFY: "1",
      ACE_NO_VOICE_DISCOVERY: "1",
    },
    stdio: "ignore",
  });
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if ((await api("health").catch(() => null))?.ok) return;
    await pause(60);
  }
  throw Error("Host startup timeout");
}

async function stop() {
  if (host?.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}

async function waitIdle(chatId) {
  for (let i = 0; i < 200; i++) {
    const ch = await mustApi("chats/" + chatId);
    if (!ch.active_message && !ch.active_subagents) return ch;
    await pause(50);
  }
  throw Error("Timed out waiting for chat to become idle");
}

async function openClient(phone, colorScheme) {
  const page = await browser.newPage({
    viewport: { width: phone ? 384 : 1280, height: 820 },
    hasTouch: phone,
    serviceWorkers: "block",
    colorScheme,
  });
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => errors.push(e.message));
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  return page;
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(workspace);
  writeFileSync(dir + "/orch-cli", orchFixture, { mode: 0o700 });
  writeFileSync(dir + "/worker-cli", workerFixture, { mode: 0o700 });
  writeFileSync(
    dir + "/home/providers.json",
    JSON.stringify({
      orch: {
        provider: "custom",
        label: "Orchestrator AI",
        command: ["orch-cli"],
        model_flag: "--model",
        models: ["orch-pro", "orch-lite"],
      },
      worker: {
        provider: "custom",
        label: "Worker AI",
        command: ["worker-cli"],
        model_flag: "--model",
        models: ["worker-fast", "worker-deep"],
      },
    }),
  );
  await start();

  // 1. CLI tools manifest advertises read-only `orchestrator ask`.
  const manifest = cli("tools");
  const askTool = manifest.tools.find((t) => t.command === "orchestrator ask");
  assert(askTool && askTool.read_only === true, "orchestrator ask must be advertised as read_only");
  console.log("PASS ace tools advertises read-only orchestrator ask");

  // 2. Create chat on @orch and configure distinct @worker subagent model via CLI.
  const chat = await mustApi("chats", {
    provider: "custom",
    launcher: "orch",
    model: "orch-pro",
    title: "Orchestrator Demo",
    completion_check: true,
  });
  assert.equal(chat.subagent_target, undefined);

  const updatedViaCli = cli("context", "set", chat.id, "--subagent", "--provider", "@worker", "--model", "worker-fast");
  assert.equal(updatedViaCli.subagent_target.launcher, "worker");
  assert.equal(updatedViaCli.subagent_target.model, "worker-fast");
  assert.equal(updatedViaCli.launcher, "orch");
  assert.equal(updatedViaCli.model, "orch-pro");
  console.log("PASS ace context set --subagent sets distinct subagent model");

  // 3. Live mid-run `$ACE_CLI orchestrator ask` called by the worker subprocess!
  const liveReq = randomUUID();
  await mustApi("chats/" + chat.id + "/messages", {
    provider: "custom",
    launcher: "orch",
    model: "orch-pro",
    request_id: liveReq,
    text: "Delegate live query",
  });
  await waitIdle(chat.id);
  const afterLive = await mustApi("chats/" + chat.id + "/messages");
  assert(
    afterLive.some(
      (m) =>
        m.request_id === liveReq &&
        m.role === "assistant" &&
        m.launcher === "worker" &&
        m.model === "worker-fast" &&
        m.text.includes("Use emerald-flat theme tokens (from orch-pro)"),
    ),
    "Worker should receive live orchestrator answer via $ACE_CLI orchestrator ask",
  );
  console.log("PASS subagent queried orchestrator live via $ACE_CLI orchestrator ask");

  // 4. Orchestrator answers routine subagent decision card & sends worker back to continue!
  const qReq = randomUUID();
  await mustApi("chats/" + chat.id + "/messages", {
    provider: "custom",
    launcher: "orch",
    model: "orch-pro",
    request_id: qReq,
    text: "Delegate spacing decision",
  });
  const idleAfterQ = await waitIdle(chat.id);
  assert.equal(idleAfterQ.pending_inputs, undefined, "Answered decision should not leave pending_inputs");
  const afterQ = await mustApi("chats/" + chat.id + "/messages");
  assert(afterQ.some((m) => m.request_id === qReq && m.role === "orchestrator" && m.launcher === "orch"));
  assert(
    afterQ.some(
      (m) =>
        m.request_id === qReq &&
        m.role === "assistant" &&
        m.launcher === "worker" &&
        m.text.includes("applied compact 8px spacing scale"),
    ),
  );
  console.log("PASS orchestrator answered subagent question and dispatched continuation");

  // 5. Orchestrator-led Auto-check catches gap and sends worker back, then verifies!
  const gapReq = randomUUID();
  await mustApi("chats/" + chat.id + "/messages", {
    provider: "custom",
    launcher: "orch",
    model: "orch-pro",
    request_id: gapReq,
    text: "Delegate gap check",
  });
  await waitIdle(chat.id);
  const afterGap = await mustApi("chats/" + chat.id + "/messages");
  assert(
    afterGap.some(
      (m) =>
        m.request_id === gapReq &&
        m.role === "check" &&
        m.launcher === "orch" &&
        m.text.includes("Orchestrator sent subagent back to continue"),
    ),
  );
  assert(
    afterGap.some(
      (m) =>
        m.request_id === gapReq &&
        m.role === "assistant" &&
        m.launcher === "worker" &&
        m.text.includes("added light-mode test"),
    ),
  );
  assert(
    afterGap.some(
      (m) =>
        m.request_id === gapReq &&
        m.role === "check" &&
        m.launcher === "orch" &&
        m.text.includes("Verified by orchestrator (orch-pro)"),
    ),
  );
  console.log("PASS orchestrator Auto-check sent subagent back to finish and then verified");
  // Replaying an acknowledged request must still identify one task across all its passes.
  const replay = cli("context", "send", chat.id, "Delegate gap check", "--request-id", gapReq, "--wait");
  const gap = afterGap.filter((m) => m.request_id === gapReq);
  assert.deepEqual(replay.messages.map((m) => m.id), gap.map((m) => m.id));
  assert.equal(replay.task_ids, undefined);
  assert.equal(replay.task_id, gap.find((m) => m.role === "assistant").task_id);

  // 6. Browser UI verification (desktop dark + mobile light): Orchestrator card, Auto-check send-back,
  //    no bogus "Switched to" handoff banners, and Subagent model settings picker!
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });
  const desktopDark = await openClient(false, "dark");
  const mobileLight = await openClient(true, "light");

  await desktopDark.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  await desktopDark.locator("article.orchestrator").waitFor();
  assert.equal(await desktopDark.locator(".handoff").count(), 0, "Distinct subagent model must not trigger bogus Switched-to banners");
  assert.match(await desktopDark.locator("article.orchestrator .msg-meta strong").first().textContent(), /Orchestrator · Orchestrator AI/);
  assert(await desktopDark.isHidden("#needsInputBanner"));
  // Verify flat surface styling on orchestrator card & shadowless rounded floating blur on top bar
  const flatOk = await desktopDark.evaluate(() => {
    const orch = getComputedStyle(document.querySelector("article.orchestrator"));
    const bar = getComputedStyle(document.querySelector(".top-bar"));
    const blur = bar.backdropFilter || bar.webkitBackdropFilter || "none";
    return orch.boxShadow === "none" && bar.boxShadow === "none" && blur.includes("blur(") && parseFloat(bar.borderRadius) >= 18;
  });
  assert(flatOk, "Orchestrator message must stay flat and top bar must stay shadowless, rounded, and blurred");

  // Check composer summary chip & open Model settings to verify Subagent model picker!
  assert.match(await desktopDark.textContent("#composerSummary"), /Sub · worker-fast/);
  await desktopDark.click("#composerOptionsBtn");
  await desktopDark.waitForSelector("#subagentAgent:visible");
  assert.equal(await desktopDark.inputValue("#subagentAgent"), "@worker");
  assert.equal(await desktopDark.inputValue("#subagentModel"), "worker-fast");
  assert(await desktopDark.locator("#composerSheet").evaluate((el) => el.scrollWidth <= el.clientWidth));
  if (shot) {
    await pause(150);
    await desktopDark.screenshot({ path: shot + "-desktop-dark.png", animations: "disabled" });
  }

  // Switch subagent model to worker-deep in UI and verify persistence!
  await desktopDark.selectOption("#subagentModel", "worker-deep");
  await desktopDark.waitForFunction(() => document.querySelector("#composerSummary").textContent.includes("worker-deep"));
  assert.equal((await mustApi("chats/" + chat.id)).subagent_target.model, "worker-deep");

  // Open on mobile light, verify live sync, take screenshot, then reset back to "Same as orchestrator"!
  await mobileLight.click("#historyButton");
  await mobileLight.locator(`#spaces .history-row[data-chat-id="${chat.id}"]`).click();
  await mobileLight.locator("article.orchestrator").waitFor();
  await mobileLight.click("#composerOptionsBtn");
  await mobileLight.waitForSelector("#subagentAgent:visible");
  assert.equal(await mobileLight.inputValue("#subagentModel"), "worker-deep");
  assert(await mobileLight.locator("#composerSheet").evaluate((el) => el.scrollWidth <= el.clientWidth));
  if (shot) {
    await pause(150);
    await mobileLight.screenshot({ path: shot + "-mobile-light.png", animations: "disabled" });
  }

  await mobileLight.selectOption("#subagentAgent", "");
  await mobileLight.waitForSelector("#subagentOptions", { state: "hidden" });
  await mobileLight.waitForSelector("#subagentSameHint:visible");
  assert.equal((await mustApi("chats/" + chat.id)).subagent_target, undefined);

  // Also test CLI `--same-as-orchestrator` reset!
  cli("context", "set", chat.id, "--subagent", "--provider", "@worker", "--model", "worker-fast");
  assert.equal((await mustApi("chats/" + chat.id)).subagent_target.model, "worker-fast");
  const resetCli = cli("context", "set", chat.id, "--same-as-orchestrator");
  assert.equal(resetCli.subagent_target, undefined);
  console.log("PASS Subagent model picker UI (dark + light) and CLI --same-as-orchestrator reset");

  assert.deepEqual(errors, []);
  await desktopDark.close();
  await mobileLight.close();
}

run()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    await stop();
    rmSync(dir, { recursive: true, force: true });
  });
