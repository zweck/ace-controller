// Exercise the phone UI with a disposable host. No model calls or real provider logins.
const { chromium } = require("playwright");
const { mkdtempSync, mkdirSync, writeFileSync, rmSync } = require("node:fs");
const { spawn } = require("node:child_process");
const { setTimeout: pause } = require("node:timers/promises");
const assert = require("node:assert/strict");
const dir = mkdtempSync("/tmp/ace-picker-");
const port = process.env.ACE_TEST_PORT || "17858";
const base = "http://127.0.0.1:" + port;
const cases = [
  ["codex", "on-request", "danger-full-access"],
  ["antigravity", "default", "full-access"],
  ["claude_code", "default", "bypassPermissions"],
  ["grok", "default", "bypassPermissions"],
  ["aider", "ask", "auto"],
  ["open_code", "build", "auto"],
  ["gemini_cli", "default", "yolo"],
  ["copilot", "ask", "allow-all"],
  ["muse", "on-request", "yolo"],
  ["hermes", "ask", "yolo"],
  ["pi", null, "standard-tools"],
];
let browser, server;
async function run() {
  mkdirSync(dir + "/home");
  for (const cli of ["codex","agy","claude","grok","aider","opencode","gemini","copilot","muse","hermes","pi"]) {
    writeFileSync(dir + "/" + cli, "#!/bin/sh\nexit 0\n", {mode:0o700});
  }
  writeFileSync(dir + "/home/providers.json", JSON.stringify({
    named: {provider:"antigravity", label:"Print only", command:["agy"]},
    other: {provider:"custom", label:"Custom", command:["codex"], mode_flag:"--mode", modes:["auto","full-access"]},
  }));
  server = spawn(process.env.ACE_TEST_BIN || "./target/release-min/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"],
    {env:{...process.env, HOME:dir, ACE_HOME:dir+"/home", PATH:dir+":"+process.env.PATH,
      ACE_NO_VOICE_DISCOVERY:"1", ACE_NO_DESKTOP_NOTIFY:"1"}, stdio:"ignore"});
  for (let i=0; i<100; i++) {
    assert.equal(server.exitCode, null);
    if (await fetch(base+"/api/health").catch(()=>false)) break;
    await pause(50);
  }
  const chat = await (await fetch(base+"/api/chats", {method:"POST",headers:{"Content-Type":"application/json"},
    body: JSON.stringify({provider:"antigravity", mode:"auto", title:"Permission check"})})).json();
  const saved = async () => (await (await fetch(base+"/api/chats/"+chat.id)).json()).mode;
  assert.equal(await saved(), "auto");
  browser = await chromium.launch({executablePath:process.env.CHROMIUM || "/usr/bin/chromium", args:["--no-sandbox"]});
  const page = await browser.newPage({viewport:{width:344,height:780},hasTouch:true,serviceWorkers:"block"});
  const errors = [];
  page.on("pageerror",e => errors.push(e.message));
  page.setDefaultTimeout(6000);
  await page.addInitScript(id => localStorage.setItem("ace.active", id), chat.id);
  const open = async () => {
    await page.waitForFunction(() => !document.querySelector("#turnOptions").disabled);
    await page.click("#composerOptionsBtn");
    await page.waitForSelector("#turnOptions .permission-options");
  };
  await page.goto(base);
  await open();
  const full = page.locator('#turnOptions [data-permission="full"]');
  assert.equal(await page.inputValue("#chatMode"), "auto");
  assert.match(await page.innerText("#composerModeHint"), /Auto \(sandboxed\)/);
  const shot = async name => {
    if (process.env.ACE_CONTROL_SHOTS) await page.screenshot({path:process.env.ACE_CONTROL_SHOTS+"/"+name+".png", animations:"disabled"});
  };
  await shot("saved");
  await full.click();
  await page.waitForSelector('#turnOptions [data-permission="full"][aria-pressed=true]');
  assert.equal(await saved(), "full-access");
  await page.reload();
  await open();
  assert.equal(await full.getAttribute("aria-pressed"), "true");
  await shot("full");
  await page.click('#turnOptions [data-permission="ask"]');
  await page.waitForSelector('#turnOptions [data-permission="ask"][aria-pressed=true]');
  assert.equal(await saved(), "default");
  await shot("ask");
  console.log("PASS saved sandbox, Don’t ask switch, reload and return to Ask");
  // Verify all built-in providers default to Don't ask (even after switching a chat to Ask
  // or with legacy localStorage settings) while remembering effort and keeping saved chats intact.
  await page.evaluate(() => {
    localStorage.setItem("ace.settings.codex", JSON.stringify({ provider: "codex", mode: "dontAsk", effort: "high" }));
    localStorage.setItem("ace.settings.claude_code", JSON.stringify({ provider: "claude_code", mode: "acceptEdits" }));
  });
  await page.click("#tune");
  const mode = page.locator("#profileMode");
  const ask = page.locator('#profileDialog [data-permission="ask"]');
  const allow = page.locator('#profileDialog [data-permission="full"]');
  for (const [id, askId, fullId] of cases) {
    await page.selectOption("#profileAgent", id);
    assert.equal(await mode.inputValue(), fullId, id);
    assert.equal(await allow.getAttribute("aria-pressed"), "true", id);
    assert.equal(await ask.isDisabled(), !askId, id);
    if (id === "codex") {
      assert.equal(await page.inputValue("#profileEffort"), "high");
    }
    if (askId) {
      await ask.click();
      assert.equal(await mode.inputValue(), askId, id);
      assert.equal(await allow.getAttribute("aria-pressed"), "false", id);
    }
    await allow.click();
    assert.equal(await mode.inputValue(), fullId, id);
    assert.equal(await allow.getAttribute("aria-pressed"), "true", id);
    assert.match(await page.innerText("#modeHelp"), /Full access/);
    assert.ok(await page.locator("#profileDialog").evaluate(e => e.scrollWidth <= e.clientWidth));
    if (id === "codex") {
      await page.click("#profileDialog .permission-advanced");
      await mode.selectOption("dontAsk");
      assert.equal(await mode.locator("option:checked").innerText(), "Workspace only");
      await page.click("#profileDialog .permission-advanced");
      assert.equal(await allow.getAttribute("aria-pressed"), "false");
    }
  }
  await page.selectOption("#profileAgent", "@named");
  assert.equal(await mode.inputValue(), "auto");
  assert.ok(await allow.isHidden());
  assert.ok(await mode.isVisible());
  await page.selectOption("#profileAgent", "@other");
  assert.equal(await mode.inputValue(), "");
  assert.ok(await allow.isHidden());
  assert.ok(await mode.isVisible());
  assert.equal(await saved(),"default");
  await page.keyboard.press("Escape");
  // Starting a brand-new chat defaults to Don't ask even when the previous chat was Ask.
  await page.click("#historyButton");
  await page.click("#newButton");
  await open();
  assert.equal(await page.inputValue("#chatMode"), "full-access");
  assert.equal(await full.getAttribute("aria-pressed"), "true");
  assert.deepEqual(errors, []);
  console.log("PASS all 11 permission mappings default to Don’t ask, new chat reset, Pi limitation, native and custom launchers");
}
run().catch(e=>{console.error(e);process.exitCode=1}).finally(async()=>{
  if (browser) await browser.close();
  server?.kill();
  rmSync(dir, {recursive:true,force:true});
});
