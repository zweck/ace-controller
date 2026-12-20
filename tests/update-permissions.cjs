// Run on a disposable private test interface (ACE_MESH_IP). Only the fixture
// provider runs. No adb, system service or installed copy of ACE is touched.
const assert = require("node:assert/strict");
const { chromium } = require("playwright");
const { spawn } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, writeFileSync, rmSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { join } = require("node:path");
const mesh = process.env.ACE_MESH_IP, port = process.env.ACE_TEST_PORT || "17863";
assert(mesh, "Set ACE_MESH_IP to the isolated test address");
const dir = mkdtempSync("/tmp/ace-updates-");
const base = "http://127.0.0.1:" + port + "/api/";
const marker = randomUUID();
const fixture = String.raw`#!/usr/bin/env node
const {execFileSync} = require("node:child_process");
const prompt = process.argv.at(-1);
if (prompt === "--version") process.exit(0);
const saved = prompt.split("[ACE saved update permissions]")[1] || "";
const check = (...args) => JSON.parse(execFileSync(process.env.ACE_CLI,
  ["update-permission", ...args], {encoding:"utf8"})).allowed;
const phone = id => check("android", "--installation-id", id);
const current = prompt.split(/(?:Current user|User) message:\n/).at(-1).split("\n\n[ACE Assumed Intent")[0];
if (current === "Choose an ACE button size") {
  const fence = String.fromCharCode(96).repeat(3);
  console.log(fence+"ace-ui\n"+JSON.stringify({kind:"decision",title:"Which size?",
    options:[{name:"Medium",recommended:true},{name:"Large"}]})+"\n"+fence);
} else if (current === "Installed on my Fold?" && !saved && !process.env.ACE_UPDATE_TICKET) {
  console.log("No. Your Fold has the previous build.");
} else if (current === "Update ACE via delegation" && prompt.includes("main ACE chat") && saved) {
  console.log(prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0]);
} else {
  const android = phone(process.env.TEST_MARKER);
  const computer = check("computer");
  if (saved.includes("update-permission android") !== android ||
      saved.includes("update-permission computer") !== computer ||
      phone(require("node:crypto").randomUUID())) throw Error("Incorrect permissions");
  console.log("Verified " + (android ? "Android " : "") + (computer ? "computer " : "") + "checks");
}
`;
let browser, host;
const request = (path, data, method = data ? "POST" : "GET") =>
  fetch(base + path, { method, headers: {"Content-Type":"application/json"}, body: JSON.stringify(data) });
