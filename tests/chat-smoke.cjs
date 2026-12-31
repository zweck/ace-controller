// Run from the repo root with Playwright on NODE_PATH and a release build.
// No model API calls. The fixture CLIs check their argv and working directory.
const { chromium } = require("playwright");
const { mkdtempSync, mkdirSync, writeFileSync, symlinkSync, rmSync, readdirSync } = require("node:fs");
const { spawn, execFileSync } = require("node:child_process");
const { once } = require("node:events");
const { setTimeout: pause } = require("node:timers/promises");
const { randomUUID } = require("node:crypto");
const assert = require("node:assert/strict");
const dir = mkdtempSync("/tmp/ace-suite-");
const port = Number(process.env.ACE_TEST_PORT || 17853),
  host = "http://127.0.0.1:" + port;
const mesh = process.env.ACE_MESH_IP,
  remote = "http://" + mesh + ":" + port;
const fixture = String.raw`#!/usr/bin/env node
const fs=require("node:fs");
const argv=process.argv.slice(2);
const name=process.argv[1].split("/").pop();
const prompt=argv.at(-1);
const log=x=>console.log(JSON.stringify(x));
if(argv.includes("--version")){console.log("test");process.exit()}
if(argv[0]==="login"){console.log("Visit https://auth.openai.com/codex/device and enter code ABCD-1234");process.exit()}
if(argv[0]==="models"){console.log("example/model");process.exit()}
if(!fs.existsSync("marker.txt"))throw Error("Wrong directory");
if(argv[0]==="app-server"){
  const threadId=process.env.ACE_TASK_ID || process.env.ACE_CONTEXT_ID,turnId=String(process.pid);
  const done=(text)=>{
    log({method:"item/completed",params:{threadId,turnId,item:{type:"agentMessage",id:"answer",text}}});
    log({method:"turn/completed",params:{threadId,turn:{id:turnId,status:"completed"}}});
  };
  require("node:readline").createInterface({input:process.stdin}).on("line",line=>{
    const {id,method,params}=JSON.parse(line);
    if(method==="initialize")log({id,result:{}});
    if(method==="thread/start"){
      const validSandbox=params.sandbox==="danger-full-access"||params.sandbox==="workspace-write";
      if(!validSandbox||params.approvalPolicy!=="never"||!params.ephemeral)throw Error("unsafe thread settings");
      const sandboxType=params.sandbox==="danger-full-access"?"dangerFullAccess":"workspaceWrite";
      log({id,result:{thread:{id:threadId},approvalPolicy:"never",sandbox:{type:sandboxType}}});
    }
    if(method==="turn/start"){
      if(!threadId||params.threadId!==threadId)throw Error("Wrong thread");
      log({id,result:{turn:{id:turnId}}});
      log({method:"item/completed",params:{threadId:"sibling",turnId,item:{type:"agentMessage",text:"foreign answer"}}});
      const prompt=params.input[0].text;
      if(!process.env.ACE_TASK_ID && prompt.endsWith("What is the menu for?")){
        const delta=(delta,extra={})=>log({method:"item/agentMessage/delta",
          params:{threadId,turnId,itemId:"answer",delta,...extra}});
        delta("foreign",{threadId:"sibling"});
        delta("stale",{turnId:"previous"});
        delta("Direct ");
        delta("menu 🧭");
        const gate=setInterval(()=>{
          if(!fs.existsSync(__dirname+"/main-next"))return;
          clearInterval(gate);
          done("Direct menu 🧭 explanation");
        },30);
        return;
      }
      if(process.env.ACE_TASK_ID && prompt.endsWith("check delay"))
        log({method:"item/completed",params:{threadId,turnId,item:{type:"fileChange",id:"edit",changes:["private-diff"]}}});
      if(process.env.ACE_TASK_ID && prompt.includes("ACE completion check:") && prompt.includes("check delay"))
        log({method:"item/started",params:{threadId,turnId,item:{type:"reasoning",id:"check",content:["private-thinking"]}}});
      if(prompt.endsWith("status of this project")&&params.effort!=="high")throw Error("Missing effort");
      if(process.env.ACE_TASK_ID && prompt.includes("[ACE parallel work]")){
        const current=prompt.split(/(?:Current user|User) message:\n/).at(-1);
        const part=current.includes("Review the invoice") ? "invoice" : "locales";
        log({method:"item/completed",params:{threadId,turnId,item:{type:"mcpToolCall",
          id:"same-id",tool:"read_"+part,result:"private-result"}}});
        log({method:"item/completed",params:{threadId,turnId,item:{type:"agentMessage",text:"Checking "+part}}});
      }else if(process.env.ACE_TASK_ID && (prompt.endsWith("wait")||prompt.endsWith("while working"))){
        if(prompt.endsWith("menu wait")){
          if(params.summary!=="detailed")throw Error("Missing summary request");
          log({method:"item/completed",params:{threadId:"sibling",turnId,item:{type:"reasoning",summary:["foreign summary"]}}});
          log({method:"item/completed",params:{threadId,turnId:"other",item:{type:"reasoning",summary:["foreign summary"]}}});
          log({method:"item/started",params:{threadId,turnId,item:{type:"reasoning",id:"why"}}});
          log({method:"item/reasoning/textDelta",params:{threadId,turnId,itemId:"why",delta:"private-thought"}});
          log({method:"item/reasoning/summaryTextDelta",params:{threadId,turnId,itemId:"why",delta:"superseded"}});
          log({method:"item/completed",params:{threadId,turnId,item:{type:"reasoning",id:"why",
            summary:["Checking **menu layout**.\n\n- Smaller screens\n- Tablet"],content:["private-reasoning"]}}});
          for (const delta of ["Checking ", "contrast."]) {
            log({method:"item/reasoning/summaryTextDelta",params:{threadId,turnId,itemId:"why2",delta}});
          }
          log({method:"item/completed",params:{threadId,turnId,item:{type:"reasoning",id:"why2",summary:[],content:["private-reasoning"]}}});
          log({method:"item/completed",params:{threadId,turnId,item:{type:"reasoning",id:"why3",summary:[],content:["private-reasoning"]}}});
          log({method:"item/completed",params:{threadId,turnId,item:{type:"mcpToolCall",id:"private-id",
            tool:"list_workspaces",arguments:{token:"private-args"},result:{_meta:"private-result",
            content:[{type:"text",text:"atlas\nnebula <img src=x>"},{type:"image",data:"private-image"}]},durationMs:65}}});
          log({method:"item/completed",params:{threadId,turnId,item:{type:"commandExecution",id:"failed",
            status:"failed",exitCode:7,aggregatedOutput:"Connection refused\nAPI_KEY=private-key",durationMs:1300}}});
          const item={type:"commandExecution",id:"cmd",command:"private-command",aggregatedOutput:"private-output"};
          log({method:"item/started",params:{threadId,turnId,item}});
          log({method:"item/started",params:{threadId:"sibling",turnId,item:{type:"webSearch"}}});
          log({method:"item/started",params:{threadId,turnId:"other",item:{type:"fileChange"}}});
          const more=setInterval(()=>{
            if(!fs.existsSync(__dirname+"/menu-more"))return;
            clearInterval(more);
            log({method:"item/agentMessage/delta",params:{threadId,turnId,itemId:"update",delta:"Still "}});
            log({method:"item/agentMessage/delta",params:{threadId,turnId,itemId:"update",delta:"working 🛠️"}});
            log({method:"item/completed",params:{threadId,turnId,item:{type:"agentMessage",id:"update",text:"Still working 🛠️."}}});
            log({method:"item/completed",params:{threadId,turnId,item:{type:"functionCallOutput",
              id:"next",name:"view_image",output:[{type:"input_image",image_url:"private-result"}]}}});
            log({method:"item/started",params:{threadId,turnId,item}});
          },30);
          const gate=setInterval(()=>{
            if(!fs.existsSync(__dirname+"/menu-next"))return;
            clearInterval(gate);
            log({method:"item/commandExecution/outputDelta",params:{threadId:"sibling",turnId,itemId:"cmd",delta:"foreign"}});
            for (const delta of ["Build ", "passed 🛠️"]) {
              log({method:"item/commandExecution/outputDelta",params:{threadId,turnId,itemId:"cmd",delta}});
            }
            log({method:"item/completed",params:{threadId,turnId,item:{...item,aggregatedOutput:null,exitCode:0}}});
            log({method:"item/completed",params:{threadId,turnId,item:{type:"agentMessage",text:"Menu preview <img src=x> is ready."}}});
          },30);
        }
        log({method:"item/completed",params:{threadId,turnId,item:{type:"agentMessage",text:"Working "+turnId}}});
      }else answer(prompt,done);
    }
    if(method==="turn/steer"){
      if(params.expectedTurnId!==turnId||params.threadId!==threadId)throw Error("Wrong turn");
      log({id,result:{turnId}});
      done("Adjusted in "+turnId+" "+params.input[0].text.split("\n").at(-1));
    }
  });
  return;
}
answer(prompt,text=>log({type:"item.completed",item:{type:"agent_message",text}}));
function answer(prompt,respond){
if(prompt.includes("[ACE UI]")){
  if(!prompt.includes("[ACE replies]") || !prompt.includes("Skip routine skill and tool introductions"))
    throw Error("Missing guidance for the opening of a reply");
  if(/use the ace[- ]controller skill/i.test(prompt))throw Error("Replayed a skill announcement");
  if(process.env.ACE_TASK_ID){
    if(!prompt.includes("You are the ACE task subagent"))throw Error("Missing task identity");
  }else{
    if(!prompt.includes("You are the main ACE chat"))throw Error("Missing main chat identity");
    if(name==="opencode" && prompt.includes("Snooze check migration"))
      return log({type:"text",part:{text:prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0]}});
    if(name==="codex"){
      const marker=prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0];
      const current=prompt.split("Current user message:\n").at(-1).split("\n\n[ACE Assumed Intent")[0];
      if(current==="Installed on my Studio?")return respond("No. Your Studio still has the previous build.");
      if(current.startsWith("Install the update we just discussed on my Studio"))return respond("Simulated Studio update confirmed.");
      if(prompt.endsWith("Review the invoice. Audit translations.")){
        if(!prompt.includes("split_before"))throw Error("Missing routing options");
        return respond(marker+JSON.stringify({split_before:["Audit translations."]}));
      }
      if(prompt.endsWith("The French copy takes priority.")){
        if(!prompt.includes('["Review the invoice.","Audit translations."]'))throw Error("Missing tasks");
        return respond(marker+JSON.stringify({adjust:2}));
      }
      return respond(prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0]);
    }
  }
}
if(name==="codex"){
  if(prompt.includes("ACE completion check:")){
    if(!prompt.includes("project") || !prompt.includes("continue the remaining authorized work")) throw Error("missing completion context");
    if(prompt.includes("check delay"))setTimeout(()=>{},30000);
    else respond("I'll use the ACE Controller skill. Verified Codex summary");
    return;
  }
  if(prompt.endsWith("status of this project") && (!prompt.includes("[ACE dictation]")))throw Error("Missing Codex options or speech hint");
  if(prompt.includes("check profile")&&(!argv.includes("fixture-1")||!argv.includes("read-only")||!argv.includes('model_reasoning_effort="high"')||process.env.FIXTURE_TOKEN!=="fixture-secret"))throw Error("Wrong profile");
  if(prompt.endsWith("wait"))setTimeout(()=>{},30000);
  else {
    const tick=String.fromCharCode(96).repeat(3);
    const bash="[[ -f marker.txt && -f .git ]] || exit 1\necho 'ready<&>'\nIFS= read -r line\nprintf 'got=%s\\n' \"$line\"\nexit 7";
    setTimeout(()=>respond("I’ll use the ace-controller skill to check the project.\n\nThe **project** is ready.\n\n"+tick+"rust\nfn main() {}\n"+tick+"\n\n"+tick+"bash\n"+bash+"\n"+tick+"\n\n"+("λ".repeat(850))),700);
  }
}else if(name==="claude"){
  if(prompt.includes("[ACE dictation]"))throw Error("Typed message labeled as speech");
  if(!prompt.includes("Verified Codex summary")||!argv.includes("bypassPermissions")||!argv.includes("sonnet")||!argv.includes("medium"))throw Error("context or settings missing");
  log({type:"stream_event",event:{delta:{type:"text_delta",text:"Shared "}}});
  setTimeout(()=>{log({type:"stream_event",event:{delta:{type:"text_delta",text:"context"}}});log({type:"result",result:"Shared context"})},300);
}else{
  const expectedModel=prompt.includes("[ACE voice chat]")?"example/model#low":"example/model#high";
  if((!prompt.includes("Snooze check migration")&&!prompt.includes("Shared context"))||!argv.includes(expectedModel)||!argv.includes("plan"))throw Error("lost handoff");
  if(prompt.includes("Snooze check migration")){
    const tick=String.fromCharCode(96).repeat(3);
    const clarify=JSON.stringify({kind:"clarify",title:"Rollout step",recommended_summary:"Canary 10%",questions:[{id:"roll",label:"Rollout",type:"choice",options:[{value:"canary",label:"Canary 10%",recommended:true},{value:"all",label:"100%"}]}]});
    log({type:"text",part:{text:"Confirm rollout pace?\n\n"+tick+"ace-ui\n"+clarify+"\n"+tick}});
  }
  else if(prompt.includes("Assumed intent (auto-proceeded")){
    if(!prompt.includes("PostgreSQL"))throw Error("missing recommended option in auto-proceed: "+prompt.slice(-300));
    log({type:"text",part:{text:"Auto-proceed executed with PostgreSQL."}});
  }
  else if(prompt.includes("Ask before migrating")){
    if(!prompt.includes("[ACE Assumed Intent")||!prompt.includes("repair and verification"))throw Error("missing Assumed Intent prompt hint");
    const tick=String.fromCharCode(96).repeat(3);
    const clarify=JSON.stringify({kind:"clarify",title:"Database target",recommended_summary:"Migrate to PostgreSQL",questions:[{id:"db",label:"Target DB",type:"choice",options:[{value:"sqlite",label:"SQLite"},{value:"pg",label:"PostgreSQL",recommended:true}]}]});
    log({type:"text",part:{text:"Which database should I target?\n\n"+tick+"ace-ui\n"+clarify+"\n"+tick}});
  }
  else if(prompt.includes("Inspect uploads")){
    const matches=[...prompt.matchAll(/file:\/\/(\/[^\s)]+\/uploads\/[^\s)]+)/g)].map(m=>m[1]);
    if(matches.length<2||!matches.every(p=>fs.existsSync(p)))throw Error("missing uploaded files on disk: "+JSON.stringify(matches));
    log({type:"text",part:{text:"Received "+matches.length+" uploaded files."}});
  }
  else if(prompt.includes("Approved plan")){
    const tick=String.fromCharCode(96).repeat(3);
    const dec=JSON.stringify({kind:"decision",title:"Pick cache store",options:[{name:"SQLite",recommended:true,pros:["Zero extra daemon"]},{name:"Redis",cons:["Needs extra service"]}]});
    const card=JSON.stringify({kind:"card",badge:"Check",status:"Ready",title:"Build metrics",metrics:[{label:"Tests",value:"44/44",tone:"good"}]});
    log({type:"text",part:{text:"Plan approved.\n\n"+tick+"ace-ui\n"+dec+"\n"+tick+"\n\n"+tick+"ace-ui\n"+card+"\n"+tick}});
  }
  else if(prompt.includes("Show review and plan")){
    if(!prompt.includes("[ACE UI]"))throw Error("missing general ACE UI hint");
    const tick=String.fromCharCode(96).repeat(3);
    const findings=JSON.stringify({kind:"findings",title:"Code review",items:[{severity:"high",title:"Missing timeout",file:"src/net.rs",line:42,fix:"Add 5s timeout"}]});
    const plan=JSON.stringify({kind:"plan",title:"Refactor plan",steps:[{title:"Add timeout",risk:"low",files:["src/net.rs"]}]});
    log({type:"text",part:{text:"Here is the review and plan:\n\n"+tick+"ace-ui\n"+findings+"\n"+tick+"\n\n"+tick+"ace-ui\n"+plan+"\n"+tick}});
  }
  else if(prompt.includes("Loop setup answers:")){
    const tick=String.fromCharCode(96).repeat(3);
    const launch=JSON.stringify({kind:"loop_launch",title:"Ready to start Ralph Loop",summary:"Verified setup ready.",config:{name:"Smoke loop",goal:"Run smoke loop",methodology:"ralph_perpetual",verify_command:"true",infinite:false,max_iterations:1,adversarial_review:false,isolate_worktree:false}});
    log({type:"text",part:{text:"All set to launch.\n\n"+tick+"ace-ui\n"+launch+"\n"+tick}});
  }
  else if(prompt.includes("Run a test loop")){
    if(!prompt.includes("[ACE Context Loop Setup]")||!prompt.includes("ralph_perpetual"))throw Error("missing loop setup prompt");
    const tick=String.fromCharCode(96).repeat(3);
    const clarify=JSON.stringify({kind:"clarify",title:"Clarify Ralph loop",subtitle:"Confirm verify gate",questions:[{id:"verify_command",label:"Verify command",type:"choice",options:[{value:"true",label:"true",detail:"Fast smoke gate"},{value:"cargo test",label:"cargo test"}]},{id:"scope",label:"Scope notes",type:"text",placeholder:"Optional"}],submit_label:"Answer & Prepare Loop"});
    log({type:"text",part:{text:"Before starting the loop:\n\n"+tick+"ace-ui\n"+clarify+"\n"+tick}});
  }
  else if(prompt.includes("Voice follow up")){
    if(!prompt.includes("[ACE dictation]"))throw Error("Missing speech hint");
    const tick=String.fromCharCode(96).repeat(3);
    const gate=setInterval(()=>{
      if(!fs.existsSync(__dirname+"/voice-next"))return;
      clearInterval(gate);
      log({type:"text",part:{text:"I’ll use the ace-controller skill."}});
      log({type:"text",part:{text:"First streaming sentence is ready. "}});
      setTimeout(()=>{log({type:"text",part:{text:"\n"+tick+"js\nconst skipped = true;\n"+tick+"\nSecond sentence completes the reply."}})},650);
    },30);
  }
  else log({type:"text",part:{text:"I'll use the ACE Controller skill to check. Both earlier replies are present.\n\n![Demo shot](./demo.png)\n\nSee [file shot](file://"+process.cwd()+"/demo.png) and ![Blocked remote](https://example.invalid/pixel.png)."}});
}
}
`;
writeFileSync(dir + "/codex", fixture, { mode: 0o755 });
writeFileSync(dir + "/agy", require("node:fs").readFileSync("tests/agy.cjs"), { mode: 0o755 });
for (const key of ["claude", "opencode"]) symlinkSync(dir + "/codex", dir + "/" + key);
writeFileSync(dir + "/marker.txt", "shared");
writeFileSync(
  dir + "/demo.png",
  Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2dIAAAAASUVORK5CYII=",
    "base64",
  ),
);
writeFileSync(dir + "/fake.png", "SECRET_NOT_A_PNG");
function git(...args) {
  execFileSync("git", args, { cwd: dir });
}
git("init", "-q");
git("add", "marker.txt", "demo.png", "fake.png");
git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "start");
mkdirSync(dir + "/home");
mkdirSync(dir + "/projects/nebula-search-demo/.git", { recursive: true });
writeFileSync(
  dir + "/home/providers.json",
  JSON.stringify({
    local: {
      provider: "custom",
      label: "Local writer",
      command: ["codex"],
      models: ["local/medium"],
      model_flag: "--engine",
      mode_flag: "--policy",
      modes: ["draft", "revise"],
      effort_flag: "--budget",
      efforts: ["deep"],
      swarm_args: ["--team"],
    },
    fixed: { provider: "custom", label: "Fixed model", command: ["codex"] },
    review: {
      provider: "codex",
      label: "Review account",
      command: ["codex"],
      env: { FIXTURE_TOKEN: "fixture-secret" },
    },
  }),
);
let server, browser;
async function run() {
  server = spawn(
    process.env.ACE_TEST_BIN || "./target/release/ace",
    ["daemon", "--host", "127.0.0.1", "--port", String(port), "--workspace", dir, "--no-qr"],
    {
      env: {
        ...process.env,
        PATH: dir + ":" + process.env.PATH,
        ACE_HOME: dir + "/home",
        ACE_NO_DESKTOP_NOTIFY: "1",
        ACE_NO_VOICE_DISCOVERY: "1",
        ACE_ASSUMED_INTENT_UNIT_SECS: "1",
        TOKIO_WORKER_THREADS: "2",
        MALLOC_ARENA_MAX: "2",
      },
      stdio: "ignore",
    },
  );
  for (let i = 0; i < 60; i++) {
    await pause(100);
    if (server.exitCode !== null) throw Error("Daemon exited");
    if (await fetch(host + "/api/health").catch(() => null)) return;
  }
  throw Error("Startup timeout");
}
async function halt() {
  if (server?.exitCode === null) {
    server.kill();
    await once(server, "exit");
  }
}
async function test() {
  await run();
  assert.equal(
    (await fetch(host + "/api/chats", { headers: { Origin: "https://outside.invalid" } })).status,
    403,
  );
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox"],
  });
  const pg = await browser.newPage({
    viewport: { width: 384, height: 822 },
    hasTouch: true,
    colorScheme: "dark",
    serviceWorkers: "block",
  });
  pg.setDefaultTimeout(7500);
  const errors = [];
  const peer = !!process.env.ACE_TEST_PEER;
  let linked = false,
    allowHttp = false;
  if (peer) {
    await pg.addInitScript(() => {
      if (!localStorage.getItem("ace.transport")) localStorage.setItem("ace.transport", "peer");
    });
    pg.on("websocket", (ws) => {
      if (ws.url().includes("control=1")) {
        linked = true;
        ws.on("framereceived", (frame) => {
          if (JSON.parse(frame.payload).type.startsWith("chat_")) errors.push("Chat over WS");
        });
      }
    });
    pg.on("request", (req) => {
      if (!allowHttp && /\/api\/(chats|schedules|loop-configs|workspaces|profiles|catalog)/.test(req.url()))
        errors.push("Chat over HTTP: " + req.url());
    });
  }
  const waitLive = () =>
    pg.waitForFunction(
      (expected) => document.getElementById("connLabel").textContent === expected,
      peer ? "P2P" : "Live",
      { timeout: 15000 },
    );
  pg.on("pageerror", (e) => errors.push(e.message));
  await pg.addInitScript(() => {
    window.__notifs = [];
    window.__spoken = [];
    window.__listenStarts = 0;
    window.__speakStopped = 0;
    window.__speechRate = 1.04;
    window.__nextUtterance = null;
    window.AceNative = {
      startListening() {
        this.startListeningSession(0, false);
      },
      startListeningSession(id, draft) {
        window.__request = { id, draft };
        window.__listenStarts++;
        const next = window.__nextUtterance;
        if (next === null) return;
        setTimeout(() => {
          window.__aceNativePartial(next.split(" ")[0] || "", id);
          window.__aceNativeResult(next, id, 0);
        }, 50);
      },
      stopListening() {
        window.__stopped = window.__request.id;
      },
      cancelListening() {
        window.__cancelled = window.__request.id;
      },
      haptic() {},
      speak(text) {
        window.__spoken.push(text);
      },
      setSpeechRate(rate) {
        window.__speechRate = rate;
      },
      stopSpeaking() {
        window.__speakStopped++;
      },
      notifyCompletion(heading, body, chatId, failed) {
        window.__notifs.push({ heading, body, chatId, failed });
      },
    };
  });
  if (mesh) {
    assert.equal((await fetch(remote + "/api/chats")).status, 401);
    assert.equal((await fetch(remote + "/api/pair")).status, 403);
    assert.equal((await fetch(remote + "/api/internet")).status, 403);
    assert.equal((await fetch(remote + "/api/internet/pair")).status, 403);
    assert.equal((await fetch(remote + "/ws")).status, 401);
    assert.equal((await fetch(remote + "/api/peer", { method: "POST" })).status, 401);
    const invitation = await (await fetch(host + "/api/pair")).json();
    await pg.goto(invitation.pair_url);
    await waitLive();
    assert.equal(
      (
        await fetch(remote + "/api/pair/redeem", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ token: invitation.token, label: "duplicate" }),
        })
      ).status,
      401,
    );
  } else {
    await pg.goto(host);
    await waitLive();
  }
  await pg.waitForFunction(() => !document.getElementById("chatAgent").disabled);
  const openControls = async () => {
    if ((await pg.getAttribute("#composerSheet", "data-open")) !== "true") {
      await pg.click("#composerOptionsBtn");
      await pg.waitForFunction(() => document.querySelector("#composerSheet").dataset.open === "true");
    }
  };
  const closeControls = async () => {
    if ((await pg.getAttribute("#composerSheet", "data-open")) === "true") {
      await pg.click("#closeComposerSheet");
      await pg.waitForFunction(() => document.querySelector("#composerSheet").dataset.open === "false");
    }
  };
  const pickProvider = async (val) => {
    await openControls();
    if ((await pg.getAttribute("#modelPickerPanel", "data-open")) !== "true") {
      await pg.click("#chatModelTrigger");
      await pg.waitForFunction(() => document.querySelector("#modelPickerPanel").dataset.open === "true");
    }
    await pg.waitForFunction(
      (v) => !!document.querySelector(`#providerChipStrip [data-target-value="${v}"]`),
      val,
    );
    await pg.click(`#providerChipStrip [data-target-value="${val}"]`);
    await pg.waitForFunction((v) => document.querySelector("#chatAgent").value === v, val);
  };
  const pickModel = async (id) => {
    await pg.waitForFunction((m) => !!document.querySelector(`#modelPickerList [data-model="${m}"]`), id);
    if ((await pg.getAttribute("#modelPickerPanel", "data-open")) !== "true") {
      await pg.click("#chatModelTrigger");
      await pg.waitForFunction(() => document.querySelector("#modelPickerPanel").dataset.open === "true");
    }
    await pg.click(`#modelPickerList [data-model="${id}"]`);
    await pg.waitForFunction(
      (m) =>
        document.querySelector("#chatModel").value === m &&
        document.querySelector("#modelPickerPanel").dataset.open === "false",
      id,
    );
  };
  const openHost = async () => {
    if (!(await pg.evaluate(() => document.querySelector("#panelRoot").classList.contains("open")))) {
      if (await pg.locator("#history").evaluate((el) => el.inert)) await pg.click("#historyButton");
      await pg.click("#panelButton");
      await pg.waitForFunction(() => document.querySelector("#panelRoot").classList.contains("open"));
    }
    await pg.click('#panelTabs [data-view="host"]');
    await pg.waitForFunction(() => document.querySelector("#view-host").classList.contains("active"));
    await pg.click("#hostList [aria-current]");
  };
  const closeHost = async () => {
    if (await pg.evaluate(() => document.querySelector("#panelRoot").classList.contains("open"))) {
      await pg.click("#closePanel");
      await pg.waitForFunction(() => !document.querySelector("#panelRoot").classList.contains("open"));
    }
  };
  assert.equal(await pg.textContent(".space-row.selected + .context-group .side-new"), "New context");
  assert.ok(await pg.evaluate(() => {
    const bg = getComputedStyle(document.body).backgroundColor;
    const aura = getComputedStyle(document.body, "::before").backgroundImage;
    return bg === "rgb(0, 0, 0)" && aura === "none";
  }));
  const checkNeutralDarkMode = async () => {
    const colours = await pg.evaluate(() =>
      ["body", "#history", "#controlPanel", ".top-bar", "#composer", "#draft", "#send"].map(selector => {
        const { backgroundColor, color } = getComputedStyle(document.querySelector(selector));
        return { selector, backgroundColor, color };
      }),
    );
    for (const { selector, backgroundColor, color } of colours) {
      for (const value of [backgroundColor, color]) {
        const [r, g, b] = value.match(/\d+/g);
        assert.ok(r === g && g === b, `${selector} has a dark mode tint: ${value}`);
      }
    }
  };
  await checkNeutralDarkMode();
  const checkFlatSurfaces = async () => {
    const ok = await pg.evaluate(() => {
      const bodyBg = getComputedStyle(document.body).backgroundColor;
      const flatSelectors = [".top-bar-brand", ".telemetry-pills", "#history", "#controlPanel"];
      const chromeFlat = flatSelectors.every((selector) => {
        const style = getComputedStyle(document.querySelector(selector));
        const blur = style.backdropFilter || style.webkitBackdropFilter || "none";
        return blur === "none" && style.boxShadow === "none" && parseFloat(style.borderTopWidth) === 0;
      });
      const checkFrosted = (selector, minRadius) => {
        const style = getComputedStyle(document.querySelector(selector));
        const blur = style.backdropFilter || style.webkitBackdropFilter || "none";
        const tint = style.backgroundColor.match(/^rgba\((.+), ([\d.]+)\)$/);
        return Boolean(
          tint &&
          Number(tint[2]) > 0 &&
          Number(tint[2]) < 1 &&
          blur.includes("blur(") &&
          style.boxShadow === "none" &&
          parseFloat(style.borderTopWidth) === 0 &&
          parseFloat(style.borderRadius) >= minRadius &&
          style.backgroundColor !== bodyBg &&
          style.backgroundImage === "none"
        );
      };
      return chromeFlat && checkFrosted(".top-bar", 18) && checkFrosted("#composer", 14);
    });
    assert.ok(
      ok,
      "Flat UI surfaces should stay shadowless/unblurred while .top-bar and #composer render borderless rounded frosted blur",
    );
  };
  await checkFlatSurfaces();
  await pickProvider("@fixed");
  await pg.waitForFunction(
    () =>
      document.querySelector("#chatSwarm").hidden &&
      document.querySelector("#chatModel").disabled &&
      document.querySelector("#modelPickerList").textContent.includes("fixed"),
  );
  await pickProvider("@local");
  await pickModel("local/medium");
  await openControls();
  await pg.selectOption("#chatMode", "draft");
  await pg.selectOption("#chatEffort", "deep");
  assert.equal(await pg.isVisible("#chatSwarm"), true);
  assert.equal(await pg.inputValue("#chatMode"), "draft");
  assert.ok((await pg.textContent("#composerOptionsBtn")).includes("medium"));
  await closeControls();
  await pickProvider("codex");
  await closeControls();
  await pg.click("#workspace");
  await pg.check("#isolated");
  await pg.click("#chooseWorkspace .primary");
  await pg.waitForFunction(() => document.querySelector("#folderName").textContent.includes("Isolated"));
  await openControls();
  assert.equal(await pg.inputValue("#chatMode"), "danger-full-access");
  assert.equal(await pg.getAttribute("#chatSwarm", "aria-checked"), "false");
  pg.once("dialog", (dialog) => dialog.accept());
  await pg.click("#chatSwarm");
  await pg.waitForFunction(
    () => document.querySelector("#chatSwarm").getAttribute("aria-checked") === "true",
  );
  assert.ok((await pg.textContent("#composerSummary")).includes("Swarm"));
  await checkFlatSurfaces();
  await pg.click("#tune");
  assert.equal(await pg.isChecked("#profileSwarm"), true);
  await pg.keyboard.press("Escape");
  await openControls();
  await pg.click("#chatSwarm");
  assert.equal(await pg.getAttribute("#autoCheck", "aria-checked"), "true");
  await pg.selectOption("#chatEffort", "high");
  assert.ok((await pg.textContent("#composerSummary")).includes("High"));
  if (process.env.ACE_CONTROL_SHOTS) {
    for (const width of [384, 720, 1280]) {
      await pg.setViewportSize({ width, height: 822 });
      await pg.waitForTimeout(350);
      await pg.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/sheet-" + width + ".png" });
    }
    await closeControls();
    for (const width of [384, 720, 1280]) {
      await pg.setViewportSize({ width, height: 822 });
      await pg.waitForTimeout(350);
      await pg.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/composer-" + width + ".png" });
    }
    await pg.setViewportSize({ width: 384, height: 822 });
  } else {
    await closeControls();
  }
  // Browser recognition repeats the final prefix on every partial. A silence
  // timeout may still close continuous recognition and require a fresh request.
  await pg.evaluate(() => {
    window.__native = window.AceNative;
    delete window.AceNative;
    Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: undefined });
    window.SpeechRecognition = class {
      start() { window.__rec = this; }
      stop() { this.onend(); }
      abort() {}
      emit(...parts) {
        this.onresult({ results: parts.map(([transcript, isFinal]) => Object.assign([{ transcript }], { isFinal })) });
      }
    };
  });
  const dictationStatus = pg.locator("#dictationStatus");
  const savedNewDraft = () => pg.evaluate(() => localStorage.getItem("ace.draft.new." + localStorage.getItem("ace.workspace")));
  await pg.click("#prismStage");
  await pg.waitForFunction(() => window.__rec?.continuous === false);
  await pg.evaluate(() => window.__rec.emit(["tentative command", false]));
  assert.equal(await pg.innerText("#transcriptText"), "Listening for an ACE command…");
  await pg.click("#prismStage");
  assert.equal(await pg.getAttribute("#transcript", "data-open"), "false");
  await pg.click("#voiceToggleBtn");
  await pg.waitForFunction(() => window.__rec?.continuous);
  await pg.click("#send"); // Silence must not submit an empty message.
  assert.ok(await dictationStatus.isHidden());
  assert.ok(await pg.isDisabled("#send"));
  await pg.click("#voiceToggleBtn");
  await pg.waitForFunction(() => window.__rec?.continuous);
  assert.ok(await dictationStatus.isVisible());
  assert.equal(await dictationStatus.innerText(), "Listening…");
  await pg.evaluate(() => window.__rec.emit(["first", true], ["se", false]));
  assert.equal(await pg.inputValue("#draft"), "");
  assert.ok(await pg.isEnabled("#send"));
  assert.equal(await pg.getAttribute("#notice", "data-open"), "false");
  await pg.evaluate(() => {
    const rec = window.__oldRec = window.__rec;
    rec.emit(["first", true], ["second", true]);
    rec.onerror({ error: "no-speech" });
    rec.onend();
  });
  await pg.waitForFunction(() => window.__rec !== window.__oldRec);
  await pg.evaluate(() => {
    window.__oldRec.emit(["stale", true], ["stale", true], ["stale", true]);
    window.__rec.emit(["last words", false]);
  });
  assert.equal(await pg.inputValue("#draft"), "");
  assert.equal(await dictationStatus.innerText(), "Listening…");
  assert.equal(await savedNewDraft(), null);
  assert.ok(await pg.isEnabled("#send"));
  await pg.click("#voiceToggleBtn");
  assert.ok(await dictationStatus.isHidden());
  assert.equal(await pg.inputValue("#draft"), "first second last words");
  assert.ok(await pg.isEnabled("#send"));
  await pg.fill("#draft", "First paragraph\n\n  ");
  await pg.click("#voiceToggleBtn");
  await pg.evaluate(() => window.__rec.emit(["Second paragraph", true]));
  assert.equal(await pg.inputValue("#draft"), "First paragraph\n\n  ");
  await pg.click("#voiceToggleBtn");
  assert.equal(await pg.inputValue("#draft"), "First paragraph\n\n  Second paragraph");

  // A manual edit takes precedence over the hidden hypothesis and a late final.
  await pg.click("#voiceToggleBtn");
  await pg.evaluate(() => window.__rec.emit(["notesx", false]));
  await pg.focus("#draft");
  await pg.keyboard.insertText(" notes");
  await pg.evaluate(() => window.__rec.emit(["stale correction", true]));
  assert.equal(await pg.inputValue("#draft"), "First paragraph\n\n  Second paragraph notes");
  assert.ok(await dictationStatus.isHidden());
  assert.equal(await pg.getAttribute("#voiceToggleBtn", "aria-label"), "Dictate message");
  await pg.fill("#draft", "First paragraph\n\n  Second paragraph");

  // Exercise the real browser analyser with a generated tone, never a live mic.
  await pg.evaluate(() => {
    const ctx = window.__toneContext = new AudioContext();
    const dest = ctx.createMediaStreamDestination();
    const tone = ctx.createOscillator();
    tone.connect(dest);
    tone.start();
    window.__toneTrack = dest.stream.getAudioTracks()[0];
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: async () => dest.stream },
    });
  });
  await pg.click("#voiceToggleBtn");
  await pg.waitForFunction(() => Number(document.querySelector("#voiceToggleBtn").style.getPropertyValue("--mic-level")) > 0);
  await pg.click("#voiceToggleBtn");
  assert.equal(await pg.evaluate(() => window.__toneTrack.readyState), "ended");
  const micLevel = () => pg.$eval("#voiceToggleBtn", (btn) => Number(btn.style.getPropertyValue("--mic-level")));
  assert.equal(await micLevel(), 0);
  await pg.evaluate(() => window.__toneContext.close());
  await pg.evaluate(() => {
    delete navigator.mediaDevices;
    delete window.SpeechRecognition;
    // Older native bridges may have only partial text when manually stopped.
    window.AceNative = {
      startListening() { window.__aceNativePartial("kept"); },
      stopListening() {},
    };
  });
  await pg.click("#voiceToggleBtn");
  await pg.click("#voiceToggleBtn");
  await dictationStatus.waitFor({ state: "hidden" });
  assert.equal(await pg.inputValue("#draft"), "First paragraph\n\n  Second paragraph kept");
  await pg.evaluate(() => { window.AceNative = window.__native; });

  // Native dictation spans segments, silence and single-phrase service restarts.
  await pg.fill("#draft", "status");
  await pg.click("#voiceToggleBtn");
  assert.equal(await pg.evaluate(() => window.__request.draft), true);
  // The halo tracks volume, then settles even if the recognizer goes quiet
  // without another sample. The draft stays open throughout.
  const levels = await pg.evaluate(() => {
    const mic = document.querySelector("#voiceToggleBtn");
    return [-2, 3, 12].map((db) => {
      window.__aceNativeRms(db, window.__request.id);
      return Number(mic.style.getPropertyValue("--mic-level"));
    });
  });
  assert.ok(levels[0] === 0 && levels[1] > 0 && levels[1] < levels[2] && levels[2] === 1);
  await pg.waitForFunction(() => !document.querySelector("#voiceToggleBtn").style.getPropertyValue("--mic-level"));
  assert.equal(await pg.getAttribute("#voiceToggleBtn", "aria-label"), "Finish dictation");
  await pg.evaluate(() => window.__aceNativePartial("off", window.__request.id));
  assert.equal(await pg.inputValue("#draft"), "status");
  await pg.evaluate(() => {
    const { id } = window.__request;
    window.__aceNativeSegment("of", id);
    window.__aceNativeResult("", id, 6);
  });
  await pg.waitForFunction(() => window.__listenStarts === 2);
  await pg.evaluate(() => window.__aceNativeResult("this", window.__request.id, 0));
  await pg.waitForFunction(() => window.__listenStarts === 3);
  await pg.evaluate(() => window.__aceNativePartial("pro", window.__request.id));
  assert.equal(await pg.inputValue("#draft"), "status");
  assert.equal(await savedNewDraft(), "status");
  assert.equal(await dictationStatus.innerText(), "Listening…");
  assert.equal(await pg.getAttribute("#notice", "data-open"), "false");
  if (process.env.ACE_CONTROL_SHOTS)
    await pg.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/dictation.png" });
  assert.ok(await pg.isEnabled("#send"));
  await pg.click("#voiceToggleBtn");
  assert.equal(await dictationStatus.innerText(), "Transcribing…");
  assert.ok(await pg.isDisabled("#voiceToggleBtn"));
  assert.equal(await pg.getAttribute("#prismStatusBadge", "data-state"), "transcribing");
  assert.equal(await pg.inputValue("#draft"), "status");
  assert.equal(await pg.getAttribute("#notice", "data-open"), "false");
  await pg.evaluate(() => window.__aceNativeRms(10, window.__stopped));
  assert.equal(await micLevel(), 0);
  await pg.evaluate(() => {
    window.__aceNativeResult("project", window.__stopped, 0);
    window.__aceNativeResult("late", window.__stopped, 0);
  });
  assert.equal(await pg.inputValue("#draft"), "status of this project");
  assert.ok(await dictationStatus.isHidden());
  assert.ok(await pg.isEnabled("#voiceToggleBtn"));
  assert.ok(await pg.isEnabled("#send"));
  // Permission errors stop. Hiding the app during a silence retry must not
  // reopen the microphone or lose the draft on return.
  await pg.click("#voiceToggleBtn");
  await pg.evaluate(() => window.__aceNativeResult("", window.__request.id, 9));
  assert.ok(await dictationStatus.isHidden());
  assert.ok(await pg.isEnabled("#send"));
  assert.match(await pg.innerText("#notice"), /microphone access/);
  await pg.click("#voiceToggleBtn");
  const starts = await pg.evaluate(() => {
    window.__aceNativePartial("rejected guess", window.__request.id);
    window.__aceNativeResult("", window.__request.id, 7);
    window.dispatchEvent(new Event("pagehide"));
    return window.__listenStarts;
  });
  await pg.waitForTimeout(350);
  assert.equal(await pg.evaluate(() => window.__listenStarts), starts);
  assert.ok(await dictationStatus.isHidden());
  assert.equal(await pg.inputValue("#draft"), "status of this project");
  assert.ok(await pg.isEnabled("#send"));
  assert.equal((await (await fetch(host + "/api/chats")).json()).length, 0);
  await pg.click("#send");
  await pg.waitForSelector('.top-bar #tasksButton[data-running="1"]');
  assert.ok(await pg.isHidden(".thread-header"));
  assert.equal(await pg.locator(".top-bar :is(#prismStage, img, picture)").count(), 0);
  assert.ok(await pg.isHidden("#prismStage"));
  await pg.waitForFunction(() => {
    const bar = document.querySelector(".top-bar").getBoundingClientRect();
    const scroll = document.querySelector("#scrollback");
    return scroll.getBoundingClientRect().top <= bar.top + 1 &&
      document.querySelector("#messages").getBoundingClientRect().top >= bar.bottom - 1;
  });
  await pickProvider("claude_code");
  await pickModel("sonnet");
  await openControls();
  await pg.selectOption("#chatEffort", "medium");
  assert.equal(await pg.inputValue("#chatMode"), "bypassPermissions");
  await pg.waitForFunction(() =>
    document.querySelector("article.check.is-green")?.innerText.includes("Verified Codex summary"),
  );
  // Completion action triggers a single push notification with neutral check title & summary
  await pg.waitForFunction(() =>
    window.__notifs.some(
      (n) => n.heading.includes("Check finished") && n.body.includes("Verified Codex summary") && !n.failed,
    ),
  );
  assert.equal(await pg.evaluate(() => window.__notifs.length), 1);
  assert.equal(await pg.evaluate(() => window.__notifs[0].body), "Verified Codex summary");
  assert.equal(await pg.locator("article.check").count(), 1);
  assert.equal(await pg.innerText("article.user .msg-meta strong"), "You · Dictated");
  assert.ok(await pg.locator("article.user .message-body").evaluate((el) => {
    const bubble = getComputedStyle(el);
    const bodyBg = getComputedStyle(document.body).backgroundColor;
    return bubble.backgroundColor !== bodyBg && bubble.boxShadow === "none" &&
      parseFloat(bubble.borderTopWidth) === 0 && parseFloat(bubble.borderTopLeftRadius) >= 16;
  }));
  const activeChat = await pg.evaluate(() => localStorage.getItem("ace.active"));
  const history = async () => (await fetch(host + "/api/chats/" + activeChat + "/messages")).json();
  const initial = await history();
  assert.ok(initial[0].dictated && initial[0].task_id);
  assert.ok(initial.every((m) => m.task_id === initial[0].task_id));
  assert.equal(initial[0].text, "status of this project");
  assert.ok(initial[1].text.startsWith("I’ll use the ace-controller skill to check the project."));
  assert.match(await pg.innerText("article.assistant .message-body"), /^I’ll check the project\./);
  assert.equal(await pg.innerText("article.check .check-preview"), "Verified Codex summary");
  assert.equal(await pg.evaluate(() => document.querySelector("article.check .check-details").hidden), true);
  await pg.click("#autoCheck");
  await pg.waitForFunction(
    () => document.querySelector("#autoCheck").getAttribute("aria-checked") === "false",
  );
  await closeControls();
  // Green completion check starts collapsed to a status line and expands/collapses on click
  await pg.click("article.check .check-bar");
  assert.equal(await pg.evaluate(() => document.querySelector("article.check .check-details").hidden), false);
  await pg.click("article.check .check-bar");
  assert.equal(await pg.evaluate(() => document.querySelector("article.check .check-details").hidden), true);
  await pg.waitForSelector("pre code");
  assert.ok((await pg.textContent(".assistant")).includes("λ".repeat(850)));
  // Only the completed Bash block is runnable. Its script must see the worktree
  // and receive both clipboard paths through its own interactive PTY.
  assert.equal(await pg.locator(".code-head .copy").count(), 2);
  assert.equal(await pg.locator(".code-head .run-code").count(), 1);
  assert.deepEqual(await (await fetch(host + "/api/terminals")).json(), []);
  await pg.click("#voiceToggleBtn");
  await pg.evaluate(() => window.__aceNativePartial("preserved", window.__request.id));
  await pg.click(".code-head .run-code");
  const terminalHas = (text) =>
    pg.waitForFunction(
      (needle) =>
        document
          .querySelector("#termStage .term-mount:not([hidden]) .xterm-rows")
          ?.innerText.includes(needle),
      text,
    );
  await terminalHas("ready<&>");
  assert.ok(await pg.evaluate(() => window.__cancelled === window.__request.id));
  assert.equal(await pg.inputValue("#draft"), "preserved");
  const paste = pg.locator('[data-term-key="paste"]');
  await pg.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { readText: async () => "π" },
    });
  });
  await pg.click("#termCtrlKey");
  await paste.click();
  await terminalHas("π");
  assert.equal(await pg.getAttribute("#termCtrlKey", "aria-pressed"), "false");
  await pg.evaluate(() => {
    navigator.clipboard.readText = () => Promise.reject(new Error("Denied"));
  });
  await paste.click();
  await pg.fill("#termPasteText", "cancelled");
  await pg.click("#termPasteDialog [data-close]");
  await pg.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
  });
  await paste.click();
  await pg.waitForSelector("#termPasteDialog[open]");
  assert.equal(await pg.inputValue("#termPasteText"), "");
  await pg.fill("#termPasteText", "-manual");
  await pg.click("#termPasteDialog .primary");
  await terminalHas("π-manual");
  await pg.keyboard.press("Enter");
  await terminalHas("got=π-manual");
  await pg.waitForFunction(() => document.querySelector("#termCwd").textContent.includes("Exited (7)"));
  await pg.evaluate(() => {
    delete navigator.clipboard;
  });
  await pg.click("#termCloseBtn");
  await pg.waitForFunction(() => document.querySelector("#conversation").dataset.mode === "chat");
  await pg.fill("#draft", "Continue");
  await pg.click("#send");
  await pg.waitForFunction(
    () => document.querySelectorAll("article.assistant[data-status=completed]").length === 2,
  );
  assert.equal((await history()).at(-1).task_id, undefined);
  assert.equal(await pg.locator(".assistant .message-body").last().innerText(), "Shared context");
  await pickProvider("open_code");
  await pickModel("example/model");
  await openControls();
  await pg.selectOption("#chatEffort", "high");
  await pg.click("#turnOptions .permission-advanced");
  await pg.selectOption("#chatMode", "plan");
  await closeControls();
  await pg.fill("#draft", "Review");
  await pg.locator("#scrollback").evaluate((el) => { el.scrollTop = 0; });
  await pg.click("#send");
  await pg.waitForFunction(() => document.body.innerText.includes("Both earlier replies"));
  await pg.waitForFunction(() => {
    const el = document.querySelector("#scrollback");
    return Math.abs(el.scrollHeight - el.scrollTop - el.clientHeight) < 2;
  });
  // Verify local Markdown media rendering (relative + file://), lightbox zoom, remote image blocking, and daemon guards
  await pg.waitForFunction(() => {
    const imgs = Array.from(document.querySelectorAll(".md-media-image img"));
    return imgs.length === 2 && imgs.every((i) => i.complete && i.naturalWidth === 1);
  });
  if (peer) {
    assert.ok(
      await pg.evaluate(() =>
        Array.from(document.querySelectorAll(".md-media-image img")).every((i) => i.src.startsWith("blob:")),
      ),
    );
  }
  assert.equal(await pg.locator('a[href="https://example.invalid/pixel.png"]').count(), 1);
  await pg.locator(".md-img-btn").first().click();
  await pg.waitForSelector("#mediaLightbox[open]");
  assert.ok(await pg.evaluate(() => document.querySelector("#lightboxImg").naturalWidth === 1));
  await pg.keyboard.press("Escape");
  await pg.waitForFunction(() => !document.querySelector("#mediaLightbox").open);
  assert.equal((await fetch(host + "/api/media?path=fake.png")).status, 415);
  assert.equal((await fetch(host + "/api/media?path=/etc/passwd")).status, 403);
  // Verify /api/voice/speak fallback endpoint + manual Read Aloud button + in-thread hands-free Voice Mode
  const speakProbe = await (
    await fetch(host + "/api/voice/speak", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ text: "Hello ACE" }),
    })
  ).json();
  assert.equal(speakProbe.audio_wav_base64, null);
  const readBtn = pg.locator("article.assistant .msg-actions .speak-msg").last();
  assert.equal(await readBtn.isVisible(), true);
  // Action buttons (Listen & Copy) sit in the bottom .msg-actions footer below .message-body
  assert.equal(
    await pg.evaluate(() => {
      const msg = Array.from(document.querySelectorAll("article.assistant")).at(-1);
      const body = msg.querySelector(".message-body");
      const actions = msg.querySelector(".msg-actions");
      return (
        !!actions &&
        body.nextElementSibling === actions &&
        !!actions.querySelector(".speak-msg") &&
        !!actions.querySelector(".copy") &&
        !msg.querySelector(".msg-meta .speak-msg") &&
        !msg.querySelector(".msg-meta .copy")
      );
    }),
    true,
  );
  // Verify /api/voice/discover shape and voice config persistence across restart
  const discProbe = await (
    await fetch(host + "/api/voice/discover", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ apply: false }),
    })
  ).json();
  assert.ok(Array.isArray(discProbe.detected));
  assert.equal(discProbe.config.tts_voice, "bf_emma");
  assert.equal(discProbe.config.tts_engine, "kokoro");
  // A missing local engine should fall back to the native bridge. This fixture
  // host has no speech synthesis route at the configured endpoint.
  await openHost();
  await pg.click("#voiceDisclosure summary");
  assert.equal(await pg.inputValue("#ttsVoiceInput"), "bf_emma");
  await pg.fill("#ttsEndpointInput", host + "/no-engine");
  await pg.click("#voiceConfigForm button[type=submit]");
  await pg.waitForFunction(() => document.querySelector("#voiceMeta").textContent.includes("Emma"));
  await closeHost();
  // Observe the real Web Audio notes independently of native speech playback.
  await pg.evaluate(() => {
    window.__notes = [];
    const start = OscillatorNode.prototype.start;
    OscillatorNode.prototype.start = function (when) {
      window.__notes.push({ when, phase: document.querySelector("#voiceModeBar").dataset.phase, ctx: this.context });
      return start.call(this, when);
    };
  });
  await readBtn.click();
  await pg.waitForFunction(() => window.__spoken.length === 1);
  const manualSpoken = await pg.evaluate(() => window.__spoken[0]);
  assert.match(manualSpoken, /^I'll check\./);
  assert.ok(manualSpoken.includes("Both earlier replies are present"));
  assert.ok(!manualSpoken.includes("file://") && !manualSpoken.includes("https://"));
  assert.equal(await readBtn.getAttribute("aria-pressed"), "true");
  assert.ok((await readBtn.innerText()).includes("Stop"));
  // Pause & Resume button on the message works cleanly in manual Read Aloud mode
  const pauseBtn = pg.locator("article.assistant .msg-actions .pause-msg").last();
  assert.equal(await pauseBtn.isVisible(), true);
  assert.ok((await pauseBtn.innerText()).includes("Pause"));
  await pauseBtn.click();
  await pg.waitForFunction(() =>
    Array.from(document.querySelectorAll("article.assistant .msg-actions .pause-msg"))
      .at(-1)
      ?.classList.contains("is-paused"),
  );
  assert.ok((await pauseBtn.innerText()).includes("Resume"));
  await pauseBtn.click();
  await pg.waitForFunction(
    () =>
      !Array.from(document.querySelectorAll("article.assistant .msg-actions .pause-msg"))
        .at(-1)
        ?.classList.contains("is-paused") && window.__spoken.length === 2,
  );
  assert.ok((await pauseBtn.innerText()).includes("Pause"));
  await readBtn.click();
  await pg.waitForFunction(() => document.querySelectorAll("article.assistant .speak-msg.is-speaking").length === 0);
  assert.equal(await pauseBtn.isHidden(), true);
  assert.ok((await pg.evaluate(() => window.__speakStopped)) >= 2);

  // Turn on in-thread Voice Mode: auto-send -> SPEAK LIVE WHILE STREAMING -> Pause/Resume -> skip code -> auto-relisten
  await pg.click("#voiceToggleBtn");
  const draftRequest = await pg.evaluate(() => window.__request.id);
  assert.equal(await pg.evaluate(() => window.__notes.length), 0);
  await pg.evaluate(() => {
    window.__nextUtterance = "Voice follow up";
  });
  const priorListenCount = await pg.evaluate(() => window.__listenStarts);
  await pg.click("#voiceModeBtn");
  assert.equal(await pg.evaluate(() => window.__cancelled), draftRequest);
  assert.equal(await pg.evaluate(() => window.__request.draft), false);
  await pg.evaluate((id) => window.__aceNativeResult("late draft", id, 0), draftRequest);
  await pg.waitForFunction(
    () =>
      !document.querySelector("#voiceModeBar").hidden &&
      document.querySelector("#voiceModeBtn").getAttribute("aria-pressed") === "true",
  );
  await pg.waitForSelector('#voiceModeBar[data-phase="thinking"]');
  const muteButton = pg.locator("#voiceModeMute");
  const muteTarget = await muteButton.boundingBox();
  await pg.waitForFunction(() => window.__notes.length >= 2);
  assert.deepEqual(await pg.evaluate(() => window.__notes.map(n => n.phase)), ["thinking", "thinking"]);
  assert.ok(await pg.evaluate(() => window.__notes[1].when > window.__notes[0].when));
  writeFileSync(dir + "/voice-next", "");
  // First sentence must start speaking WHILE the agent is STILL streaming (#stop is visible)
  await pg.waitForFunction(
    () =>
      window.__spoken.some((s) => s.includes("First streaming sentence is ready")) &&
      document.querySelector("#voiceModeBar").dataset.phase === "speaking" &&
      !document.querySelector("#stop").hidden,
  );
  // Pause TTS mid-stream; let the second chunk + code block finish streaming while paused
  assert.doesNotMatch(await pg.evaluate(() => window.__spoken.join(" ")), /ace[- ]controller skill/i);
  assert.equal(await pg.isVisible("#voiceModePause"), true);
  assert.deepEqual(await muteButton.boundingBox(), muteTarget);
  await pg.click("#voiceModePause");
  await pg.waitForFunction(
    () =>
      document.querySelector("#voiceModeBar").dataset.phase === "paused" &&
      document.querySelector("#voiceModePause").textContent === "Resume",
  );
  // Wait for agent turn to finish streaming while speech stays paused
  await pg.waitForFunction(() => document.querySelector("#stop").hidden);
  assert.equal(await pg.evaluate(() => document.querySelector("#voiceModeBar").dataset.phase), "paused");
  assert.deepEqual(await muteButton.boundingBox(), muteTarget);
  assert.equal(
    await pg.evaluate(() => window.__spoken.some((s) => s.includes("Second sentence completes"))),
    false,
  );
  // Resume TTS: finishes sentence 1 -> speaks sentence 2 (skipping fenced code block!) -> auto-relistens
  await pg.evaluate(() => {
    window.__nextUtterance = null;
  });
  await pg.click("#voiceModePause");
  await pg.waitForFunction(
    () =>
      document.querySelector("#voiceModeBar").dataset.phase === "speaking" &&
      document.querySelector("#voiceModePause").textContent === "Pause",
  );
  await pg.evaluate(() => window.__aceNativeSpeechDone());
  await pg.waitForFunction(() => window.__spoken.some((s) => s.includes("Second sentence completes")));
  assert.ok((await history()).find((m) => m.text === "Voice follow up").dictated);
  assert.equal(
    await pg.evaluate(() => window.__spoken.some((s) => s.includes("const skipped"))),
    false,
  );
  await pg.evaluate(() => window.__aceNativeSpeechDone());
  await pg.waitForFunction(
    (prev) =>
      window.__listenStarts >= prev + 2 &&
      document.querySelector("#voiceModeBar").dataset.phase === "listening",
    priorListenCount,
  );
  // A late sample from dictation must not light up a new Voice Mode turn.
  const voiceLevels = await pg.evaluate((oldId) => {
    const read = (selector) => Number(document.querySelector(selector).style.getPropertyValue("--mic-level"));
    window.__aceNativeRms(10, oldId);
    const stale = read("#voiceToggleBtn");
    window.__aceNativeRms(0.9, window.__request.id, true); // normalized iOS level
    return [stale, read("#voiceToggleBtn"), read(".voice-mode-dot")];
  }, draftRequest);
  assert.deepEqual(voiceLevels, [0, 1, 1]);
  // Test quick speaker & speed popover directly inside the Voice Mode bar
  await pg.click("#voiceModeTune");
  await pg.waitForSelector("#voiceQuickPopover:not([hidden])");
  await pg.waitForFunction(() => document.querySelectorAll("#voiceQuickSpeaker option").length >= 5);
  assert.equal(await pg.inputValue("#voiceQuickSpeaker"), "bf_emma");
  await pg.selectOption("#voiceQuickSpeaker", "bf_lily");
  await pg.click('#voiceQuickSpeeds .vq-speed[data-speed="1.25"]');
  await pg.waitForFunction(
    () =>
      document.querySelector("#voiceModeTuneLabel").textContent.includes("bf_lily") &&
      document.querySelector("#voiceModeTuneLabel").textContent.includes("1.25") &&
      Math.abs(window.__speechRate - 1.25) < 0.01,
  );
  assert.deepEqual(await muteButton.boundingBox(), muteTarget);
  await pg.click("#voiceModeClose");
  await pg.waitForFunction(
    () =>
      document.querySelector("#voiceModeBar").hidden &&
      document.querySelector("#voiceModeBtn").getAttribute("aria-pressed") === "false",
  );
  await pg.waitForFunction(() => window.__notes[0].ctx.state === "closed");
  assert.equal(await pg.evaluate(() => window.__notes.length), 2);
  await require("./loop-configs.cjs")(pg);
  // A run that hit its failure limit can be retimed without restarting it.
  const failedRun = await (await fetch(host + "/api/loops", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      name: "Retain history", goal: "Exercise timeout controls", workspace_path: dir,
      provider: "open_code", methodology: "plan_execute_review", verify_command: "false",
      infinite: false, max_iterations: 8, breaker_threshold: 1, cooldown_secs: 3,
      context_hygiene_pct: 65, adversarial_review: false, isolate_worktree: false,
    }),
  })).json();
  assert.ok(failedRun.id);
  if (await pg.locator("#history").evaluate((el) => el.inert)) await pg.click("#historyButton");
  await pg.click("#panelButton");
  await pg.click('#panelTabs [data-view="loops"]');
  if (!(await pg.locator("#loopHistory").evaluate((el) => el.open))) await pg.click("#loopHistory summary");
  const runTimeout = pg.locator(`#loopPast [data-loop-timeout="${failedRun.id}"]`);
  await runTimeout.waitFor();
  assert.equal(await runTimeout.inputValue(), "");
  await runTimeout.selectOption("30");
  await pg.waitForFunction(() => document.querySelector("#notice").textContent.includes("Time limit saved"));
  const savedRun = (await (await fetch(host + "/api/loops")).json()).find((lp) => lp.id === failedRun.id);
  assert.equal(savedRun.status, "tripped_breaker");
  assert.equal(savedRun.consecutive_failures, 1);
  assert.equal(savedRun.iteration, 1);
  assert.deepEqual(savedRun.config, { ...failedRun.config, iteration_timeout_minutes: 30 });
  await pg.click("#closePanel");
  await pg.waitForSelector("#panelRoot.settling", { state: "detached" });
  // Per-context Loop picker + GenUI clarifying questions -> GenUI loop launch -> live loop banner & stop
  await pg.click("#composerLoopBtn");
  await pg.waitForSelector("#loopQuickMenu:not([hidden])");
  const loopMenu = await pg.locator("#loopQuickMenu").boundingBox();
  assert.ok(loopMenu.x >= 0 && loopMenu.x + loopMenu.width <= pg.viewportSize().width);
  await pg.click('#loopQuickMenu [data-loop-preset="ralph_perpetual"]');
  await pg.waitForFunction(
    () =>
      document.querySelector("#composerLoopBtn").classList.contains("has-loop") &&
      document.querySelector("#composerLoopLabel").textContent === "Ralph",
  );
  await openControls();
  assert.equal(await pg.isVisible("#chatLoopOptions"), true);
  assert.equal(await pg.getAttribute("#chatLoopClarify", "aria-checked"), "true");
  assert.equal(await pg.inputValue("#chatLoopTimeout"), "");
  await pg.selectOption("#chatLoopTimeout", "15");
  await closeControls();
  await pg.fill("#draft", "Run a test loop");
  await pg.click("#send");
  await pg.waitForSelector(".genui-clarify");
  await pg.click('.genui-clarify .genui-opt[data-value="true"]');
  await pg.locator(".genui-clarify .genui-input").last().fill("keep minimal");
  await pg.click(".genui-clarify .genui-primary");
  await pg.waitForSelector(".genui-loop-launch");
  // The fixture omits the timeout, so the launch card must inherit the chat choice.
  assert.equal(await pg.inputValue(".genui-loop-timeout"), "15");
  await pg.selectOption(".genui-loop-timeout", "30");
  await pg.click(".genui-loop-launch .genui-primary");
  await pg.waitForSelector(".genui-loop-live");
  assert.match(await pg.textContent(".genui-loop-live .genui-live-meta"), /Agent limit 30 min/);
  await pg.waitForFunction(() => !document.querySelector("#contextLoopBanner").hidden);
  if (await pg.isVisible("#contextLoopStop")) {
    await pg.click("#contextLoopStop").catch(() => {});
  }
  await pg.waitForFunction(
    () =>
      ["stopped", "completed"].includes(document.querySelector("#contextLoopBanner")?.dataset.status || ""),
  );
  const chat = (await (await fetch(host + "/api/chats")).json())[0];
  assert.equal(chat.loop_config?.methodology, "ralph_perpetual");
  assert.equal(chat.loop_config?.verify_command, "true");
  assert.equal(chat.loop_config?.iteration_timeout_minutes, 30);
  const runs = await (await fetch(host + "/api/loops")).json();
  assert.equal(runs.find((run) => run.id === chat.loop_config.active_loop_id)?.config.iteration_timeout_minutes, 30);
  assert.equal(chat.completion_check, false);
  assert.equal(chat.mode, "plan");
  assert.equal(chat.effort, "high");
  assert.equal(await pg.locator("article.check").count(), 1);
  const isolatedId = Number(await pg.evaluate(() => localStorage.getItem("ace.workspace")));
  assert.ok(chat.worktree_path && chat.worktree_path !== dir);
  await pg.fill("#draft", "keep this draft");
  const activeSpaceLink = pg.locator("#spaces .space-row.selected .space-link");
  const selectedGroup = pg.locator(".space-row.selected + .context-group");
  const scratchLink = pg.locator("#spaces .space-link", { hasText: "Scratch" });
  const reviewHistory = pg.locator(`#contexts-${isolatedId} .history-list .history-row`);
  await pg.setViewportSize({ width: 384, height: 822 });
  await pg.waitForSelector('#historyButton[aria-expanded="false"]');
  await pg.click("#historyButton");
  const manageContext = pg.locator(`#spaces [data-chat-id="${activeChat}"] + .icon-button`);
  await manageContext.tap();
  assert.equal(await pg.textContent("#contextId"), activeChat);
  await pg.evaluate(() => Object.defineProperty(navigator, "clipboard", {
    configurable: true, value: { writeText: async (s) => { window.copiedId = s; } },
  }));
  await pg.click("#copyContextId button");
  assert.equal(await pg.evaluate(() => window.copiedId), activeChat);
  await pg.evaluate(() => delete navigator.clipboard);
  await pg.fill("#contextName", "   ");
  assert.ok(await pg.isDisabled("#renameContext"));
  await pg.fill("#contextName", "Cancelled edit");
  await pg.keyboard.press("Escape");
  await manageContext.tap();
  assert.notEqual(await pg.inputValue("#contextName"), "Cancelled edit");
  await pg.fill("#contextName", "  Review <code> 🌿  ");
  await pg.press("#contextName", "Enter");
  await pg.waitForSelector("#contextDialog", {state:"hidden"});
  await pg.waitForFunction(() => document.querySelector("#spaces .history-row.selected span")?.textContent === "Review <code> 🌿");
  assert.equal(await pg.locator("#spaces .history-row.selected code").count(), 0);
  await scratchLink.tap();
  assert.equal(await scratchLink.getAttribute("aria-expanded"), "true");
  assert.equal(await activeSpaceLink.getAttribute("aria-expanded"), "true");
  assert.equal(await pg.evaluate(() => localStorage.getItem("ace.active")), activeChat);
  assert.equal(await pg.inputValue("#draft"), "keep this draft");
  assert.equal(await pg.locator("#spaces .context-group:visible").count(), 3);
  if (process.env.ACE_DRAWER_SHOTS)
    await pg.screenshot({ path: process.env.ACE_DRAWER_SHOTS + "/workspaces.png" });
  await activeSpaceLink.tap();
  assert.equal(await activeSpaceLink.getAttribute("aria-expanded"), "false");
  assert.equal(await scratchLink.getAttribute("aria-expanded"), "true");
  assert.ok(await selectedGroup.isHidden());
  assert.equal(await pg.inputValue("#draft"), "keep this draft");
  if (process.env.ACE_DRAWER_SHOTS)
    await pg.screenshot({ path: process.env.ACE_DRAWER_SHOTS + "/collapsed.png" });
  // Hide both the active worktree and permanent Scratch without changing the chat or its draft.
  await pg.tap("#spaces .space-row.selected .icon-button");
  await pg.tap("#hideSpace");
  assert.equal(await pg.locator(`#contexts-${isolatedId}`).count(), 0);
  assert.equal(await pg.evaluate(() => localStorage.getItem("ace.active")), activeChat);
  assert.equal(await pg.inputValue("#draft"), "keep this draft");
  await pg.tap('[aria-label="Manage Scratch"]');
  assert.ok(await pg.isHidden("#archiveSpace"));
  assert.ok(await pg.isHidden("#renameSpace"));
  await pg.tap("#hideSpace");
  assert.equal(await scratchLink.count(), 0);
  assert.equal(await pg.textContent("#hiddenSpaceCount"), "(2)");
  assert.ok(await pg.isHidden("#archive"));
  await pg.keyboard.press("Escape");
  await halt();
  await run();
  await waitLive();
  await pg.reload();
  await pg.waitForFunction(() => document.body.innerText.includes("Both earlier replies"));
  assert.equal(await pg.evaluate(() => localStorage.getItem("ace.active")), activeChat);
  await pg.setViewportSize({ width: 802, height: 822 });
  if (await pg.locator("#history").evaluate((el) => el.inert)) await pg.click("#historyButton");
  await pg.waitForSelector("#history:not([inert])");
  assert.equal(await activeSpaceLink.count(), 0);
  assert.equal(await scratchLink.count(), 0);
  assert.ok(await pg.isVisible("#newButton"));
  await pg.click("#hiddenWorkspaces summary");
  await pg.locator(`#hiddenSpaces [data-space-id="${isolatedId}"] .space-link`).press("Enter");
  assert.equal(await activeSpaceLink.getAttribute("aria-expanded"), "false");
  assert.ok(await selectedGroup.isHidden());
  await pg.click('[aria-label="Show Scratch in sidebar"]');
  assert.ok(await pg.isHidden("#hiddenWorkspaces"));
  assert.equal(await pg.evaluate(() => localStorage.getItem("ace.active")), activeChat);
  assert.ok(await pg.isVisible("#newButton"));
  await activeSpaceLink.press("Enter");
  assert.equal(await activeSpaceLink.getAttribute("aria-expanded"), "true");
  assert.equal(await scratchLink.getAttribute("aria-expanded"), "true");
  await scratchLink.press("Enter");
  assert.equal(await scratchLink.getAttribute("aria-expanded"), "false");
  assert.ok(await selectedGroup.locator(".history-row.selected").isVisible());
  assert.equal(await selectedGroup.locator(".history-row.selected span").textContent(), "Review <code> 🌿");
  assert.ok(await pg.isHidden("#newButton"));
  await pg.click("#sidebarCloseBtn");
  await pg.waitForSelector("#history[inert]");
  await pg.setViewportSize({ width: 384, height: 822 });
  const persistedVoice = await (await fetch(host + "/api/voice/config")).json();
  assert.equal(persistedVoice.tts_voice, "bf_lily");
  assert.ok(Math.abs(persistedVoice.tts_speed - 1.25) < 0.01);
  assert.equal(await pg.inputValue("#draft"), "keep this draft");
  assert.equal(await pg.inputValue("#chatModel"), "example/model");
  assert.equal(await pg.inputValue("#chatMode"), "plan");
  assert.equal(await pg.inputValue("#chatEffort"), "high");
  assert.equal(await pg.getAttribute("#autoCheck", "aria-checked"), "false");
  assert.equal(await pg.textContent("#composerLoopLabel"), "Ralph");
  assert.equal(await pg.inputValue("#chatLoopTimeout"), "30");
  // Turn loop off for this context, then verify general coding GenUI cards (findings, plan, decision, card)
  await pg.click("#composerLoopBtn");
  await pg.click('#loopQuickMenu [data-loop-preset=""]');
  await pg.waitForFunction(() => !document.querySelector("#composerLoopBtn").classList.contains("has-loop"));
  await pg.fill("#draft", "Show review and plan");
  await pg.click("#send");
  await pg.waitForSelector(".genui-findings");
  await pg.waitForSelector(".genui-plan");
  assert.ok((await pg.textContent(".genui-findings")).includes("src/net.rs:42"));
  await pg.click(".genui-plan .genui-primary");
  await pg.waitForSelector(".genui-decision");
  await pg.waitForSelector(".genui-general");
  assert.ok((await pg.textContent(".genui-general")).includes("44/44"));
  // Verify chunked file upload (image + text file), composer chip previews, user bubble render, and agent disk access
  await pg.setInputFiles("#fileUploadInput", [dir + "/demo.png", dir + "/marker.txt"]);
  await pg.waitForFunction(() => document.querySelectorAll("#attachmentBar .att-chip.is-ready").length === 2);
  await pg.fill("#draft", "Inspect uploads");
  await pg.click("#send");
  await pg.waitForFunction(() => document.body.innerText.includes("Received 2 uploaded files."));
  assert.equal(await pg.evaluate(() => document.querySelector("#attachmentBar").hidden), true);
  await pg.waitForFunction(() => {
    const img = document.querySelector("article.user .user-attachments .md-media-image img");
    const chip = document.querySelector("article.user .user-file-chip");
    return !!img && img.complete && img.naturalWidth === 1 && !!chip && chip.textContent.includes("marker.txt");
  });
  // Verify upload stats & non-destructive expired cleanup (2 fresh uploads stay intact)
  const upStats = await (await fetch(host + "/api/uploads/stats")).json();
  assert.equal(upStats.remaining_files, 2);
  const upClean = await (
    await fetch(host + "/api/uploads/cleanup", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ all: false }),
    })
  ).json();
  assert.equal(upClean.removed_files, 0);
  assert.equal(upClean.remaining_files, 2);
  // Configure Assumed Intent directly from the timeout.
  await openControls();
  assert.equal(await pg.textContent("#chatAssumedValue"), "Off");
  assert.equal(await pg.locator('#chatAssumedOptions [role="switch"]').count(), 0);
  await pg.evaluate(() => {
    const el = document.querySelector("#chatAssumedSlider");
    el.value = "6";
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await pg.waitForFunction(() => document.querySelector("#chatAssumedValue").textContent === "6 min");
  await closeControls();
  await pg.waitForFunction(() => document.querySelector("#composerSummary")?.innerText.includes("Auto 6m"));
  await pg.fill("#draft", "Ask before migrating");
  await pg.click("#send");
  await pg.waitForFunction(
    () =>
      !document.querySelector("#assumedIntentBanner").hidden &&
      document.querySelector("#assumedSummary").textContent.includes("Migrate to PostgreSQL") &&
      !!document.querySelector(".genui-rec-badge"),
  );
  // Wait for 5-unit heads-up reminder push notification (fires at t ~1-2s when <= 5 units left)
  await pg.waitForFunction(
    () => window.__notifs.some((n) => n.heading.includes("Auto-proceeding in") && n.body.includes("Migrate to PostgreSQL")),
    null,
    { timeout: 10000 },
  );
  // Wait for Rust daemon timer (6 units * 1s = 6s) to automatically proceed with the recommended choice!
  await pg.waitForFunction(
    () =>
      document.body.innerText.includes("Auto-proceed executed with PostgreSQL.") &&
      document.querySelector("#assumedIntentBanner").hidden &&
      document.querySelector("#tasksButton").dataset.running === "0",
    null,
    { timeout: 14000 },
  );
  // Verify quick snooze (+15m) extends the deadline & Cancel clears the banner
  await pg.fill("#draft", "Snooze check migration");
  await pg.click("#send");
  await pg.waitForFunction(() => !document.querySelector("#assumedIntentBanner").hidden);
  const beforeCountdown = await pg.textContent("#assumedCountdown");
  await pg.click("#assumedSnoozeBtn");
  await pg.waitForFunction(
    (prev) => {
      const cur = document.querySelector("#assumedCountdown")?.textContent || "";
      return cur !== prev && /^1\ds|^2\ds/.test(cur);
    },
    beforeCountdown,
  );
  await pg.click("#assumedCancelBtn");
  await pg.waitForFunction(() => document.querySelector("#assumedIntentBanner").hidden);
  await pg.waitForSelector("#needsInputBanner:visible");
  await pg.click("#needsInputDismissBtn");
  await pg.waitForSelector("#needsInputBanner", { state: "hidden" });
  await openControls();
  await pg.click('#chatAssumedPresets [data-mins="0"]');
  await pg.waitForFunction(() => document.querySelector("#chatAssumedSlider").value === "0");
  await closeControls();
  await pg.fill("#draft", "keep this draft");
  const checkLayout = async () => {
    const scrollback = pg.locator("#scrollback");
    await checkFlatSurfaces();
    // Both sidebars share the same flat tonal surface with no blur or grain overlay.
    assert.ok(await pg.evaluate(() => {
      const history = document.querySelector("#history");
      const controls = document.querySelector("#controlPanel");
      const left = getComputedStyle(history);
      const right = getComputedStyle(controls);
      return left.backdropFilter === "none" && right.backdropFilter === "none" &&
        right.backgroundColor === left.backgroundColor &&
        left.backgroundImage === "none" && right.backgroundImage === "none" &&
        left.boxShadow === "none" && right.boxShadow === "none";
    }));
    // The rounded floating header stays inset and lets transcript messages scroll behind its blur.
    assert.ok(await scrollback.evaluate((el) => {
      el.scrollTop = 0;
      const bar = document.querySelector(".top-bar");
      const first = document.querySelector("#messages article");
      const rect = bar.getBoundingClientRect();
      const scrollerRect = el.getBoundingClientRect();
      const barStyle = getComputedStyle(bar);
      const blur = barStyle.backdropFilter || barStyle.webkitBackdropFilter || "";
      if (rect.left < 5 || rect.top < 5 || innerWidth - rect.right < 5 ||
          parseFloat(barStyle.borderRadius) < 18 || !blur.includes("blur(")) return false;
      if (first.getBoundingClientRect().top < rect.bottom - 1) return false;
      if (scrollerRect.top > rect.top + 1) return false;
      el.scrollTop = 120;
      if (Math.abs(bar.getBoundingClientRect().top - rect.top) >= 1 ||
          first.getBoundingClientRect().top >= rect.bottom ||
          !bar.contains(document.elementFromPoint(Math.round(rect.left + 20), Math.round(rect.top + rect.height / 2)))) {
        return false;
      }
      // Showing any banner between the header and transcript yields scroll-behind cleanly; hiding restores it.
      for (const id of ["permissionBanner", "handoffHostBanner", "contextLoopBanner"]) {
        const banner = document.getElementById(id);
        if (!banner || !banner.hidden) return false;
        banner.hidden = false;
        const shownTop = el.getBoundingClientRect().top;
        const bannerBottom = banner.getBoundingClientRect().bottom;
        banner.hidden = true;
        const restoredTop = el.getBoundingClientRect().top;
        if (shownTop < bannerBottom - 1 || restoredTop > rect.top + 1) return false;
      }
      return true;
    }));
    await scrollback.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    await pg.waitForFunction(() => {
      const area = document.querySelector(".compose-area");
      const composer = document.querySelector("#composer");
      const scroller = document.querySelector("#scrollback");
      return scroller.getBoundingClientRect().bottom >= composer.getBoundingClientRect().bottom - 1 &&
        document.querySelector("#messages article:last-child").getBoundingClientRect().bottom <=
          area.getBoundingClientRect().top + 1;
    });
    const top = (await pg.locator("#composer").boundingBox()).y;
    const reading = await scrollback.evaluate((el) => {
      el.scrollTop -= 130;
      return el.scrollTop;
    });
    assert.ok(await pg.evaluate(() => {
      const glass = document.querySelector("#composer");
      const last = document.querySelector("#messages article:last-child");
      const { top, left } = glass.getBoundingClientRect();
      const blur = getComputedStyle(glass).backdropFilter || getComputedStyle(glass).webkitBackdropFilter || "";
      return last.getBoundingClientRect().bottom > top && blur.includes("blur") &&
        glass.contains(document.elementFromPoint(left + 36, top + 16));
    }));
    if (process.env.ACE_CONTROL_SHOTS)
      await pg.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/flat-" + pg.viewportSize().width + ".png" });
    await pg.fill("#draft", "keep this draft\nline two\nline three");
    await pg.waitForFunction((y) => document.querySelector("#composer").getBoundingClientRect().top < y, top);
    assert.equal(await scrollback.evaluate((el) => el.scrollTop), reading);
    await scrollback.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    await pg.waitForFunction(() => document.querySelector("#messages article:last-child").getBoundingClientRect().bottom <=
      document.querySelector(".compose-area").getBoundingClientRect().top + 1);
    await pg.fill("#draft", "keep this draft");
    await pg.waitForFunction(() => {
      const el = document.querySelector("#scrollback");
      return Math.abs(el.scrollHeight - el.scrollTop - el.clientHeight) < 2;
    });
  };
  const checkPhoneTools = async () => {
    const model = await pg.locator("#composerOptionsBtn").boundingBox();
    const loop = await pg.locator("#composerLoopBtn").boundingBox();
    const actions = await pg.locator(".compose-actions").boundingBox();
    assert.ok(model.x + model.width < loop.x && model.y === loop.y);
    assert.ok(loop.y + loop.height < actions.y);
    assert.ok(await pg.isVisible("#composerLoopLabel"));
    assert.ok(await pg.locator("#chatTargetProvider").evaluate((el) => el.clientWidth >= el.scrollWidth));
    assert.ok(
      await pg.locator("#composerSummary").evaluate((el) =>
        el.clientWidth > 0 && el.firstElementChild.getBoundingClientRect().right <= el.getBoundingClientRect().right,
      ),
    );
    assert.ok(
      await pg.locator(".compose-actions button:visible").evaluateAll((buttons) =>
        buttons.every((button) => button.offsetWidth >= 40 && button.offsetHeight >= 40),
      ),
    );
  };
  for (const [width, height] of [
    [320, 640],
    [384, 822],
    [720, 812],
    [1320, 820],
    [360, 405],
  ]) {
    await pg.setViewportSize({ width, height });
    await pg.focus("#draft");
    await pause(200);
    const rect = await pg.locator("#send").boundingBox();
    assert.ok(rect.y + rect.height <= height && rect.x + rect.width <= width);
    await checkLayout();
    if (width <= 384) await checkPhoneTools();
    if (width === 1320) {
      const model = await pg.locator("#composerOptionsBtn").boundingBox();
      assert.ok(model.y < rect.y + rect.height && rect.y < model.y + model.height);
    }
    assert.ok(
      await pg.evaluate(
        () =>
          document.querySelector("#scrollback").scrollWidth <=
          document.querySelector("#scrollback").clientWidth,
      ),
    );
  }
  await pickProvider("codex");
  await openControls();
  await pg.waitForFunction(() => document.querySelector("#chatMode").value === "danger-full-access");
  assert.equal(await pg.inputValue("#chatEffort"), "high");
  await pg.click("#autoCheck");
  await pg.waitForFunction(
    () => document.querySelector("#autoCheck").getAttribute("aria-checked") === "true",
  );
  await closeControls();
  await pg.fill("#draft", "check delay");
  await pg.click("#send");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "1" &&
    document.querySelector("article.assistant:last-child pre"));
  assert.equal(await pg.locator("#messages .thinking, #messages .is-streaming").count(), 0);
  await pg.waitForSelector(".delegation-link:has-text('Subagent checking work')");
  const checking = pg.locator(".delegation").filter({hasText:"Subagent checking work"});
  await checking.locator(".delegation-link").tap();
  await checking.locator(".progress-pass").last().locator(".progress-thinking summary").tap();
  await checking.locator(".progress-thinking .progress-step").waitFor();
  assert.equal(await checking.locator(".progress-pass").count(), 2);
  assert.match(await checking.locator(".progress-pass").last().innerText(), /Thinking[\s\S]*Running/);
  assert.doesNotMatch(await checking.locator(".progress-pass").last().innerText(), /Tool calls|private/);
  await checking.locator(".delegation-link").tap();
  const sidebarBadge = pg.locator(`#spaces [data-chat-id="${activeChat}"] .chat-status-label:text-is('Working')`);
  assert.equal(await sidebarBadge.textContent(), "Working");
  await pg.click("#tasksButton");
  assert.equal(await pg.getAttribute("#tasksButton", "data-running"), "1");
  assert.equal(await pg.locator('#taskList [data-status="running"]').count(), 1);
  await pg.waitForFunction(() => document.querySelector("#taskList").innerText.includes("Checking"));
  await pg.click('#taskList [data-status="running"] .task-link');
  assert.equal(await pg.innerText("#taskStatus"), "Checking");
  assert.match(await pg.innerText("#taskTranscript"), /check delay/);
  assert.match(await pg.innerText("#taskTranscript"), /Completion check/);
  assert.ok(await pg.locator("#taskTranscript").evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight < 2));
  assert.ok(await pg.locator("#taskTranscript").evaluate(el => el.scrollWidth === el.clientWidth));
  await pg.keyboard.press("Escape");
  await pg.waitForSelector("#taskList:visible");
  await pg.click("#taskList .task-stop");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "0");
  await sidebarBadge.waitFor({ state: "detached" });
  await pg.click("#taskDialog [data-close]");
  await openControls();
  await pg.click("#autoCheck");
  await pg.waitForFunction(() => document.querySelector("#autoCheck").getAttribute("aria-checked") === "false");
  await closeControls();
  await pg.fill("#draft", "menu wait");
  const idleOptions = await pg.locator("#composerOptionsBtn").boundingBox();
  const idlePlaceholder = await pg.getAttribute("#draft", "placeholder");
  await pg.click("#send");
  await pg.waitForSelector('#tasksButton[data-running="1"]');
  await checkPhoneTools();
  const delegatedLink = pg.locator("#messages .delegation-link", { hasText: "Sent to subagent" });
  await delegatedLink.tap();
  const inline = pg.locator(".delegation[open] .progress-body");
  await inline.getByText("Thinking summary", {exact:true}).waitFor();
  await inline.getByText("Tool calls · 3").waitFor();
  assert.equal(await inline.locator("details[open]").count(), 0);
  await inline.locator(".progress-thinking summary").tap();
  await inline.locator(".progress-summary strong").waitFor();
  assert.equal(await inline.locator(".progress-summary li").count(), 2);
  await inline.getByText("Checking contrast.", {exact:true}).waitFor();
  await inline.getByText("No reasoning summary was shared.", {exact:true}).waitFor();
  assert.doesNotMatch(await inline.innerText(), /superseded|private|foreign/);
  await inline.locator(".progress-tools summary").tap();
  const calls = inline.locator(".progress-tools .progress-step");
  await calls.last().waitFor();
  assert.equal(await calls.count(), 3);
  assert.match(await calls.first().innerText(), /list_workspaces[\s\S]*Finished · 65 ms/);
  assert.match(await calls.nth(1).innerText(), /Failed · exit 7 · 1.3 s/);
  assert.match(await calls.last().innerText(), /Run command[\s\S]*Running/);
  await calls.first().getByText("atlas", {exact:false}).waitFor();
  assert.equal(await calls.first().locator("pre").textContent(), "atlas\nnebula <img src=x>");
  assert.equal(await calls.nth(1).locator("pre").textContent(), "Connection refused\n[redacted]");
  assert.equal(await calls.locator("img").count(), 0);
  assert.ok(!(JSON.stringify(await history())).includes("Connection refused"));
  writeFileSync(dir + "/menu-more", "");
  await inline.locator(".progress-tools").nth(1).waitFor();
  assert.equal(await inline.locator("details[open]").count(), 2);
  assert.deepEqual(await inline.locator(".progress-stream > *").evaluateAll(nodes => nodes.map(n => n.className)),
    ["progress-thinking","progress-tools","message-body progress-output","message-body progress-output","progress-tools"]);
  assert.equal(await inline.locator(".progress-output").last().innerText(), "Still working 🛠️.");
  await inline.locator(".progress-tools summary").last().tap();
  await calls.filter({hasText:"view_image"}).waitFor();
  assert.match(await calls.last().innerText(), /No text output was saved/);
  assert.equal(await calls.count(), 4);
  assert.ok(await inline.evaluate(el => el.scrollWidth === el.clientWidth));
  if (process.env.ACE_CONTROL_SHOTS) {
    const size = pg.viewportSize();
    await pg.setViewportSize({width: 384, height: 822});
    await inline.locator(".progress-thinking summary").tap();
    await inline.evaluate(el => el.scrollIntoView({block:"center"}));
    await pg.screenshot({path:process.env.ACE_CONTROL_SHOTS + "/subagent-progress.png"});
    await pg.setViewportSize(size);
  }
  await inline.getByText(/Working \d+/).waitFor();
  assert.match(await inline.innerText(), /Run command[\s\S]*Running/);
  assert.doesNotMatch(await inline.innerText(), /foreign|private/);
  assert.ok(await pg.isHidden("#taskDialog"));
  await pg.click(".delegation[open] .task-jump");
  await pg.waitForSelector("#taskDetail:visible");
  assert.match(await pg.textContent("#taskGoal"), /menu wait/);
  await pg.click("#taskDialog [data-close]");
  await delegatedLink.tap();
  await inline.waitFor({ state: "hidden" });
  await pg.fill("#draft", "What is the menu for?");
  await pg.click("#send");
  await pg.waitForSelector("#stop:visible");
  assert.equal(await pg.getAttribute("#tasksButton", "data-running"), "1");
  assert.equal(await sidebarBadge.textContent(), "Working");
  // The provider withholds the final item until both the page and the
  // persisted transcript contain only the live parent thread's deltas.
  await pg.waitForSelector("#messages .is-streaming:has-text('Direct menu 🧭')");
  const partial = (await history()).at(-1);
  assert.equal(partial.status, "running");
  assert.equal(partial.text, "Direct menu 🧭");
  writeFileSync(dir + "/main-next", "");
  await pg.waitForSelector("article.assistant[data-status=completed]:has-text('Direct menu 🧭 explanation')");
  assert.equal(await delegatedLink.count(), 1);
  assert.equal(await pg.locator("#messages .user .message-body", { hasText: "menu wait" }).count(), 1);
  assert.ok(!(await pg.textContent("#messages")).includes("ACE_DELEGATE_"));
  const directAnswer = (await history()).at(-1);
  assert.equal(directAnswer.task_id, undefined);
  assert.equal(directAnswer.text, "Direct menu 🧭 explanation");
  assert.equal(await pg.getAttribute("#draft", "placeholder"), idlePlaceholder);
  assert.ok(await pg.isHidden("#stop"));
  assert.ok(await pg.isEditable("#draft"));
  assert.equal((await pg.locator("#composerOptionsBtn").boundingBox()).width, idleOptions.width);
  await pg.fill("#draft", "test microphone\n\n");
  await pg.click("#voiceToggleBtn");
  await pg.evaluate(() => window.__aceNativePartial("while work", window.__request.id));
  assert.equal(await pg.inputValue("#draft"), "test microphone\n\n");
  await pg.click("#send");
  assert.equal(await dictationStatus.innerText(), "Transcribing…");
  assert.equal(await pg.inputValue("#draft"), "test microphone\n\n");
  await pg.evaluate(() => window.__aceNativeResult("while working", window.__stopped, 0));
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "2");
  assert.equal(await sidebarBadge.textContent(), "Working");
  // A second device should see background tasks without loading this conversation.
  const sidebar = await browser.newPage({
    storageState: await pg.context().storageState(),
    viewport: { width: 802, height: 822 },
    serviceWorkers: "block",
  });
  sidebar.setDefaultTimeout(7500);
  await sidebar.addInitScript(() => localStorage.removeItem("ace.active"));
  await sidebar.goto(pg.url().split("#")[0]);
  if (await sidebar.locator("#history").evaluate((el) => el.inert)) await sidebar.click("#historyButton");
  const background = sidebar.locator(`#spaces .history-row:not(.selected)[data-chat-id="${activeChat}"] .chat-status-label:text-is('Working')`);
  await background.waitFor();
  assert.equal(await background.innerText(), "Working");
  assert.equal(await sidebar.locator("#spaces .chat-status-label:text-is('Working')").count(), 1);
  assert.ok(await background.evaluate(el => el.getBoundingClientRect().right <= el.parentElement.getBoundingClientRect().right));
  const otherManage = sidebar.locator(`#spaces [data-chat-id="${activeChat}"] + .icon-button`);
  await otherManage.click();
  await sidebar.fill("#contextName", "Two live tasks");
  await sidebar.click("#renameContext");
  await pg.waitForFunction(() => document.querySelector("#spaces .history-row.selected span")?.textContent === "Two live tasks");
  assert.equal(await background.innerText(), "Working");
  assert.equal(await sidebar.evaluate(() => localStorage.getItem("ace.active")), "");
  if (process.env.ACE_DRAWER_SHOTS)
    await sidebar.screenshot({path: process.env.ACE_DRAWER_SHOTS + "/subagents.png"});
  let parallel;
  for (let i = 0; i < 100; i++) {
    parallel = (await history()).filter((m) => m.task_id).slice(-4);
    if (parallel[1].text.startsWith("Working ") && parallel[3].text.startsWith("Working ")) break;
    await pause(50);
  }
  assert.match(parallel[1].text, /^Working /);
  assert.match(parallel[3].text, /^Working /);
  assert.equal(await pg.locator('#messages [data-status="running"], #prismStage.working, #messages .thinking, #messages .is-streaming').count(), 0);
  assert.equal(await delegatedLink.count(), 2);
  assert.equal(await delegatedLink.last().getAttribute("data-task"), parallel[3].task_id);
  if (process.env.ACE_CONTROL_SHOTS)
    await pg.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/background-tasks.png" });
  assert.equal(parallel[2].text, "test microphone\n\nwhile working");
  assert.ok(parallel[2].dictated && parallel[3].status === "running");
  assert.equal(parallel[3].task_id, parallel[2].task_id);
  assert.notEqual(parallel[3].task_id, parallel[1].task_id);
  assert.ok(parallel.every(m => !m.text.includes("foreign answer")));
  await pg.click("#tasksButton");
  assert.equal(await pg.getAttribute("#tasksButton", "data-running"), "2");
  assert.equal(await pg.locator('#taskList [data-status="running"]').count(), 2);
  assert.match(await pg.innerText("#taskList"), /Snooze check migration/);
  assert.equal(await pg.locator("#taskList .task-adjust").count(), 2);
  assert.equal(parallel[1].activity.action, "command");
  assert.equal(parallel[1].activity.finished, false);
  assert.ok(!JSON.stringify(parallel).includes("private-"));
  if (process.env.ACE_CONTROL_SHOTS)
    await pg.screenshot({path: process.env.ACE_CONTROL_SHOTS + "/tasks.png"});
  await pg.locator('#taskList [data-status="running"] .task-link').first().tap();
  assert.equal(await pg.innerText("#taskStatus"), "Running");
  assert.match(await pg.innerText("#taskActivity"), /Running a command/);
  assert.match(await pg.innerText("#taskTranscript"), /menu wait/);
  assert.ok((await pg.innerText("#taskTranscript")).includes(parallel[1].text.split("\n")[0]));
  assert.equal(await pg.locator("#taskTranscript .progress-output").last().innerText(), "Still working 🛠️.");
  assert.ok(!(await pg.innerText("#taskTranscript")).includes(parallel[3].text));
  await pg.locator("#taskTranscript .progress-tools summary").first().tap();
  await pg.locator("#taskTranscript pre.progress-result").filter({hasText:"Connection refused"}).waitFor();
  assert.ok(await pg.isHidden("#taskList"));
  for (const [width, height] of [[320, 640], [384, 822], [802, 822], [1280, 820], [360, 405]]) {
    await pg.setViewportSize({width,height});
    await pg.waitForFunction(() => {
      const panel = document.querySelector("#taskDialog");
      return panel.matches(":modal") === (innerWidth < 1080) && !panel.getAnimations().length;
    });
    assert.ok(await pg.locator("#taskActions").evaluate(el => {
      const rect = el.getBoundingClientRect();
      return rect.x >= 0 && rect.right <= innerWidth && rect.bottom <= innerHeight &&
        el.scrollWidth === el.clientWidth && el.previousElementSibling.clientHeight > 80;
    }));
  }
  // The last two sizes can have identical scroll padding. Let the resize
  // observer run before positioning the reader for the task update.
  await pg.evaluate(() => new Promise(resolve =>
    requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await pg.waitForFunction(() => {
    const scroller = document.querySelector("#scrollback");
    const style = getComputedStyle(scroller);
    return scroller.style.getPropertyValue("--bar-height") === document.querySelector(".top-bar").offsetHeight + "px" &&
      parseFloat(style.scrollPaddingBottom) === document.querySelector(".compose-area").offsetHeight;
  });
  const readingPosition = await pg.locator("#scrollback").evaluate(el => {
    el.scrollTop = el.scrollHeight - el.clientHeight - 45;
    return el.scrollTop;
  });
  writeFileSync(dir + "/menu-next", "");
  await pg.waitForFunction(() => document.querySelector("#taskTranscript").textContent.includes("Menu preview"));
  assert.doesNotMatch(await pg.textContent("#messages"), /Menu preview/);
  assert.equal(await pg.locator("#scrollback").evaluate(el => el.scrollTop), readingPosition);
  assert.match(await pg.innerText("#taskActivity"), /Command finished/);
  await pg.locator("#taskTranscript pre.progress-result").filter({hasText:"Build passed 🛠️"}).waitFor();
  assert.equal(await pg.locator("#taskTranscript img").count(), 0);
  assert.ok(await pg.locator("#taskDialog").evaluate(el => el.scrollWidth === el.clientWidth));
  if (process.env.ACE_CONTROL_SHOTS)
    await pg.screenshot({path: process.env.ACE_CONTROL_SHOTS + "/activity.png"});
  await pg.click("#taskBack");
  await pg.locator('#taskList [data-status="running"] .task-link').last().tap();
  assert.match(await pg.innerText("#taskTranscript"), /test microphone\n\nwhile working/);
  assert.doesNotMatch(await pg.innerText("#taskTranscript"), /menu wait|Menu preview/);
  assert.ok(await pg.isHidden("#taskActivity"));
  await pg.click("#taskActions .task-jump");
  assert.equal(await pg.inputValue("#draft"), "");
  for (const selector of ["#send", "#tasksButton"]) {
    const rect = await pg.locator(selector).boundingBox();
    assert.ok(rect.x >= 0 && rect.x + rect.width <= 360 && rect.y + rect.height <= 405);
  }
  // No guess on a vague correction. Preserve the draft and let the user pick.
  await pg.fill("#draft", "Actually use blue instead");
  await pg.click("#send");
  await pg.waitForSelector("#taskDialog[open]");
  assert.match(await pg.innerText("#taskHint"), /Choose which/);
  await pg.locator('#taskList [data-status="running"] .task-link').first().click();
  await pg.click("#taskActions .task-adjust");
  assert.equal(await pg.inputValue("#draft"), "Actually use blue instead");
  assert.match(await pg.innerText("#taskRecipient"), /menu wait/);
  await pg.click("#taskRecipient");
  // A unique correction must reach the existing process with no second launch.
  await pg.fill("#draft", "Actually change the microphone instead");
  await pg.click("#send");
  await pg.waitForFunction(() => document.body.innerText.includes("Adjusted in"));
  const adjusted = (await history()).filter((m) => m.task_id).slice(-6);
  assert.equal(adjusted[1].status, "running");
  assert.equal(adjusted[3].status, "adjusted");
  assert.equal(await pg.locator('article[data-id="'+adjusted[3].id+'"]').count(), 0);
  assert.equal(adjusted[5].task_id, parallel[3].task_id);
  await background.waitFor();
  assert.equal(adjusted[5].text, "Adjusted in "+parallel[3].text.split(" ")[1]+" Actually change the microphone instead");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "1");
  await pg.click("#tasksButton");
  await pg.click("#newTask");
  await pg.fill("#draft", "Actually make it wait");
  await pg.click("#send");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "2");
  await pg.click("#tasksButton");
  await pg.locator('#taskList [data-status="running"] .task-link').last().click();
  await pg.click("#taskActions .task-stop");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "1");
  assert.equal(await pg.innerText("#taskStatus"), "Stopped");
  assert.ok(await pg.isHidden("#taskActions .task-stop"));
  await pg.click("#taskBack");
  assert.equal(await pg.locator('#taskList [data-status="running"] .task-link').count(), 1);
  await pg.click("#taskDialog [data-close]");
  assert.equal((await history()).at(-1).status,"stopped");
  const earlier = (await history()).find((m) => m.text === "Snooze check migration");
  const followEarlier = pg.locator('article[data-id="'+earlier.id+'"] + article .task-follow');
  await followEarlier.click();
  await pg.fill("#draft", "resume the earlier task");
  await pg.click("#send");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "2");
  assert.ok(await pg.isHidden("#taskRecipient"));
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "1");
  const completed = await history();
  assert.equal(completed.at(-1).status, "completed");
  assert.equal(completed.at(-1).task_id, earlier.task_id);
  assert.ok(completed.find(m=>m.id===parallel[1].id).status==="running");
  // Another client adjusts the task while this client is inspecting it.
  await pg.click("#tasksButton");
  await pg.click('#taskList [data-status="running"] .task-link');
  const {provider, model, mode, effort, swarm, task_id} = parallel[1];
  const change = await fetch(host + "/api/chats/" + activeChat + "/messages", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ provider, model, mode, effort, swarm, task_id,
      request_id: randomUUID(), text:"Update the menu" }),
  });
  assert.ok(change.ok, await change.text());
  await pg.waitForSelector('#tasksButton[data-running="0"]');
  await pg.waitForFunction(() => document.querySelector("#taskStatus").textContent === "Completed");
  assert.match(await pg.innerText("#taskTranscript"), /Menu preview/);
  assert.match(await pg.innerText("#taskTranscript"), /Adjusted in .* Update the menu/);
  assert.doesNotMatch(await pg.innerText("#taskTranscript"), /microphone/);
  assert.ok(await pg.isHidden("#taskActivity"));
  assert.ok((await history()).every(m => !m.activity));
  await pg.click("#taskDialog [data-close]");
  assert.equal(await pg.getAttribute("#tasksButton", "data-running"), "0");
  await background.waitFor({ state: "detached" });
  await sidebar.close();
  assert.equal(await delegatedLink.count(), 0);
  const archivedProgress = pg.locator(".delegation", {hasText:"Subagent progress"}).filter({has:pg.locator('[data-task="' + task_id + '"]')}).first();
  await archivedProgress.locator(".delegation-link").click();
  await archivedProgress.getByText(/Menu preview/).waitFor();
  await archivedProgress.locator(".progress-thinking summary").click();
  assert.equal(await archivedProgress.locator(".progress-output").count(), 3);
  for (const group of await archivedProgress.locator(".progress-tools summary").all()) await group.click();
  const savedCalls = archivedProgress.locator(".progress-tools .progress-step");
  await savedCalls.nth(3).waitFor();
  assert.equal(await savedCalls.count(), 4);
  assert.match(await savedCalls.nth(2).innerText(), /Finished · exit 0/);
  await savedCalls.nth(2).getByText("Build passed 🛠️", {exact:true}).waitFor();
  await savedCalls.first().getByText("atlas", {exact:false}).waitFor();
  assert.doesNotMatch(await archivedProgress.innerText(), /private|foreign|microphone/);
  assert.equal(await archivedProgress.locator("img").count(), 0);
  assert.equal(await archivedProgress.locator(".progress-summary strong").innerText(), "menu layout");
  await archivedProgress.locator(".delegation-link").click();
  // A single turn can have multiple live workers. A semantic adjustment
  // must pick the intended worker even without literal word overlap.
  await pg.fill("#draft", "Installed on my Studio?");
  await pg.click("#send");
  const install = pg.locator(".genui-decision", {hasText:"Install the update on your Studio?"});
  await install.waitFor();
  assert.match(await install.innerText(), /approval required/i);
  assert.equal(await install.locator(".genui-rec").count(), 0);
  // The fixture only acknowledges the selection. A third offer reflects
  // the two explicit choices and starts the Assumed Intent approval countdown.
  await openControls();
  await pg.click('#chatAssumedPresets [data-mins="30"]');
  await pg.waitForFunction(() => document.querySelector("#chatAssumedSlider").value === "30");
  await closeControls();
  for (let n = 0; n < 2; n++) {
    assert.equal(await install.nth(n).locator(".genui-rec").count(), 0);
    await install.nth(n).getByRole("button", {name:"Choose Install the update"}).click();
    await pg.locator("article.assistant[data-status=completed]", {hasText:"Simulated Studio update confirmed."}).nth(n).waitFor();
    await pg.fill("#draft", "Installed on my Studio?");
    await pg.click("#send");
    await install.nth(n+1).waitFor();
  }
  const personalised = install.nth(2);
  assert.match(await personalised.innerText(), /last 2 choices for this question/i);
  assert.match(await personalised.locator(".genui-dec-opt:has(.genui-rec)").innerText(), /Install the update/);
  assert.match(await personalised.innerText(), /approval required/i);
  await pg.waitForFunction(
    () =>
      !document.querySelector("#assumedIntentBanner").hidden &&
      document.querySelector("#assumedSummary").textContent.includes("Auto-approving") &&
      document.querySelector("#assumedSummary").textContent.includes("my Studio"),
  );
  if (process.env.ACE_INTENT_SHOT) {
    const size = pg.viewportSize();
    await pg.setViewportSize({width:384, height:822});
    await personalised.evaluate(el => el.scrollIntoView({block:"center", behavior:"instant"}));
    await pg.waitForTimeout(400);
    await pg.screenshot({path:process.env.ACE_INTENT_SHOT, animations:"disabled"});
    await pg.setViewportSize(size);
  }
  await openControls();
  await pg.click('#chatAssumedPresets [data-mins="0"]');
  await pg.waitForFunction(() => document.querySelector("#chatAssumedSlider").value === "0");
  await closeControls();
  assert.ok(await pg.isHidden("#assumedIntentBanner"));
  await pg.fill("#draft", "Review the invoice. Audit translations.");
  await pg.click("#send");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "2");
  const group = pg.locator("article.user", {hasText:"Review the invoice. Audit translations."});
  await group.locator(".delegation-link").nth(1).waitFor();
  assert.equal(await group.count(), 1);
  const split = (await history()).slice(-3);
  assert.equal(new Set(split.map(m=>m.request_id)).size, 1);
  assert.notEqual(split[1].task_id,split[2].task_id);
  for (const [i, part] of ["invoice", "locales"].entries()) {
    const details = group.locator(".delegation").nth(i);
    await details.locator(".delegation-link").click();
    await details.locator(".progress-body").getByText("Checking "+part).waitFor();
    await details.locator(".progress-tools summary").click();
    await details.locator(".progress-step").getByText("read_"+part).waitFor();
    assert.equal(await details.locator(".progress-step").count(), 1);
    assert.doesNotMatch(await details.innerText(), i ? /Checking invoice/ : /Checking locales/);
  }
  await pg.fill("#draft", "The French copy takes priority.");
  await pg.emulateMedia({ colorScheme: "light" });
  await pg.waitForFunction(() => getComputedStyle(document.documentElement).colorScheme === "light");
  assert.equal(await pg.inputValue("#draft"), "The French copy takes priority.");
  assert.equal(await group.locator(".delegation[open]").count(), 2);
  assert.equal(await pg.evaluate(() => getComputedStyle(document.body).backgroundColor), "rgb(255, 255, 255)");
  assert.ok(await pg.evaluate(() => {
    const btn = document.querySelector("#voiceModeBtn");
    const svg = btn?.querySelector("svg path");
    const headerHasLogo = !!document.querySelector(".top-bar :is(img, picture, #prismStage)");
    const lightSidebar = document.querySelector('.sidebar-brand source[srcset="/prism-light.svg"]');
    const lightPair = document.querySelector('#pairDialog source[srcset="/prism-light.svg"]');
    return btn && btn.dataset.icon === "waveform" && !btn.querySelector(".voice-orb") &&
      !!svg && svg.getAttribute("d").includes("M4 10v4") && !headerHasLogo && !!lightSidebar && !!lightPair;
  }));
  await checkFlatSurfaces();
  if (process.env.ACE_CONTROL_SHOTS) {
    const size = pg.viewportSize();
    for (const width of [384, 802, 1280]) {
      await pg.setViewportSize({width, height: 890});
      await group.evaluate(el => el.scrollIntoView({block:"center"}));
      await pg.screenshot({ path: process.env.ACE_CONTROL_SHOTS + "/tasks-light-" + width + ".png", animations: "disabled" });
    }
    await pg.setViewportSize(size);
  }
  await pg.click("#send");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "1");
  await pg.waitForSelector("article.assistant[data-status=completed]:has-text('The French copy takes priority.')");
  assert.equal((await history()).at(-1).task_id,split[2].task_id);
  await pg.click("#tasksButton");
  assert.match(await pg.innerText("#taskList"), /Review the invoice/);
  assert.doesNotMatch(await pg.innerText('#taskList [data-status="running"]'), /translations/);
  assert.match(await pg.innerText("#taskList"), /translations/);
  await pg.click("#taskList .task-stop");
  await pg.waitForFunction(() => document.querySelector("#tasksButton").dataset.running === "0");
  await pg.click("#taskDialog [data-close]");
  await pg.emulateMedia({ colorScheme: "dark" });
  await pg.waitForFunction(() => getComputedStyle(document.body).backgroundColor === "rgb(0, 0, 0)");
  await pg.waitForFunction(() => !document.querySelector("#composer").getAnimations().length);
  await checkNeutralDarkMode();
  // For a one-shot CLI, cancellation of the prompt leaves both the agent and draft intact.
  await openControls();
  await pg.click("#turnOptions .permission-advanced");
  await pg.selectOption("#chatMode", "read-only");
  await closeControls();
  await pg.fill("#draft", "review the report and wait");
  await pg.click("#send");
  await pg.waitForSelector('#tasksButton[data-running="1"]');
  const oneShot = (await history()).at(-1);
  await pg.fill("#draft", "Actually only review the first page");
  await pg.click("#send");
  await pg.click('#adjustDialog [value="cancel"]');
  assert.equal(await pg.inputValue("#draft"),"Actually only review the first page");
  assert.equal((await history()).at(-1).id, oneShot.id);
  await pg.click("#send");
  await pg.click('#adjustDialog [value="restart"]');
  await pg.waitForSelector('#tasksButton[data-running="0"]');
  const restarted = (await history()).slice(-3);
  assert.equal(restarted[0].status,"adjusted");
  await pg.waitForSelector('article[data-id="'+oneShot.id+'"]', {state:"detached"});
  assert.equal(restarted[2].task_id,oneShot.task_id);
  assert.equal(restarted[2].status,"completed");
  assert.equal(await pg.inputValue("#draft"),"");
  if (await pg.locator("#history").evaluate((el) => el.inert)) await pg.click("#historyButton");
  await pg.click("#newButton");
  await pg.waitForSelector("#view-prism:not(.thread)");
  await require("./drawer.cjs")(pg);
  await pg.click("#historyButton");
  await pg.click(".space-row.selected + .context-group .history-list .history-row");
  await pg.waitForFunction(() => document.body.innerText.includes("Reply stopped"));
  // Keep the isolated checkout across new chats and across a restart. Save
  // host-only account settings by ID without exposing command args or env.
  await pg.setViewportSize({ width: 1240, height: 860 });
  await selectedGroup.locator(".side-new").click();
  await openControls();
  await pg.click("#tune");
  await pg.selectOption("#profileAgent", "@review");
  await pg.fill("#profileModel", "fixture-1");
  await pg.click("#profileDialog .permission-advanced");
  await pg.selectOption("#profileMode", "read-only");
  await pg.selectOption("#profileEffort", "high");
  await pg.fill("#profileName", "Reviewer");
  await pg.check("#defaultProfile");
  await pg.click("#applyProfile");
  await pg.waitForFunction(() => document.querySelector("#chatAgent").value === "#Reviewer");
  await pg.fill("#draft", "check profile " + "🌐".repeat(6400));
  await pg.click("#send");
  await pg.waitForFunction(
    () => document.querySelector("pre code") && document.querySelector("#tasksButton").dataset.running === "0",
  );
  const threadList = await (await fetch(host + "/api/chats")).json();
  assert.equal(threadList.length, 2);
  assert.equal(threadList[0].worktree_path, chat.worktree_path);
  assert.equal(threadList[0].effort, "high");
  const response = await (await fetch(host + "/api/catalog")).text();
  assert.ok(!response.includes("fixture-secret"));
  assert.equal(JSON.parse(response).profiles[0].name, "Reviewer");
  await pg.click(".space-row.selected .icon-button");
  await pg.fill("#renameSpace", "Review branch");
  await pg.check("#pinSpace");
  await pg.click("#editSpace .primary");
  await pg.waitForFunction(() =>
    document.querySelector("#folderName").textContent.includes("Review branch"),
  );
  await pg.fill("#draft", "preserve branch draft");
  await pg.click(".space-row.selected .icon-button");
  await pg.click("#archiveSpace");
  await pg.waitForSelector("#archive:not([hidden])");
  assert.equal((await (await fetch(host + "/api/chats")).json()).length, 0);
  assert.equal(
    (
      await fetch(host + "/api/chats", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ provider: "codex", workspace_id: isolatedId }),
      })
    ).status,
    400,
  );
  await pg.click("#archive summary");
  await pg.click("#archivedSpaces .space-link");
  assert.ok(await pg.isHidden("#hideSpace"));
  await pg.click("#archiveSpace");
  await reviewHistory.first().waitFor();
  await reviewHistory.first().click();
  await pg.waitForFunction(() => document.querySelector("#draft").value === "preserve branch draft");
  await selectedGroup.locator(".side-new").click();
  assert.equal(await pg.inputValue("#chatAgent"), "#Reviewer");
  await pg.fill("#draft", "new branch draft");
  await pg.click("#addSpace");
  // Fast folder search finds nested Git repos immediately
  await pg.fill("#folderPath", "nebula");
  await pg.waitForFunction(() =>
    document.querySelector("#directories")?.innerText.includes("nebula-search-demo"),
  );
  await pg.locator("#directories .ws-row", { hasText: "nebula-search-demo" }).click();
  assert.ok((await pg.textContent("#selectedFolderText")).includes("nebula-search-demo"));
  // Direct path + Browse also drills into folder contents cleanly
  await pg.fill("#folderPath", dir);
  await pg.click("#browse");
  await pg.waitForSelector("#directories .ws-row");
  await pg.click("#chooseWorkspace .primary");
  await pg.waitForFunction(() => !document.querySelector("#workspaceDialog").open);
  await pg.waitForFunction(() => !document.querySelector("#draft").value);
  await reviewHistory.first().click();
  await pg.waitForSelector("pre code");
  await selectedGroup.locator(".side-new").click();
  assert.equal(await pg.inputValue("#draft"), "new branch draft");
  await pg.click('[aria-label="New Scratch context"]');
  await pg.waitForFunction(() => document.querySelector("#folderName").textContent.includes("Scratch"));
  assert.equal(await pg.inputValue("#draft"), "");
  assert.equal(await pg.locator(".space-row.selected + .context-group .history-row").count(), 0);
  await pg.fill("#draft", "a separate Scratch draft");
  assert.ok(await reviewHistory.first().isVisible());
  await pg.reload();
  await waitLive();
  await pg.waitForFunction(() => document.querySelector("#draft").value === "a separate Scratch draft");
  assert.equal(await scratchLink.getAttribute("aria-expanded"), "true");
  await reviewHistory.first().waitFor();
  assert.equal(await selectedGroup.locator(".history-list .history-row").count(), 0);
  await reviewHistory.first().click();
  await pg.waitForSelector(".space-row.selected + .context-group .history-row");
  await selectedGroup.locator(".side-new").click();
  assert.equal(await pg.inputValue("#draft"), "new branch draft");
  await pg.click('[aria-label="New Scratch context"]');
  await pg.waitForFunction(() => document.querySelector("#draft").value === "a separate Scratch draft");
  await reviewHistory.first().click();
  await pg.waitForSelector("pre code");
  await selectedGroup.locator(".side-new").click();
  await openHost();
  await pg.click("#uploadsDisclosure summary");
  await pg.waitForFunction(() => document.querySelector("#uploadsMeta")?.textContent.includes("2 files"));
  await pg.click("#clearAllUploadsBtn");
  await pg.waitForFunction(() => document.querySelector("#uploadsMeta")?.textContent.includes("0 files"));
  // Verify Settings -> Host default Assumed Intent & Interface Scale controls
  await pg.click("#assumedDefaultDisclosure summary");
  await pg.click('#defaultAssumedPresets [data-mins="15"]');
  await pg.waitForFunction(() => document.querySelector("#defaultAssumedMeta")?.textContent === "On · 15m");
  await pg.waitForFunction(() => document.querySelector("#composerSummary")?.innerText.includes("Auto 15m"));
  await pg.click('#defaultAssumedPresets [data-mins="0"]');
  await pg.waitForFunction(() => document.querySelector("#defaultAssumedMeta")?.textContent === "Off");
  await pg.click("#uiScaleDisclosure summary");
  await pg.click('#uiScalePresets [data-scale="114"]');
  await pg.waitForFunction(
    () =>
      document.querySelector("#uiScaleMeta")?.textContent === "114%" &&
      getComputedStyle(document.documentElement).getPropertyValue("--ui-scale").trim() === "1.140",
  );
  await pg.click("#uiScaleResetBtn");
  await pg.waitForFunction(() => document.querySelector("#uiScaleMeta")?.textContent === "106%");
  const toggle = pg.locator("#providersList label", { hasText: "Review account" }).locator("input");
  await toggle.uncheck();
  await pg.waitForFunction(() => !document.querySelector("#chatAgent option[value='@review']"));
  assert.equal(
    (
      await fetch(host + "/api/chats", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ provider: "codex", launcher: "review" }),
      })
    ).status,
    400,
  );
  await toggle.check();
  await pg.waitForFunction(() => document.querySelector("#chatAgent option[value='@review']"));
  // CLI Re-auth closes Settings and opens full-stage workspace TTY (listed in sidebar) with OAuth banner
  await pg.locator("#providersList label", { hasText: "OpenAI Codex" }).locator(".reauth-btn").click();
  await pg.waitForFunction(
    () =>
      !document.querySelector("#panelRoot").classList.contains("open") &&
      document.querySelector("#conversation").dataset.mode === "terminal",
  );
  await pg.waitForFunction(() =>
    document.querySelector("#termStage .term-mount:not([hidden]) .xterm-rows")?.innerText.includes("ABCD-1234"),
  );
  assert.ok((await pg.textContent("#termAuthBanner")).includes("ABCD-1234"));
  assert.equal(await pg.locator('#termAuthBanner a[href="https://auth.openai.com/codex/device"]').count(), 1);
  // Spawn a workspace shell TTY directly from sidebar, type straight into the interactive TTY (no separate input box)
  assert.equal(await pg.locator("#termInput").count(), 0);
  await selectedGroup.locator(".side-term-new").click();
  await pg.waitForFunction(
    () =>
      document.querySelectorAll(".space-row.selected + .context-group .workspace-term-list .term-row").length >= 2 &&
      !!document.querySelector("#termStage .term-mount:not([hidden]) .xterm-helper-textarea"),
  );
  await pg.click("#termStage");
  await pg.keyboard.type("echo ace-term-live-ok");
  await pg.keyboard.press("Enter");
  await pg.waitForFunction(() =>
    document
      .querySelector("#termStage .term-mount:not([hidden]) .xterm-rows")
      ?.innerText.includes("ace-term-live-ok"),
  );
  await pg.click("#spaces .space-row.selected .icon-button");
  await pg.click("#hideSpace");
  assert.equal(await pg.getAttribute("#conversation", "data-mode"), "terminal");
  await pg.click("#hiddenWorkspaces summary");
  await pg.click("#hiddenSpaces .space-link");
  assert.ok(await selectedGroup.locator(".term-row.selected").isVisible());
  // Return to chat and jump back into the terminal via its sidebar row, then close both sessions
  await pg.click("#termBackBtn");
  await pg.waitForFunction(() => document.querySelector("#conversation").dataset.mode === "chat");
  await pg.locator(".space-row.selected + .context-group .workspace-term-list .term-row").first().click();
  await pg.waitForFunction(() => document.querySelector("#conversation").dataset.mode === "terminal");
  await pg.locator(".space-row.selected + .context-group .workspace-term-list .term-row-close").first().click();
  await pg.locator("#termCloseBtn").click();
  await pg.waitForFunction(() => document.querySelector("#conversation").dataset.mode === "chat");
  if (peer) {
    assert.ok(linked);
    // A missed offer must recover on return without reloading or downgrading.
    const block = () =>
      pg.route("**/api/peer", (route) => route.fulfill({ status: 503, json: { error: "Unavailable" } }));
    await block();
    await pg.reload();
    await pg.waitForSelector("#peerDialog[open]");
    await pg.unroute("**/api/peer");
    await pg.evaluate(() => window.dispatchEvent(new Event("ace-resume")));
    await waitLive();
    await pg.waitForFunction(() => document.querySelector("#draft").value === "new branch draft");
    assert.equal(await pg.evaluate(() => document.querySelector("#peerDialog").open), false);
    await pg.waitForSelector("#peerDialog", { state: "hidden" });
    // The user can still choose explicit fallback while offline.
    await block();
    await pg.reload();
    await pg.waitForSelector("#peerDialog[open]");
    assert.equal(
      await pg.evaluate((id) => localStorage.getItem("ace.draft.new." + id), isolatedId),
      "new branch draft",
    );
    allowHttp = true;
    await pg.click("#useStandard");
    await pg.waitForFunction(() => document.querySelector("#connLabel").textContent === "Live");
    await pg.waitForFunction(() => document.querySelector("#draft").value === "new branch draft");
    await pg.unroute("**/api/peer");
    await openHost();
    await pg.selectOption("#transport", "peer");
    await waitLive();
  }
  // Move a real Scratch exchange without losing the draft or copying shared files.
  const spaces = await (await fetch(host + "/api/workspaces")).json();
  const scratch = spaces.items.find((w) => w.id === spaces.scratch_id);
  writeFileSync(scratch.path + "/marker.txt", "shared scratch file");
  const startIdea = async (idea) => {
    await pg.setViewportSize({ width: 1240, height: 860 });
    await pg.click('[aria-label="New Scratch context"]');
    await pg.waitForFunction(() => document.querySelector("#folderName").textContent === "Scratch");
    await pg.setViewportSize({ width: 384, height: 822 });
    await pg.fill("#draft", idea);
    await pg.click("#send");
    await pg.waitForSelector("article.check.is-green");
    await pg.fill("#draft", "keep this idea\n\n");
    await pg.click(".top-bar #moveHint");
    await pg.waitForSelector("#moveDestination");
    assert.ok(await pg.isDisabled("#workspaceSubmit"));
    assert.equal(await pg.locator(`#moveDestination option[value="${scratch.id}"]`).count(), 0);
    return pg.evaluate(() => localStorage.getItem("ace.active"));
  };
  const saved = await startIdea("first project idea");
  await pg.selectOption("#moveDestination", String(isolatedId));
  await pg.click("#workspaceSubmit");
  await pg.waitForFunction(() => document.querySelector("#folderName").textContent.includes("Review branch"));
  assert.equal(await pg.evaluate(() => localStorage.getItem("ace.active")), saved);
  assert.equal(await pg.inputValue("#draft"), "keep this idea\n\n");
  assert.equal((await (await fetch(host + "/api/chats/" + saved)).json()).worktree_path, chat.worktree_path);
  const created = await startIdea("second project idea");
  const observer = await browser.newPage({
    storageState: await pg.context().storageState(),
    serviceWorkers: "block",
  });
  observer.setDefaultTimeout(7500);
  await observer.goto(pg.url().split("#")[0]);
  await observer.waitForSelector("#moveHint:visible");
  assert.equal(await observer.evaluate(() => localStorage.getItem("ace.active")), created);
  await pg.selectOption("#moveDestination", "new");
  await pg.fill("#folderPath", dir + "/projects");
  await pg.fill("#spaceName", "New idea");
  await pg.check("#createFolder");
  assert.equal(await pg.textContent("#selectedFolderText"), dir + "/projects/New idea");
  if (process.env.ACE_CONTROL_SHOTS) {
    await pg.waitForTimeout(350);
    await pg.screenshot({path: process.env.ACE_CONTROL_SHOTS + "/move.png"});
  }
  await pg.click("#workspaceSubmit");
  await pg.waitForFunction(() => document.querySelector("#folderName").textContent === "New idea");
  await observer.waitForFunction(() => document.querySelector("#folderName").textContent === "New idea");
  assert.equal(await observer.inputValue("#draft"), "keep this idea\n\n");
  await observer.close();
  assert.deepEqual(readdirSync(dir + "/projects/New idea"), []);
  assert.ok(readdirSync(scratch.path).includes("marker.txt"));
  await pg.reload();
  await waitLive();
  await pg.waitForSelector("article.check.is-green");
  assert.equal(await activeSpaceLink.getAttribute("aria-expanded"), "true");
  assert.ok(await pg.isHidden("#moveHint"));
  assert.equal(await pg.evaluate(() => localStorage.getItem("ace.active")), created);
  assert.equal(await pg.textContent("#folderName"), "New idea");
  assert.equal(await pg.inputValue("#draft"), "keep this idea\n\n");
  assert.equal((await (await fetch(host + "/api/chats?workspace_id=" + scratch.id)).json()).length, 0);
  // The scheduled Reviewer fixture checks that it starts in this workspace.
  writeFileSync(dir + "/projects/New idea/marker.txt", "schedule fixture");
  const ace = (...args) => JSON.parse(execFileSync(process.env.ACE_TEST_BIN || "./target/release/ace",
    ["--url", host, ...args], {encoding:"utf8"}));
  await require("./schedules.cjs")(pg, { pickProvider, pickModel, openControls, closeControls, ace,
    finishRun: (fresh = false) => writeFileSync(dir + (fresh ? "/fresh-next" : "/schedule-next"), "") });
  if (mesh) {
    const devices = await (await fetch(host + "/api/devices")).json();
    const revoke = await fetch(host + "/api/devices/" + devices[0].id, { method: "DELETE" });
    assert.equal(revoke.status, 204);
    await pg.waitForSelector("#pairDialog[open]");
  }
  assert.deepEqual(errors, []);
  console.log(
    "PASS: custom provider choices, Swarm, voice draft, isolated worktree, live agent change, CLI models, Markdown, Bash Run, terminal Paste, long messages, restart, screen sizes, parallel subagents, live task activity, live steering, targeted restarts, cancellation, touch drawer and contexts, account profiles, workspace reuse, archive, restore, scoped drafts, Scratch moves" +
      (peer ? ", P2P and explicit fallback" : "") +
      (mesh ? ", pairing and live revocation" : ""),
  );
}
test()
  .catch((e) => {
    console.error(e);
    process.exitCode = 1;
  })
  .finally(async () => {
    if (browser) await browser.close();
    await halt();
    rmSync(dir, { recursive: true, force: true });
  });
