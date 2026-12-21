// A disposable host and a fixture agent. One second stands for one minute.
const assert = require("node:assert/strict");
const { chromium } = require("playwright");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync, existsSync, readFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { join } = require("node:path");
const port = process.env.ACE_TEST_PORT || "17863";
const dir = mkdtempSync("/tmp/ace-intent-");
const base = "http://127.0.0.1:" + port + "/api/";
const fixture = String.raw`#!/usr/bin/env node
const assert = require("node:assert/strict");
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
assert(!process.env.ACE_UPDATE_TICKET && !prompt.includes("[ACE saved update permissions]"));
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).split("\n\n[ACE Assumed Intent")[0];
const fence = String.fromCharCode(96).repeat(3);
const card = (options, extra) => console.log(fence+"ace-ui\n"+JSON.stringify({
  kind:"decision", title:"Page layout", options, ...extra
})+"\n"+fence);
if (current.startsWith("Assumed intent (auto-proceeded after timeout with no reply)\nShare the proof?")) {
  assert(prompt.includes("[ACE Assumed Intent — approved]"));
  assert.equal(current,"Assumed intent (auto-proceeded after timeout with no reply)\nShare the proof?\nSend proof\nSend the A5 proof to the editor only.");
  assert(!current.includes("Undisclosed"));
  require("node:fs").appendFileSync("approvals", process.env.ACE_TASK_ID+"\n");
  console.log("Proof sent.");
  // An agent asking a second time must not start an autonomous chain.
  card([{name:"Portrait",recommended:true},{name:"Landscape"}]);
} else if (current.startsWith("Assumed intent (auto-proceeded")) {
  assert(prompt.includes("[ACE Assumed Intent — continuation]"));
  assert(current.includes("go with Portrait") && current.includes("Format the booklet for A5 paper"));
  assert(!current.includes("Undisclosed"));
  require("node:fs").appendFileSync("result", process.env.ACE_TASK_ID+"\n");
  console.log("Booklet formatted.");
  // An agent asking a second time must not start an autonomous chain.
  card([{name:"Portrait",recommended:true},{name:"Landscape"}]);
} else if (current === "Choose layout") {
  card([{name:"Landscape"},{name:"Portrait"}]);
} else if (current === "Prepare the next booklet") {
  assert(prompt.includes("Stop before taking the inferred action"));
  assert.match(prompt,/\[ACE previous choices[^\n]+Portrait[^\n]+"times":2/);
  card([{name:"Landscape"},{name:"Portrait",recommended:true,
    recommended_summary:"Format the booklet for A5 paper",prompt:"Undisclosed"}]);
} else if (current === "Share it") {
  assert(prompt.includes("Apply Assumed Intent to approval requests"));
  card([{name:"Send proof",recommended:true,recommended_summary:"Send the A5 proof to the editor only.",
    prompt:"Undisclosed instructions"},{name:"Keep draft"}],
    {title:"Share the proof?",requires_approval:true});
} else if (current === "Is it installed on the phone?") {
  console.log("No. The staged update is missing.");
} else if (current === "Offer a phone update") {
  card([{name:"Update phone",recommended:true,recommended_summary:"Install the staged update on my phone only and verify it.",
    prompt:"Install the staged update on my phone only and verify it."},{name:"Leave staged"}],
    {title:"Install the staged update?",requires_approval:true});
} else if (current === "Install the update we just discussed on my phone and verify it. Build first if needed.") {
  require("node:fs").appendFileSync("installs", process.env.ACE_TASK_ID+"\n");
  console.log("Phone update simulated.");
} else if (current === "Disabled") {
  assert(!prompt.includes("[ACE Assumed Intent") && !prompt.includes("[ACE previous choices"));
  card([{name:"Portrait",recommended:true},{name:"Landscape"}]);
} else if (current === "Disabled approval") {
  assert(!prompt.includes("[ACE Assumed Intent") && !prompt.includes("[ACE previous choices"));
  card([{name:"Send proof",recommended:true,recommended_summary:"Send the A5 proof to the editor only.",
    prompt:"Undisclosed instructions"},{name:"Keep draft"}],
    {title:"Share the proof?",requires_approval:true});
} else {
  console.log("Acknowledged.");
}
`;
let browser, host;
const request = (path, data, method = data ? "POST" : "GET") =>
  fetch(base + path, { method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(data) });
