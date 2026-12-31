// Real isolated host, deterministic historical activity and a scripted Codex stream.
const assert = require("node:assert/strict");
const { spawn, execFileSync } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");

const dir = mkdtempSync("/tmp/ace-stats-test-");
const port = process.env.ACE_TEST_PORT || "17881";
const origin = "http://127.0.0.1:" + port;
const peer = Boolean(process.env.ACE_TEST_PEER);
const shots = process.env.ACE_STATS_SHOTS;
const errors = [];
let browser, host;

const fixture = `#!/usr/bin/env node
if (process.argv.includes("--version")) process.exit();
const send = x => console.log(JSON.stringify(x));
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {method,id} = JSON.parse(line);
  if (method === "initialize") send({id,result:{}});
  if (method === "thread/start") send({id,result:{
    thread:{id:"t"},sandbox:{type:"workspaceWrite"},approvalPolicy:"never"
  }});
  if (method !== "turn/start") return;
  send({id,result:{turn:{id:"a"}}});
  for (const [threadId,turnId,totalTokens] of [["t","a",10],["t","a",43],["t","b",500],["u","a",900]]) {
    send({method:"thread/tokenUsage/updated",params:{threadId,turnId,tokenUsage:{total:{totalTokens}}}});
  }
  send({method:"item/completed",params:{threadId:"t",turnId:"a",item:{id:"one",type:"agentMessage",text:"Done"}}});
  send({method:"turn/completed",params:{threadId:"t",turn:{id:"a",status:"completed"}}});
});`;

async function api(path, body) {
  const res = await fetch(origin + "/api/" + path, {
    method: body ? "POST" : "GET", headers: {"Content-Type":"application/json"}, body:JSON.stringify(body),
  });
  assert(res.ok, path + " " + res.status);
  return res.json();
}

function history() {
  execFileSync("python3", ["-c", `
import datetime, sqlite3, json, sys, uuid
db = sqlite3.connect(sys.argv[1])
today = datetime.datetime.now(datetime.timezone.utc)
targets = [json.dumps(dict(provider=p)) for p in ["codex","claude_code","gemini_cli","open_code","pi"]]
contexts = [str(uuid.uuid4()) for _ in range(23)]
for i,c in enumerate(contexts):
    db.execute("INSERT INTO chats(id,title,target,workspace_path,updated_at,archived) VALUES(?,?,?,?,?,1)",
               (c,"private title",targets[4],"private path "+str(i%5),today.isoformat()))
for age,n in enumerate([12,24,19,35,26,12,0,8,18,30,15,10,9,17,12,0,0,27,10,16,22,15,9,11,0,7,13,18,8,6,10,11,7,0,9]):
    date = (today - datetime.timedelta(days=age)).isoformat()
    for i in range(n):
        c = contexts[(i+age)%len(contexts)]
        req = str(uuid.uuid4())
        idx = (i*7+age*5)%19
        p = 0 if idx < 9 else 1 if idx < 14 else 2 if idx < 17 else 3 if idx < 18 else 4
        target = targets[p]
        def msg(role, state="completed"):
            return db.execute("INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id) VALUES(?,?,?,?,?,?,?)",
                              (c,role,target,"private body",state,date,req)).lastrowid
        msg("user")
        reply = msg("assistant","stopped" if i==22 else "completed")
        task = str(uuid.uuid4()) if i%3==0 else None
        db.execute("INSERT INTO chat_assignments VALUES(?,?,?,?,?)",(c,req,task,reply,int(i%5==0)))
        if task and i%2: msg("check")
        if p!=4 and age<=24:
            db.execute("INSERT INTO chat_token_usage(message_id,provider,tokens) VALUES(?,?,?)",(reply,json.dumps(json.loads(target)["provider"]),1500+idx*103+age*177))
db.commit()
`, dir + "/home/ace.db"]);
}

