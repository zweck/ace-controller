// End-to-end verification for locating, jumping to, and dismissing open / superseded needs-input prompts.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-needs-input-");
const workspace = dir + "/Studio";
const port = process.env.ACE_TEST_PORT || "17921";
const origin = "http://127.0.0.1:" + port;
const target = { provider: "custom", launcher: "fixture" };
const shot = process.env.ACE_NEEDS_INPUT_SHOT || "";
let browser, host;
const errors = [];

const fixture = String.raw`#!/usr/bin/env node
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).split("\n\n[ACE Assumed Intent")[0].trim();
const fence = String.fromCharCode(96).repeat(3);
const card = (obj) => console.log("Summary before card.\n\n" + fence + "ace-ui\n" + JSON.stringify(obj) + "\n" + fence);

if (current === "Ask lighting") {
  card({
    kind: "decision",
    title: "Which lighting pass next?",
    options: [
      { name: "Wet asphalt", summary: "Tune road specular response." },
      { name: "Pause here", summary: "Leave scene untouched." },
    ],
  });
} else if (current === "Ask plaintext") {
  console.log("Before I proceed, should we keep the dark palette?");
} else if (current === "Ask approval") {
  card({
    kind: "decision",
    title: "Install patch on Fold?",
    requires_approval: true,
    options: [
      { name: "Install patch", requires_approval: true, summary: "Install on Fold only." },
      { name: "Leave uninstalled" },
    ],
  });
} else if (current === "Ask routine timer") {
  card({
    kind: "decision",
    title: "Pick output layout",
    options: [
      { name: "Compact", recommended: true, recommended_summary: "Use compact layout." },
      { name: "Detailed" },
    ],
  });
} else if (current === "Ask pilot") {
  card({
    kind: "decision",
    title: "Choose pilot texture?",
    options: [{ name: "Brick" }, { name: "Asphalt" }],
  });
} else {
  console.log("Done: " + current.slice(0, 60));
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

async function start() {
  host = spawn(
    process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", workspace, "--no-qr"],
    {
      env: {
        ...process.env,
        HOME: dir,
        ACE_HOME: dir + "/home",
        PATH: dir + ":" + process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
        ACE_ASSUMED_INTENT_UNIT_SECS: "10",
      },
      stdio: "ignore",
    },
  );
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

async function wait(check) {
  for (let i = 0; i < 160; i++) {
    const val = await check();
    if (val) return val;
    await pause(60);
  }
  throw Error("Timed out waiting for condition");
}

async function sendAndWait(chatId, text, extra = {}) {
  const { message_id, task_id } = await mustApi("chats/" + chatId + "/messages", {
    ...target,
    text,
    request_id: randomUUID(),
    ...extra,
  });
  const msg = await wait(async () => {
    const page = await mustApi("chats/" + chatId + "/messages");
    return page.find((m) => m.id === message_id && m.status !== "running");
  });
  assert.equal(msg.status, "completed", JSON.stringify(msg));
  return { ...msg, task_id: msg.task_id ?? task_id ?? null };
}

async function client(phone, colorScheme) {
  const page = await browser.newPage({
    viewport: { width: phone ? 384 : 1280, height: 820 },
    hasTouch: phone,
    serviceWorkers: "block",
    colorScheme,
  });
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(({ phone }) => {
    if (phone) window.AceNative = { haptic() {} };
  }, { phone });
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  return page;
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(workspace);
  writeFileSync(dir + "/fixture", fixture, { mode: 0o700 });
  writeFileSync(
    dir + "/home/providers.json",
    JSON.stringify({ fixture: { provider: "custom", label: "Assistant", command: ["fixture"] } }),
  );
  await start();

  // 1. Same-task follow-up automatically clears earlier needs_input on that task.
  const sameTaskChat = await mustApi("chats", { ...target, title: "Same task thread", completion_check: false });
  const pilot1 = await sendAndWait(sameTaskChat.id, "Ask pilot", { new_task: true });
  assert.equal((await mustApi("chats/" + sameTaskChat.id)).attention, "needs_input");
  assert.equal((await mustApi("chats/" + sameTaskChat.id)).pending_inputs.length, 1);
  // Continuing that same task (without passing answer_to) clears the earlier prompt cleanly.
  await sendAndWait(sameTaskChat.id, "Move on to final integration", { task_id: pilot1.task_id });
  const sameTaskAfter = await mustApi("chats/" + sameTaskChat.id);
  assert.equal(sameTaskAfter.pending_inputs, undefined);
  assert.notEqual(sameTaskAfter.attention, "needs_input");
  console.log("PASS same-task continuation automatically clears earlier needs_input");

  // 2. Multi-prompt chat with pagination (>30 messages), superseded detection, jump, highlight & dismiss.
  const busyChat = await mustApi("chats", { ...target, title: "Parallel project", completion_check: false });
  const lighting = await sendAndWait(busyChat.id, "Ask lighting", { new_task: true });
  // Push lighting card beyond the latest 30 messages (16 turns = 32 messages).
  for (let i = 1; i <= 16; i++) {
    await sendAndWait(busyChat.id, `Status update ${i}`, { new_task: true });
  }
  const plain = await sendAndWait(busyChat.id, "Ask plaintext", { new_task: true });
  const approval = await sendAndWait(busyChat.id, "Ask approval", { new_task: true });
  // One more newer turn so ALL three prompts have newer user activity and show "May be superseded".
  await sendAndWait(busyChat.id, "Latest work finished", { new_task: true });

  const chatMeta = await mustApi("chats/" + busyChat.id);
  assert.equal(chatMeta.attention, "needs_input");
  assert.equal(chatMeta.pending_inputs.length, 3);
  assert.deepEqual(
    chatMeta.pending_inputs.map((p) => p.message_id),
    [approval.id, plain.id, lighting.id],
  );
  assert(chatMeta.pending_inputs.every((p) => p.superseded === true));
  assert.equal(chatMeta.pending_inputs[0].requires_approval, true);
  assert.equal(chatMeta.pending_inputs[0].title, "Install patch on Fold?");
  assert.equal(chatMeta.pending_inputs[2].title, "Which lighting pass next?");

  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });
  const desktopLight = await client(false, "light");
  const phoneDark = await client(true, "dark");

  // Open busyChat on desktop (light) and phone (dark).
  await desktopLight.locator(`#spaces .history-row[data-chat-id="${busyChat.id}"]`).click();
  await desktopLight.waitForSelector("#needsInputBanner:visible");
  await phoneDark.click("#historyButton");
  await phoneDark.locator(`#spaces .history-row[data-chat-id="${busyChat.id}"]`).click();
  await phoneDark.waitForSelector("#needsInputBanner:visible");

  for (const page of [desktopLight, phoneDark]) {
    assert.match(await page.textContent("#needsInputHeading"), /Approval needed · 1 of 3/);
    assert(await page.locator("#needsInputMeta").isVisible());
    assert.match(await page.textContent("#needsInputSummary"), /Install patch on Fold\?/);
    assert(await page.locator("#needsInputNextBtn").isVisible());
    assert(await page.locator("#needsInputDismissAllBtn").isVisible());
    assert(await page.locator("#needsInputBanner").evaluate((e) => e.scrollWidth <= e.clientWidth));
  }

  // Click Next twice on desktop to jump all the way back past the 30-message page boundary to the lighting card!
  await desktopLight.click("#needsInputNextBtn");
  assert.match(await desktopLight.textContent("#needsInputHeading"), /Needs input · 2 of 3/);
  await desktopLight.locator(`article[data-id="${plain.id}"] .msg-input-strip`).waitFor();
  // Verify desktop light-mode top-bar blur reset, compact inline strip button sizing, and quiet Dismiss styling.
  const lightCss = await desktopLight.evaluate((id) => {
    const topBar = getComputedStyle(document.querySelector(".top-bar"));
    const smBtn = document.querySelector(`article[data-id="${id}"] .msg-input-strip .genui-btn-sm`);
    const dismissBtn = document.querySelector(`article[data-id="${id}"] .msg-input-strip .genui-dismiss`);
    return {
      topBarBlur: topBar.backdropFilter || topBar.webkitBackdropFilter || "none",
      smHeight: smBtn.getBoundingClientRect().height,
      dismissShadow: getComputedStyle(dismissBtn).boxShadow,
    };
  }, plain.id);
  assert.equal(lightCss.topBarBlur, "none");
  assert(lightCss.smHeight <= 28, `expected compact .genui-btn-sm height <= 28, got ${lightCss.smHeight}`);
  assert.equal(lightCss.dismissShadow, "none");
  const dismissHoverTarget = desktopLight.locator(`article[data-id="${plain.id}"] .msg-input-strip .genui-dismiss`);
  await dismissHoverTarget.hover();
  const dismissHoverBg = await dismissHoverTarget.evaluate((el) => getComputedStyle(el).backgroundColor);
  assert.notEqual(dismissHoverBg, "rgb(255, 255, 255)");
  await desktopLight.click("#needsInputNextBtn");
  assert.match(await desktopLight.textContent("#needsInputHeading"), /Needs input · 3 of 3/);
  const lightingCard = desktopLight.locator(`article[data-id="${lighting.id}"] .genui-decision`);
  await lightingCard.waitFor();
  assert(await lightingCard.evaluate((el) => el.classList.contains("is-needs-input")));
  assert(await lightingCard.getByText("May be superseded", { exact: true }).isVisible());
  // Confirm the jumped-to older card is actually scrolled into the visible chat viewport!
  await desktopLight.waitForFunction((id) => {
    const card = document.querySelector(`article[data-id="${id}"] .genui-decision`);
    const topBar = document.querySelector(".top-bar")?.getBoundingClientRect().bottom || 0;
    const composeTop = document.querySelector(".compose-area")?.getBoundingClientRect().top || window.innerHeight;
    if (!card) return false;
    const r = card.getBoundingClientRect();
    return r.top >= topBar - 4 && r.bottom <= composeTop + 4;
  }, lighting.id);
  if (shot) {
    await pause(200);
    await desktopLight.screenshot({ path: shot + "-desktop-light.png", animations: "disabled" });
    await phoneDark.screenshot({ path: shot + "-mobile-dark.png", animations: "disabled" });
  }
  console.log("PASS needs-input banner locates prompts, flags superseded items, and jumps across pagination");

  // Dismiss plaintext prompt directly from its inline strip -> syncs live to phone!
  await desktopLight.locator(`article[data-id="${plain.id}"] .msg-input-strip .genui-dismiss`).click();
  await desktopLight.waitForSelector(`article[data-id="${plain.id}"] .msg-input-strip`, { state: "detached" });
  await phoneDark.waitForFunction(() => /1 of 2|2 of 2/.test(document.querySelector("#needsInputHeading").textContent));
  console.log("PASS plaintext needs-input strip dismisses and syncs across devices");

  // Dismiss the approval card from phone banner -> locks approval buttons on both devices & blocks replay!
  await phoneDark.click("#needsInputDismissBtn");
  await wait(async () => (await mustApi("chats/" + busyChat.id)).pending_inputs.length === 1);
  const approvalCardDesktop = desktopLight.locator(`article[data-id="${approval.id}"] .genui-decision`);
  await approvalCardDesktop.getByText("Answered", { exact: true }).waitFor();
  assert.equal(await approvalCardDesktop.locator("button:visible").count(), 0);
  const approvalCardPhone = phoneDark.locator(`article[data-id="${approval.id}"] .genui-decision`);
  await approvalCardPhone.getByText("Answered", { exact: true }).waitFor();
  assert.equal(await approvalCardPhone.locator("button:visible").count(), 0);
  const replay = await api("chats/" + busyChat.id + "/messages", {
    ...target,
    text: "Install patch",
    answer_to: approval.id,
    task_id: approval.task_id,
    request_id: randomUUID(),
  });
  assert.equal(replay.status, 409);
  console.log("PASS dismissing an approval card closes both devices and rejects replays with 409");

  // Dismiss remaining superseded card from Context details without losing draft or reordering sidebar.
  await desktopLight.fill("#draft", "Keep my unsent draft");
  await phoneDark.click("#historyButton");
  await phoneDark.locator(`#spaces .history-row[data-chat-id="${busyChat.id}"] + .icon-button`).click();
  await phoneDark.getByRole("button", { name: "Dismiss needs input", exact: true }).click();
  await phoneDark.waitForSelector("#contextDialog", { state: "hidden" });
  await desktopLight.waitForSelector("#needsInputBanner", { state: "hidden" });
  await desktopLight.waitForFunction(
    (id) => (document.querySelector(`#spaces .history-row[data-chat-id="${id}"]`)?.dataset.status || "") !== "needs_input",
    busyChat.id,
  );
  assert.equal(await desktopLight.inputValue("#draft"), "Keep my unsent draft");
  // Non-approval lighting card closed cleanly and offers "Show options" if user explicitly wants it back.
  await lightingCard.getByText("Closed", { exact: true }).waitFor();
  assert(await lightingCard.getByRole("button", { name: "Show options", exact: true }).isVisible());
  await lightingCard.getByRole("button", { name: "Show options", exact: true }).click();
  assert(await lightingCard.getByRole("button", { name: "Choose Wet asphalt", exact: true }).isVisible());
  console.log("PASS Context details dismiss clears sidebar status, preserves drafts, and closes cards cleanly");

  // 3. Dismissing an older prompt preserves an active Assumed Intent countdown, and banner jump works.
  const timedChat = await mustApi("chats", {
    ...target,
    title: "Timed + older prompt",
    completion_check: false,
    assumed_intent: { enabled: true, timeout_minutes: 5 },
  });
  const olderPlain = await sendAndWait(timedChat.id, "Ask plaintext", { new_task: true });
  const timedCardMsg = await sendAndWait(timedChat.id, "Ask routine timer", { new_task: true });
  const timedState = await mustApi("chats/" + timedChat.id);
  assert.equal(timedState.pending_clarification?.message_id, timedCardMsg.id);
  assert.deepEqual(timedState.pending_inputs.map((p) => p.message_id), [olderPlain.id]);

  await desktopLight.locator(`#spaces .history-row[data-chat-id="${timedChat.id}"]`).click();
  await desktopLight.waitForSelector("#assumedIntentBanner:visible");
  await desktopLight.waitForSelector("#needsInputBanner:visible");
  await desktopLight.click("#assumedJumpBtn");
  await desktopLight.locator(`article[data-id="${timedCardMsg.id}"] .genui-decision.is-input-focus`).waitFor();
  await desktopLight.click("#needsInputDismissBtn");
  await desktopLight.waitForSelector("#needsInputBanner", { state: "hidden" });
  assert(await desktopLight.locator("#assumedIntentBanner").isVisible());
  assert.equal((await mustApi("chats/" + timedChat.id)).pending_clarification?.message_id, timedCardMsg.id);
  console.log("PASS dismissing an older prompt keeps active Assumed Intent countdown intact and jump highlights card");

  // 4. Cancelling a routine countdown restores needs_input so the card stays open instead of collapsing to Closed.
  await desktopLight.click("#assumedCancelBtn");
  await desktopLight.waitForSelector("#assumedIntentBanner", { state: "hidden" });
  await desktopLight.waitForSelector("#needsInputBanner:visible");
  assert.match(await desktopLight.textContent("#needsInputSummary"), /Pick output layout/);
  const timedDecisionCard = desktopLight.locator(`article[data-id="${timedCardMsg.id}"] .genui-decision`);
  await timedDecisionCard.getByText("Pick an option", { exact: true }).waitFor();
  assert(await timedDecisionCard.getByRole("button", { name: "Choose Compact", exact: true }).isVisible());
  console.log("PASS cancelling a routine countdown restores needs_input and keeps card open");

  // 5. Dismissing an inactive cached chat via Context details clears its cached needs_input state immediately.
  await desktopLight.locator(`#spaces .history-row[data-chat-id="${busyChat.id}"]`).click();
  await desktopLight.waitForSelector("#needsInputBanner", { state: "hidden" });
  await desktopLight.locator(`#spaces .history-row[data-chat-id="${timedChat.id}"] + .icon-button`).click();
  await desktopLight.getByRole("button", { name: "Dismiss needs input", exact: true }).click();
  await desktopLight.waitForSelector("#contextDialog", { state: "hidden" });
  await desktopLight.locator(`#spaces .history-row[data-chat-id="${timedChat.id}"]`).click();
  await timedDecisionCard.getByText("Closed", { exact: true }).waitFor();
  assert.equal(await timedDecisionCard.getByRole("button", { name: "Choose Compact", exact: true }).count(), 0);
  assert(await desktopLight.isHidden("#needsInputBanner"));
  console.log("PASS dismissing an inactive cached chat clears cached needs_input on reopen");

  // 6. Clicking Choose on an approval card closes immediately without flashing open during updateTools().
  const clickChat = await mustApi("chats", { ...target, title: "Approval tap check", completion_check: false });
  const tapApproval = await sendAndWait(clickChat.id, "Ask approval", { new_task: true });
  await desktopLight.locator(`#spaces .history-row[data-chat-id="${clickChat.id}"]`).click();
  const tapCard = desktopLight.locator(`article[data-id="${tapApproval.id}"] .genui-decision`);
  await tapCard.getByRole("button", { name: "Choose Install patch", exact: true }).waitFor();
  await desktopLight.evaluate((id) => {
    window.__approvalFlashed = false;
    const row = document.querySelector(`article[data-id="${id}"]`);
    let sawClosed = false;
    window.__approvalObs = new MutationObserver(() => {
      const card = row.querySelector(".genui-decision");
      const openBtns = card ? card.querySelectorAll('button[aria-label^="Choose "]').length : 0;
      if (openBtns === 0) sawClosed = true;
      else if (sawClosed) window.__approvalFlashed = true;
    });
    window.__approvalObs.observe(row, { childList: true, subtree: true });
  }, tapApproval.id);
  await tapCard.getByRole("button", { name: "Choose Install patch", exact: true }).click();
  await tapCard.getByText("Selected: Install patch", { exact: true }).waitFor();
  await pause(350);
  assert.equal(await tapCard.locator("button:visible").count(), 0);
  const flashed = await desktopLight.evaluate(() => {
    window.__approvalObs?.disconnect();
    return window.__approvalFlashed;
  });
  assert.equal(flashed, false, "Approval card flashed back open after Choose");
  console.log("PASS clicking Choose on an approval card closes cleanly without flashing back open");

  assert.deepEqual(errors, []);
  await desktopLight.close();
  await phoneDark.close();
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