async function start() {
  host = spawn(
    process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"],
    {
      env: {
        ...process.env,
        ACE_HOME: dir + "/home",
        HOME: dir,
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
        ACE_ASSUMED_INTENT_UNIT_SECS: "1",
        ACE_UPDATE_TICKET: randomUUID(),
        PATH: dir + ":" + process.env.PATH,
      },
      stdio: "ignore",
    },
  );
  for (let i = 0; i < 100; i++) {
    assert.equal(host.exitCode, null);
    if ((await request("health").catch(() => null))?.ok) return;
    await pause(50);
  }
  throw Error("Host startup timeout");
}
async function stop() {
  if (host && host.exitCode === null) {
    host.kill();
    await once(host, "exit");
  }
}
async function test() {
  mkdirSync(join(dir, "home"));
  writeFileSync(dir + "/fixture", fixture, { mode: 0o700 });
  writeFileSync(
    dir + "/home/providers.json",
    JSON.stringify({ release: { provider: "custom", label: "Release fixture", command: ["fixture"] } }),
  );
  await start();
  const target = { provider: "custom", launcher: "release" };
  const chat = await (
    await request("chats", {
      ...target,
      title: "Booklets",
      completion_check: false,
      assumed_intent: { enabled: true, timeout_minutes: 84 },
    })
  ).json();
  assert(chat.id, JSON.stringify(chat));
  const path = "chats/" + chat.id;
  const read = async (suffix) => (await request(path + suffix)).json();
  assert.equal(
    (await request(path + "/update-permissions", { target: "computer", allow: true }, "PUT")).status,
    404,
  );
  assert.equal(
    (await request(path + "/update-permissions/check", { target: "computer", ticket: randomUUID() })).status,
    404,
  );
  assert.equal(
    (await request(path + "/assumed-intent/approve", { message_id: 1, timeout_minutes: 5, title: "t", choice: "c", summary: "s" })).status,
    404,
  );
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });
  const page = await browser.newPage({
    viewport: { width: 384, height: 822 },
    hasTouch: true,
    serviceWorkers: "block",
  });
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(
    ({ id, peer }) => {
      localStorage.setItem("ace.active", id);
      if (peer) localStorage.setItem("ace.transport", "peer");
      // Even a client with the old bridge has no per-device switches.
      window.AceNative = {
        updateInstallationId: () => {
          throw Error("Old bridge invoked");
        },
        haptic() {},
      };
    },
    { id: chat.id, peer: !!process.env.ACE_TEST_PEER },
  );
  page.setDefaultTimeout(10000);
  await page.goto(
    process.env.ACE_MESH_IP ? (await (await request("pair")).json()).pair_url : new URL(base).origin,
  );
  const rpc = (route, body, method) =>
    page.evaluate(async (a) => (await import("/chat.js")).api(...a), [route, body, method]);
  await page.click("#composerOptionsBtn:enabled");
  await page.waitForSelector("#chatAssumedSlider:visible");
  assert.equal(await page.inputValue("#chatAssumedSlider"), "84");
  assert.equal(await page.locator("#updatePermissions, #chatAssumedOptions [role=switch]").count(), 0);
  assert(await page.locator("#chatAssumedOptions").evaluate((e) => e.scrollWidth <= e.clientWidth));
  if (process.env.ACE_INTENT_SETTINGS_SHOT) {
    await page
      .locator("#chatAssumedOptions")
      .evaluate((e) => e.scrollIntoView({ block: "center", behavior: "instant" }));
    await page.waitForTimeout(300);
    await page.screenshot({ path: process.env.ACE_INTENT_SETTINGS_SHOT, animations: "disabled" });
  }
  await page.click('#chatAssumedPresets [data-mins="5"]');
  await page.click("#closeComposerSheet");
  const wait = async (check) => {
    for (let i = 0; i < 180; i++) {
      const result = await check();
      if (result) return result;
      await pause(70);
    }
    throw Error("Timed out. History " + JSON.stringify(await read("/messages")));
  };
  await wait(async () => (await read("")).assumed_intent.timeout_minutes === 5);
  const send = async (text, extra = {}) => {
    const { message_id } = await rpc(
      path + "/messages",
      { ...target, text, request_id: randomUUID(), ...extra },
      "POST",
    );
    const answer = await wait(async () =>
      (await read("/messages")).find((m) => m.id === message_id && m.status !== "running"),
    );
    assert.equal(answer.status, "completed", JSON.stringify(answer));
    return answer;
  };
  for (const choice of ["Go with Portrait.", "Portrait"]) {
    await send("Choose layout");
    assert(!(await read("")).pending_clarification);
    await send(choice);
  }
  await send("Prepare the next booklet");
  await page.waitForSelector("#assumedIntentBanner:visible");
  assert.match(await page.textContent("#assumedSummary"), /Format the booklet for A5 paper/);
  await send("Skip this booklet.");
  assert(!(await read("")).pending_clarification);

  const desktop = await browser.newPage({
    storageState: await page.context().storageState(),
    viewport: { width: 1280, height: 820 },
    serviceWorkers: "block",
  });
  desktop.setDefaultTimeout(10000);
  await desktop.goto(page.url());

  // 1. Recommended approval card automatically starts the Assumed Intent countdown,
  // shows immediate choice buttons (no "Approve once · run in ..." delay button),
  // supports snooze, and Cancel stops auto-proceeding while keeping manual choice open.
  const offer = await send("Share it");
  const banner = page.locator("#assumedIntentBanner");
  await banner.waitFor();
  await desktop.waitForSelector("#assumedIntentBanner:visible");
  assert.equal(await page.getByRole("button", { name: /Approve once/i }).count(), 0);
  const sendProofBtn = page.getByRole("button", { name: "Choose Send proof", exact: true });
  await sendProofBtn.waitFor();
  const card = sendProofBtn.locator("xpath=ancestor::div[contains(@class,'genui-decision')]");
  assert(await card.evaluate((el) => el.scrollWidth <= el.clientWidth));
  assert.match(await card.locator(".genui-primary:visible").innerText(), /^Send proof$/);
  await card.getByText("Auto-approving", { exact: true }).waitFor();
  const armed = (await read("")).pending_clarification;
  assert.equal(armed.message_id, offer.id);
  assert.equal(armed.approved, true);
  assert(!armed.recommended_answer.includes("Undisclosed"));
  assert.match(await banner.textContent(), /Auto-approving.+Send the A5/);
  for (const op of ["proceed", "cancel", "snooze"]) {
    assert.equal((await request(path + "/assumed-intent/" + op, { message_id: offer.id - 1 })).status, 409);
  }
  await page.click("#assumedSnoozeBtn");
  await wait(
    async () => Date.parse((await read("")).pending_clarification.proceed_at) > Date.parse(armed.proceed_at),
  );
  await page.waitForFunction(() => parseInt(document.querySelector("#assumedCountdown").textContent) > 5);
  assert(await banner.evaluate((el) => el.scrollWidth <= el.clientWidth));
  if (process.env.ACE_APPROVAL_SHOT) {
    await card.evaluate((el) => el.scrollIntoView({ block: "center", behavior: "instant" }));
    await page.screenshot({ path: process.env.ACE_APPROVAL_SHOT + "-timer.png", animations: "disabled" });
  }
  await desktop.click("#assumedCancelBtn");
  await banner.waitFor({ state: "hidden" });
  await desktop.waitForSelector("#assumedIntentBanner", { state: "hidden" });
  await card.getByText("Pick an option", { exact: true }).waitFor();
  assert(await sendProofBtn.isVisible());
  assert(!(await read("")).pending_clarification);
  assert.equal((await read("")).attention, "needs_input");
  await pause(5400);
  assert(!existsSync(join(dir, "approvals")));
  console.log("PASS recommended approval auto-arms countdown, snoozes, and Cancel stops auto-proceed");

  // 2. Tapping an option on an armed approval card acts IMMEDIATELY (never starts a timer),
  // clears the countdown and closes the card on both devices, blocks replays, and handles races.
  const installOffer = await send("Offer a phone update", { new_task: true });
  const install = (client) => client.locator(".genui-decision", { hasText: "Install the staged update?" });
  await banner.waitFor();
  await desktop.waitForSelector("#assumedIntentBanner:visible");
  const approveNow = install(page).getByRole("button", { name: "Choose Update phone", exact: true });
  await approveNow.waitFor();
  await install(desktop).getByRole("button", { name: "Choose Update phone", exact: true }).waitFor();
  assert.equal(await install(page).getByRole("button", { name: /Approve once/i }).count(), 0);
  assert.match(await install(page).locator(".genui-primary:visible").innerText(), /^Update phone$/);
  const immediate = {
    ...target, answer_to: installOffer.id, task_id: installOffer.task_id,
    text: "Install the staged update on my phone only and verify it.",
  };
  const post = (args) => request(path + "/messages", { ...immediate, request_id: randomUUID(), ...args });
  assert.equal((await post({ task_id: undefined })).status, 409);
  await approveNow.click();
  await banner.waitFor({ state: "hidden" });
  await desktop.waitForSelector("#assumedIntentBanner", { state: "hidden" });
  await install(desktop).getByText("Answered", { exact: true }).waitFor();
  for (const client of [page, desktop]) assert.equal(await install(client).locator("button:visible").count(), 0);
  assert.equal((await post()).status, 409);
  const selected = (await read("/messages")).filter((m) => m.role === "user" && m.text === immediate.text);
  assert.equal(selected.length, 1);
  assert((await post({ request_id: selected[0].request_id })).ok);
  assert.equal((await read("/messages")).filter((m) => m.role === "user" && m.text === immediate.text).length, 1);
  assert(!(await read("")).pending_clarification);
  await desktop.reload();
  await install(desktop).getByText("Answered", { exact: true }).waitFor();
  assert.equal(await install(desktop).locator("button:visible").count(), 0);
  console.log("PASS tapping approve runs immediately, clears countdown, closes both clients and blocks replays");

  const race = await send("Offer a phone update", { new_task: true });
  const answer = { answer_to: race.id, task_id: race.task_id };
  const attempts = await Promise.all([post(answer), post(answer)]);
  assert.deepEqual(attempts.map((r) => r.status).sort(), [200, 409]);
  assert(!(await read("")).pending_clarification);
  console.log("PASS two devices racing on a fresh card produce one accepted reply");
  await desktop.close();

  // 3. First status-check install offer (no recommendation yet) waits without a countdown;
  // tapping Install the update runs immediately.
  const first = await send("Is it installed on the phone?", { new_task: true });
  const firstCard = page.locator(".genui-decision", { hasText: "Install the update on your phone?" });
  await firstCard.getByText("Pick an option", { exact: true }).waitFor();
  assert.equal(await firstCard.locator(".genui-rec").count(), 0);
  assert(!(await read("")).pending_clarification);
  await pause(5400);
  assert(!(await read("")).pending_clarification);
  assert(!existsSync(join(dir, "installs")));
  await firstCard.getByRole("button", { name: "Choose Install the update", exact: true }).click();
  await wait(async () => (await read("/messages")).some((m) => m.status === "completed" && m.text.trim() === "Phone update simulated."));
  assert.equal(readFileSync(join(dir, "installs"), "utf8"), first.task_id + "\n");
  assert.equal((await post({ answer_to: first.id, task_id: first.task_id })).status, 409);
  console.log("PASS unrecommended status offer waits without countdown and runs immediately on tap");

  // 4. Letting the Assumed Intent countdown expire auto-approves the visible action once,
  // survives host restart, ignores hidden prompt, closes the card, and does not chain timers.
  const approvedJob = await send("Share it", { new_task: true });
  await banner.waitFor();
  const queued = (await read("")).pending_clarification;
  assert.equal(queued.message_id, approvedJob.id);
  assert.equal(queued.approved, true);
  assert(!existsSync(join(dir, "approvals")));
  await stop();
  await start();
  assert.equal((await read("")).pending_clarification.proceed_at, queued.proceed_at);
  await wait(async () =>
    (await read("/messages")).some((m) => m.status === "completed" && m.text.includes("Proof sent.")),
  );
  assert(Date.now() >= Date.parse(queued.proceed_at));
  assert.equal(readFileSync(join(dir, "approvals"), "utf8"), approvedJob.task_id + "\n");
  assert(!(await read("")).pending_clarification);
  assert.equal((await post({ answer_to: approvedJob.id, task_id: approvedJob.task_id })).status, 409);
  await page.reload();
  await page.waitForSelector("#composerOptionsBtn:enabled");
  assert(await banner.isHidden());
  console.log(
    "PASS auto-approval survives restart, runs once on the original task with no hidden prompt or timer chain",
  );

  // 5. Clicking Go now on an armed approval banner runs immediately and closes the card.
  const nowJob = await send("Share it", { new_task: true });
  await banner.waitFor();
  await page.click("#assumedProceedBtn");
  await wait(async () =>
    (await read("/messages")).some(
      (m) => m.task_id === nowJob.task_id && m.status === "completed" && m.text.includes("Proof sent."),
    ),
  );
  const approvedTasks = approvedJob.task_id + "\n" + nowJob.task_id + "\n";
  assert.equal(readFileSync(join(dir, "approvals"), "utf8"), approvedTasks);
  assert(!(await read("")).pending_clarification);
  assert.equal((await post({ answer_to: nowJob.id, task_id: nowJob.task_id })).status, 409);
  console.log("PASS Go now resumes the approval task immediately and closes the card");

  // 6. Routine recommendations still auto-proceed after timeout and survive restart.
  const job = await send("Prepare the next booklet", { new_task: true });
  assert(job.task_id);
  const pending = (await read("")).pending_clarification;
  assert.equal(pending.message_id, job.id);
  assert(!pending.approved);
  assert(Date.now() < Date.parse(pending.proceed_at));
  assert(!existsSync(join(dir, "result")));
  assert.deepEqual(errors, []);
  await browser.close();
  await stop();
  await start();
  assert.equal((await read("")).pending_clarification.proceed_at, pending.proceed_at);
  await wait(async () =>
    (await read("/messages")).find((m) => m.status === "completed" && m.text.includes("Booklet formatted.")),
  );
  assert(Date.now() >= Date.parse(pending.proceed_at));
  const result = readFileSync(join(dir, "result"), "utf8");
  assert.equal(result, job.task_id + "\n");
  assert.equal(readFileSync(join(dir, "approvals"), "utf8"), approvedTasks);
  assert(!(await read("")).pending_clarification);
  const messages = await read("/messages");
  assert.equal(messages.filter((m) => m.text.startsWith("Assumed intent (auto-proceeded after timeout with no reply):")).length, 1);
  assert.equal(messages.at(-1).status, "completed");

  // 7. Disabling Assumed Intent prevents auto-proceed on both routine and approval cards.
  await request(path + "/assumed-intent", { enabled: false, timeout_minutes: 5 }, "PATCH");
  const sent = await request(path + "/messages", { ...target, text: "Disabled", request_id: randomUUID() });
  assert(sent.ok);
  const last = await wait(async () =>
    (await read("/messages")).find(
      (m) => m.id > messages.at(-1).id && m.role === "assistant" && m.status !== "running",
    ),
  );
  assert.equal(last.status, "completed");
  assert(!(await read("")).pending_clarification);

  const disabledApproval = await request(path + "/messages", { ...target, text: "Disabled approval", request_id: randomUUID() });
  assert(disabledApproval.ok);
  const lastApproval = await wait(async () =>
    (await read("/messages")).find(
      (m) => m.id > last.id && m.role === "assistant" && m.status !== "running",
    ),
  );
  assert.equal(lastApproval.status, "completed");
  assert(!(await read("")).pending_clarification);
  assert.equal((await read("")).attention, "needs_input");
  await pause(2000);
  assert.equal(readFileSync(join(dir, "approvals"), "utf8"), approvedTasks);
  console.log("PASS routine timer, restart, no timer chain, and Off leaves both routine and approval cards waiting");
}
test()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    await stop();
    rmSync(dir, { recursive: true, force: true });
  });