async function run() {
  writeFileSync(dir + "/codex", fixture, {mode:0o700});
  host = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon","--host","127.0.0.1","--port",port,"--workspace",dir,"--no-qr"], {
      env:{...process.env, TZ:"UTC", HOME:dir, ACE_HOME:dir+"/home", CODEX_HOME:dir+"/.codex", PATH:dir+":"+process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY:"1", ACE_NO_VOICE_DISCOVERY:"1"}, stdio:"ignore",
    });
  for (let i=0; i<100 && !await api("health").catch(() => false); i++) await pause(50);
  assert.equal(host.exitCode, null);
  const workspace = (await api("workspaces")).items.find(w => w.path === dir);
  assert(workspace, "Expected disposable host");
  assert.deepEqual((await api("stats")).history, []);
  assert.equal((await fetch(origin+"/api/stats?days=999")).status,400);
  const target = {provider:"codex",mode:"dontAsk"};
  const chat = await api("chats", {...target, workspace_id:workspace.id, completion_check:false});
  browser = await chromium.launch({executablePath:process.env.CHROMIUM || "/usr/bin/chromium",args:["--no-sandbox"]});
  const page = await browser.newPage({viewport:{width:1366,height:900}, colorScheme:"dark", hasTouch:true, serviceWorkers:"block"});
  page.setDefaultTimeout(10000);
  page.on("pageerror", e => errors.push(e.message));
  if (peer) page.on("request", r => { if (r.url().includes("/api/stats")) errors.push("HTTP "+r.url()); });
  await page.addInitScript(({id,peer}) => {
    localStorage.setItem("ace.active",id);
    if (peer) localStorage.setItem("ace.transport","peer");
  },{id:chat.id,peer});
  const shot = async name => {
    if (shots) await page.screenshot({path:shots+"/"+name+".png",animations:"disabled"});
  };
  await page.goto(origin);
  await page.waitForSelector("#attachBtn:enabled");
  await page.fill("#draft","Preserve this draft");
  await page.click("#statsButton");
  await page.getByText("No activity in this period").waitFor();
  await page.keyboard.press("Escape");
  assert.equal(await page.inputValue("#draft"),"Preserve this draft");
  await api("chats/"+chat.id+"/messages",{...target,request_id:randomUUID(),text:"test token counts",new_task:true});
  for (let i=0; i<100 && !(await api("stats")).history[0]?.tokens; i++) await pause(80);
  assert.equal((await api("stats")).history[0].tokens,43);
  history();
  const stats = await api("stats");
  assert.equal(stats.contexts,24);
  assert(!JSON.stringify(stats).includes("private"));
  const total = data => data.history.reduce((n,r)=>n+r.runs,0);
  const expected = total(stats);
  assert(total(await api("stats?days=0"))>expected);
  await page.click("#statsButton");
  await page.waitForSelector("#statsContent");
  assert.equal(await page.locator("#statsOverview strong").first().textContent(),String(expected));
  assert.equal(await page.locator("#statsOverview strong").nth(1).getAttribute("title"),
    await page.evaluate(n => n.toLocaleString(), stats.history.reduce((n,r)=>n+(r.tokens||0),0)));
  const bars = page.locator(".stats-column");
  assert.equal(await bars.count(),30);
  await page.mouse.move(1,1);
  await shot("desktop");
  await page.click('.stats-provider[data-key="claude_code"]');
  assert.match(await page.innerText("#statsCaption"),/Claude/);
  await page.locator(".stats-bars").focus();
  await page.keyboard.press("Home");
  await page.keyboard.press("ArrowRight");
  assert.equal(await page.getAttribute(".stats-bars","aria-valuenow"),"2");
  await page.click("#statsReset");
  await page.click('[data-metric="tokens"]');
  assert(await page.locator('.stats-provider[data-key="pi"]').isDisabled());
  await page.click('[data-days="7"]');
  await page.waitForFunction(() => document.querySelectorAll(".stats-column").length===7);
  await page.click('[data-days="90"]');
  await page.waitForFunction(() => document.querySelectorAll(".stats-column").length===13);
  await page.click('[data-days="0"]');
  await page.waitForFunction(() => document.querySelectorAll(".stats-column").length===35);
  await page.locator(".stats-bars").focus();
  await page.keyboard.press("Home");
  assert.match(await page.innerText(".stats-tip"),/No report/);
  assert(await page.evaluate(()=>window.__aceTaskBack()));
  assert.equal(await page.inputValue("#draft"),"Preserve this draft");
  await page.setViewportSize({width:390,height:844});
  await page.emulateMedia({colorScheme:"light",reducedMotion:"reduce"});
  await page.evaluate(()=> {
    localStorage.setItem("ace.uiScale","106");
  });
  await page.reload();
  await page.waitForSelector("#attachBtn:enabled");
  await page.tap("#historyButton");
  await page.tap("#statsButton");
  await page.waitForSelector("#statsContent");
  await shot("phone");
  await page.tap('[data-metric="tokens"]');
  await page.locator(".stats-column").last().tap();
  await page.waitForSelector(".stats-tip:visible");
  await shot("tokens");
  for (const width of [320,360,415,740,785,920,1280]) {
    await page.setViewportSize({width,height:780});
    await page.evaluate(()=>document.documentElement.style.setProperty("--ui-scale","1.25"));
    const overflow = await page.evaluate(()=> ["statsDialog","statsContent","statsOverview","statsProviders","statsBreakdown","statsRange"]
      .filter(id => {const el=document.getElementById(id); return el.scrollWidth > el.clientWidth+1;}));
    assert.deepEqual(overflow,[], "Overflow at "+width+": "+overflow);
  }
  await page.click("#statsDialog [data-close]");
  if (!peer) {
    await page.route("**/api/stats?*",route=>route.fulfill({status:404}));
    await page.click("#statsButton");
    await page.getByText("Usage unavailable").waitFor();
    await page.unroute("**/api/stats?*");
    await page.click("#statsRefresh");
    await page.waitForSelector("#statsContent");
    await page.click("#statsDialog [data-close]");
  }
  // Simulate a host with years of retained replies from before token tracking.
  execFileSync("python3", ["-c", `
import sqlite3,sys
db=sqlite3.connect(sys.argv[1])
db.execute("DELETE FROM chat_token_usage")
db.execute("UPDATE messages SET created_at=strftime('%Y-%m-%dT%H:%M:%SZ','now','-5 years') WHERE request_id=(SELECT request_id FROM messages ORDER BY created_at LIMIT 1)")
db.commit()
`,dir+"/home/ace.db"]);
  await page.click("#statsButton");
  await page.waitForSelector("#statsContent");
  assert.equal(await page.locator("#statsOverview strong").nth(1).textContent(),"—");
  await page.click('[data-days="0"]');
  await page.waitForFunction(() => document.querySelectorAll(".stats-column").length===6);
  await page.click('[data-metric="tokens"]');
  await page.getByText(/Older chats have run counts only/).waitFor();
  assert.deepEqual(errors,[]);
  console.log("PASS",peer?"WebRTC":"HTTP","provider history, token reporting, date ranges, mobile layout, keyboard, draft and back");
}
run().catch(e=>{console.error(e,errors);process.exitCode=1;}).finally(async()=>{
  await browser?.close();
  if (host?.exitCode===null) { host.kill(); await once(host,"exit"); }
  rmSync(dir,{recursive:true,force:true});
});