async function start() {
  host = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"],
    { env: { ...process.env, ACE_HOME: dir + "/home", HOME:dir, ACE_NO_DESKTOP_NOTIFY:"1", ACE_NO_VOICE_DISCOVERY:"1",
      ACE_ASSUMED_INTENT_UNIT_SECS:"1", TEST_MARKER:marker, ACE_UPDATE_TICKET:randomUUID(), PATH:dir+":"+process.env.PATH },
      stdio:"ignore" });
  for (let i=0;i<100;i++) {
    assert.equal(host.exitCode,null);
    if ((await request("health").catch(()=>null))?.ok) return;
    await pause(50);
  }
  throw Error("Host startup timeout");
}
async function stop() {
  if (host && host.exitCode === null) { host.kill(); await once(host,"exit"); }
}
async function test() {
  for (const path of ["crates/ace-daemon/Cargo.toml", "android/src/sh/ace/controller/AceActivity.java", "home/providers.json"]) {
    mkdirSync(join(dir,path,".."), {recursive:true});
    writeFileSync(join(dir,path),"");
  }
  writeFileSync(dir+"/fixture",fixture,{mode:0o700});
  writeFileSync(dir+"/home/providers.json",JSON.stringify({release:{provider:"custom",label:"Release fixture",command:["fixture"]}}));
  await start();
  const target = {provider:"custom",launcher:"release"};
  const chat = await (await request("chats",{...target, title:"ACE Controller", completion_check:false,
    assumed_intent:{enabled:true,timeout_minutes:1}})).json();
  assert(chat.id, JSON.stringify(chat));
  const path = "chats/" + chat.id;
  const perms = path + "/update-permissions";
  assert.equal((await request(perms)).status,403);
  assert.equal((await request(perms,{target:"computer",allow:true,revision:randomUUID()},"PUT")).status,403);
  browser = await chromium.launch({executablePath:process.env.CHROMIUM || "/usr/bin/chromium",args:["--no-sandbox"]});
  const page = await browser.newPage({viewport:{width:384,height:822},hasTouch:true,serviceWorkers:"block"});
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.addInitScript(({id,marker,peer})=>{
    localStorage.setItem("ace.active", id);
    if(peer) localStorage.setItem("ace.transport","peer");
    window.AceNative = {updateInstallationId:()=>marker, haptic(){}};
  },{id:chat.id,marker,peer:!!process.env.ACE_TEST_PEER});
  page.setDefaultTimeout(10000);
  await page.goto((await (await request("pair")).json()).pair_url);
  const rpc = (path, body, method) => page.evaluate(async a=>(await import("/chat.js")).api(...a), [path,body,method]);
  const open = async () => {
    await page.click("#composerOptionsBtn:enabled");
    await page.waitForSelector("#updatePermissions:visible");
  };
  const toggle = async (target, allow, confirm=true) => {
    const selector = "#allow"+target+"Updates";
    if (allow) page.once("dialog",d=>confirm ? d.accept() : d.dismiss());
    await page.click(selector+":enabled");
    await page.waitForSelector(selector+'[aria-checked="'+(allow && confirm)+'"]:enabled');
  };
  const verify = async (text, expected, paired=true) => {
    const body = { ...target, text, request_id:randomUUID() };
    if (paired) await rpc(path+"/messages",body,"POST");
    else assert((await request(path+"/messages",body)).ok);
    for (let i=0;i<120;i++) {
      if (!(await (await request(path)).json()).active_message) break;
      await pause(60);
    }
    const last = (await (await request(path+"/messages")).json()).at(-1);
    assert.equal(last.status, "completed",JSON.stringify(last));
    assert.match(last.text, expected);
    return last;
  };
  await open();
  const initial = await rpc(perms);
  assert(!initial.android && !initial.computer);
  await toggle("Android",true,false);
  assert.deepEqual(await rpc(perms), initial);
  await assert.rejects(rpc(perms,{revision:initial.revision,target:"android",allow:true},"PUT"));
  await toggle("Android",true);
  await assert.rejects(rpc(perms,{revision:initial.revision,target:"computer",allow:true},"PUT"));
  await verify("Change the colour of ACE buttons", /Verified Android checks/);
  await toggle("Computer",true);
  const both = await rpc(perms);
  assert(both.android && both.computer && !JSON.stringify(both).includes(marker));
  assert(await page.locator("#updatePermissions").evaluate(e=>e.scrollWidth<=e.clientWidth));
  if (process.env.ACE_UPDATE_SHOT) {
    await page.locator("#updatePermissions").evaluate(e=>e.scrollIntoView({block:"center",behavior:"instant"}));
    await page.waitForTimeout(300);
    await page.screenshot({path:process.env.ACE_UPDATE_SHOT, animations:"disabled"});
  }
  await page.click("#closeComposerSheet");
  console.log("PASS paired-only controls, explicit confirmation, cancellation, device match and stale write rejection");
  await stop();
  await start();
  await page.reload();
  await open();
  assert.deepEqual(await rpc(perms),both);
  assert((await verify("Update ACE via delegation", /Verified Android computer checks/)).task_id);
  await verify("Choose an ACE button size", /Which size/);
  let timer;
  for (let i=0;i<80;i++) {
    const history = await (await request(path+"/messages")).json();
    if (history.at(-2).text.startsWith("Assumed intent (auto-proceeded") && history.at(-1).status==="completed") {
      timer = history.at(-1);
      break;
    }
    await pause(100);
  }
  assert.equal(timer?.text.trim(),"Verified checks","Timer inherited update permission or did not run");
  await verify("[ACE scheduled run] Build ACE", /Verified checks/);
  await verify("Install the latest build on my Fold", /Verified checks/);
  await verify("Review ACE, status only", /Verified checks/);
  await verify("Change ACE without installing", /Verified checks/);
  await verify("Change ACE from an unpaired CLI", /Verified checks/, false);
  await verify("Installed on my Fold?", /"requires_approval":true/);
  assert(!(await (await request(path)).json()).pending_clarification);
  console.log("PASS restart, delegation, live checks, no grant from timer, status, hold or one-time request");
  await toggle("Android",false);
  assert.equal((await (await request(perms+"/check",{target:"computer",ticket:both.revision})).json()).allowed,false);
  await verify("Update ACE again", /Verified computer checks/);
  await page.click("#chatAssumedIntent");
  await page.waitForFunction(()=>document.querySelector("#chatAssumedIntent").getAttribute("aria-checked")==="false");
  for (let i=0;i<30 && (await rpc(perms)).computer;i++) await pause(50);
  assert.equal((await rpc(perms)).computer,false);
  await page.click("#chatAssumedIntent");
  await page.waitForSelector('#allowComputerUpdates[aria-checked="false"]:visible');
  await verify("Build the ACE update", /Verified checks/);
  assert.deepEqual(errors,[]);
  console.log("PASS independent revocation, pending revision invalidated, disable and re-enable clears grants");
}
test().catch(e=>{console.error(e);process.exitCode=1}).finally(async()=>{
  await browser?.close(); await stop(); rmSync(dir,{recursive:true,force:true});
});
