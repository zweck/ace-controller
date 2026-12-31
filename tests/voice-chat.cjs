// Real daemon and Chromium, scripted multi-provider fixtures, synthetic capture
// and speech bridges. No microphone, external accounts or speech services required.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { setTimeout: pause } = require("node:timers/promises");
const { chromium } = require("playwright");
const dir = mkdtempSync("/tmp/ace-voice-");
const port = process.env.ACE_TEST_PORT || "17896";
const origin = "http://127.0.0.1:" + port;
const peer = Boolean(process.env.ACE_TEST_PEER);
const bench = Boolean(process.env.ACE_VOICE_BENCH);
const target = {provider:"codex", model:"fixture", mode:"dontAsk", effort:"xhigh"};
let browser, daemon, page, chat;
const errors = [];

const codexFixture = String.raw`#!/usr/bin/env node
if (process.argv.includes("--version")) process.exit();
const { existsSync, appendFileSync } = require("node:fs");
const task = process.env.ACE_TASK_ID;
const threadId = task || process.env.ACE_CONTEXT_ID, turnId = String(process.pid);
const send = msg => console.log(JSON.stringify(msg));
const event = (method, params) => send({method, params: {threadId, turnId, ...params}});
const delta = text => event("item/agentMessage/delta", {itemId:"answer",delta:text});
const done = text => {
  event("item/completed", {item:{type:"agentMessage", id:"answer", text}});
  event("turn/completed", {turn:{id:turnId,status:"completed"}});
};
let sandbox, model;
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {method, id, params} = JSON.parse(line);
  if (method === "initialize") send({id, result:{}});
  if (method === "thread/start") {
    sandbox = params.sandbox;
    model = params.model;
    send({id, result:{thread:{id:threadId}, approvalPolicy:"never", sandbox:{type:"workspaceWrite"}}});
  }
  if (method !== "turn/start") return;
  send({id, result:{turn:{id:turnId}}});
  const prompt = params.input[0].text;
  const voice = prompt.includes("[ACE voice chat]");
  appendFileSync(__dirname + "/turns", JSON.stringify({provider:"codex",task,voice,model,effort:params.effort,sandbox,prompt})+"\n");
  if (task) {
    delta("Worker progress. ");
    const timer = setInterval(() => {
      if (!existsSync(__dirname+"/release")) return;
      clearInterval(timer);
      done("Worker progress. Checked the slow tests.");
    }, 25);
  } else if (prompt.endsWith("Investigate the slow tests")) {
    const marker = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0];
    const answer = marker + (voice ? JSON.stringify({say:"I’ll time the slow tests and trace the bottleneck."}) : "");
    delta(answer.slice(0, 6));
    done(answer);
  } else if (prompt.endsWith("Is that still running?")) {
    done(prompt.includes("[ACE active subagents") ? "It’s still running." : "Missing active task.");
  } else if (prompt.endsWith("Can you hear me?")) {
    delta("Yes.");
    setTimeout(() => done("Yes. I can hear you."), 850);
  } else if (prompt.endsWith("Quick check")) {
    done("Codex ready.");
  } else done("Ordinary reply.");
});
`;

const claudeFixture = String.raw`#!/usr/bin/env node
const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("fixture"); process.exit(); }
const { appendFileSync } = require("node:fs");
const flag = name => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : null; };
const prompt = args[args.length - 1];
const task = process.env.ACE_TASK_ID || null;
const voice = prompt.includes("[ACE voice chat]");
const effort = flag("--effort");
const model = flag("--model");
const mode = flag("--permission-mode");
appendFileSync(__dirname + "/turns", JSON.stringify({provider:"claude_code",task,voice,model,mode,effort,prompt})+"\n");
const delta = text => console.log(JSON.stringify({type:"stream_event",event:{delta:{type:"text_delta",text}}}));
const done = text => console.log(JSON.stringify({type:"result",result:text}));
if (task) {
  delta("Claude worker done.");
  done("Claude worker done.");
} else if (prompt.endsWith("Run the audit")) {
  const marker = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0];
  const answer = marker + JSON.stringify({say:"I’ll audit the module now."});
  delta(answer);
  done(answer);
} else {
  delta("Claude ready.");
  done("Claude ready.");
}
`;

const agyFixture = String.raw`#!/usr/bin/env node
const args = process.argv.slice(2);
if (args[0] === "--version") { console.log("fixture"); process.exit(); }
if (args[0] === "models") {
  for (const id of ["gemini-4-neon-xhigh","gemini-4-neon-low","gemini-pro-orchestrator"]) console.log(id + "\tFixture");
  process.exit();
}
const { appendFileSync } = require("node:fs");
const task = process.env.ACE_TASK_ID || null;
const sessionId = "agy-" + process.pid;
const emit = msg => console.log(JSON.stringify({jsonrpc:"2.0",...msg}));
let curModel = "gemini-4-carbon";
let curEffort = "medium";
let curMode = "default";
const buildOptions = () => {
  const opts = [
    {id:"model",currentValue:curModel,options:[
      {value:"gemini-4-carbon"},{value:"gemini-4-neon"},{value:"gemini-pro-orchestrator"}
    ]},
    {id:"mode",currentValue:curMode,options:[{value:"default"},{value:"plan"},{value:"accept-edits"},{value:"auto"}]},
  ];
  if (curModel !== "gemini-pro-orchestrator") {
    opts.splice(1,0,{id:"thought_level",currentValue:curEffort,options:[
      {value:"low"},{value:"medium"},{value:"high"},{value:"xhigh"}
    ]});
  }
  return opts;
};
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {id, method, params} = JSON.parse(line);
  if (method === "initialize") return emit({id, result:{protocolVersion:1}});
  if (method === "session/new") return emit({id, result:{sessionId, configOptions:buildOptions()}});
  if (method === "session/set_config_option") {
    if (params.configId === "model") curModel = params.value;
    if (params.configId === "thought_level") curEffort = params.value;
    if (params.configId === "mode") curMode = params.value;
    return emit({id, result:{configOptions:buildOptions()}});
  }
  if (method !== "session/prompt") return;
  const prompt = params.prompt[0].text;
  const voice = prompt.includes("[ACE voice chat]");
  const reportedEffort = curModel === "gemini-pro-orchestrator" ? null : curEffort;
  appendFileSync(__dirname + "/turns", JSON.stringify({
    provider:"antigravity",task,voice,model:curModel,effort:reportedEffort,mode:curMode,prompt
  })+"\n");
  let text = "Antigravity ready.";
  if (task) text = "Antigravity worker done.";
  else if (prompt.endsWith("Run the audit")) {
    const marker = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0];
    text = marker + JSON.stringify({say:"I’ll audit with Antigravity."});
  }
  emit({method:"session/update",params:{sessionId,update:{sessionUpdate:"agent_message_chunk",content:{type:"text",text}}}});
  emit({id, result:{stopReason:"end_turn"}});
});
`;

const opencodeFixture = String.raw`#!/usr/bin/env node
const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("fixture"); process.exit(); }
if (args[0] === "models") { console.log("vendor/model"); process.exit(); }
const { appendFileSync } = require("node:fs");
const flag = name => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : null; };
const prompt = args[args.length - 1];
const task = process.env.ACE_TASK_ID || null;
const voice = prompt.includes("[ACE voice chat]");
const modelArg = flag("--model");
appendFileSync(__dirname + "/turns", JSON.stringify({provider:"open_code",task,voice,modelArg,prompt})+"\n");
let text = "OpenCode ready.";
if (task) text = "OpenCode worker done.";
else if (prompt.endsWith("Run the audit")) {
  const marker = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0];
  text = marker + JSON.stringify({say:"I’ll run the OpenCode audit."});
}
console.log(JSON.stringify({type:"text",part:{text}}));
`;

const copilotFixture = String.raw`#!/usr/bin/env node
const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("fixture"); process.exit(); }
const { appendFileSync } = require("node:fs");
const flag = name => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : null; };
const prompt = args[args.length - 1];
const task = process.env.ACE_TASK_ID || null;
const voice = prompt.includes("[ACE voice chat]");
appendFileSync(__dirname + "/turns", JSON.stringify({provider:"copilot",task,voice,effort:flag("--reasoning-effort"),prompt})+"\n");
console.log("Copilot ready.");
`;

const geminiFixture = String.raw`#!/usr/bin/env node
const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("fixture"); process.exit(); }
const { appendFileSync } = require("node:fs");
const prompt = args[args.length - 1];
const task = process.env.ACE_TASK_ID || null;
const voice = prompt.includes("[ACE voice chat]");
appendFileSync(__dirname + "/turns", JSON.stringify({provider:"gemini_cli",task,voice,args:args.slice(0,-1),prompt})+"\n");
console.log(JSON.stringify({type:"message",role:"assistant",content:"Gemini ready."}));
`;

const customFixture = String.raw`#!/usr/bin/env node
const args = process.argv.slice(2);
const { appendFileSync } = require("node:fs");
const flag = name => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : null; };
const tag = flag("--tag");
const effort = flag("--budget");
const prompt = flag("--prompt");
const task = process.env.ACE_TASK_ID || null;
const voice = prompt.includes("[ACE voice chat]");
appendFileSync(__dirname + "/turns", JSON.stringify({provider:"custom",launcher:tag,task,voice,effort,prompt})+"\n");
if (task) {
  console.log("Custom worker done.");
} else if (prompt.endsWith("Run the audit")) {
  const marker = prompt.match(/\[\[ACE_DELEGATE_[a-f0-9]+\]\]/)[0];
  console.log(marker + JSON.stringify({say:"I’ll audit with the custom launcher."}));
} else {
  console.log("Custom ready.");
}
`;

async function api(path, body) {
  const res = await fetch(origin + "/api/" + path, {method:body ? "POST" : "GET",
    headers:{"Content-Type":"application/json"}, body:JSON.stringify(body)});
  if (!res.ok) throw Error(path + " " + await res.text());
  return res.json();
}
const turns = () => readFileSync(dir + "/turns","utf8").trim().split("\n").map(JSON.parse);
const phase = name => page.waitForSelector('#voiceModeBar[data-phase="' + name + '"]');
const say = text => page.evaluate(text => {
  window.submitted = performance.now();
  window.__aceNativeResult(text, window.mic, 0);
}, text);
const finishAudio = () => page.evaluate(() => window.__aceNativeSpeechDone());
const heard = n => page.waitForFunction(n => window.spoken.length >= n, n);
const capture = async name => {
  if (process.env.ACE_SHOTS && !bench && !peer) await page.screenshot({path:process.env.ACE_SHOTS+"/"+name+".png"});
};
async function muteTargets() {
  const viewport = page.viewportSize();
  const targets = {};
  for (const width of [320,360,768,1280,viewport.width]) {
    await page.setViewportSize({...viewport,width});
    assert.ok(await page.locator("#voiceModeBar").evaluate(bar => {
      const visible = [...bar.querySelectorAll("button")].filter(b => b.offsetWidth);
      const r = bar.getBoundingClientRect();
      return visible.every(b => {
        const box = b.getBoundingClientRect();
        return box.left >= r.left && box.right <= r.right && box.bottom <= r.bottom;
      });
    }), "voice controls overflow at "+width);
    targets[width] = {
      bar: await page.locator("#voiceModeMute").boundingBox(),
      composer: await page.locator("#voiceToggleBtn").boundingBox(),
    };
    const {width: w, height: h} = targets[width].bar;
    assert.ok(w >= 44 && h >= 44, "small Mute touch target at "+width);
  }
  return targets;
}
async function openChat(id) {
  await page.evaluate(cid => window.__aceOpenChat(cid), id);
  await page.waitForFunction(cid => localStorage.getItem("ace.active") === cid, id);
  await page.waitForSelector("#voiceModeBtn:enabled");
}
async function waitChatIdle(id, minMessages) {
  for (let i = 0; i < 120; i++) {
    const info = await api("chats/" + id);
    const msgs = await api("chats/" + id + "/messages");
    if (!info.active_message && info.active_subagents === 0 && msgs.length >= minMessages &&
        msgs.every(m => m.role !== "assistant" || m.status === "completed")) return {info, msgs};
    await pause(50);
  }
  throw Error("Timed out waiting for chat " + id);
}

async function run() {
  mkdirSync(dir + "/home");
  mkdirSync(dir + "/.codex");
  writeFileSync(dir + "/.codex/models_cache.json", JSON.stringify({models:[
    {slug:"fixture", visibility:"list", supported_reasoning_levels:[{effort:"low"},{effort:"xhigh"}]},
    {slug:"high-only", visibility:"list", supported_reasoning_levels:[{effort:"medium"},{effort:"high"},{effort:"xhigh"}]},
  ]}));
  writeFileSync(dir + "/codex", codexFixture, {mode:0o700});
  writeFileSync(dir + "/claude", claudeFixture, {mode:0o700});
  writeFileSync(dir + "/agy", agyFixture, {mode:0o700});
  writeFileSync(dir + "/opencode", opencodeFixture, {mode:0o700});
  writeFileSync(dir + "/copilot", copilotFixture, {mode:0o700});
  writeFileSync(dir + "/gemini", geminiFixture, {mode:0o700});
  writeFileSync(dir + "/custom-agent", customFixture, {mode:0o700});
  writeFileSync(dir + "/home/providers.json", JSON.stringify({
    custom_low: {
      provider: "custom", label: "Custom Low",
      command: [dir + "/custom-agent", "--tag", "custom_low"],
      effort_flag: "--budget", efforts: ["low", "deep"], prompt_flag: "--prompt",
    },
    custom_nolow: {
      provider: "custom", label: "Custom Deep Only",
      command: [dir + "/custom-agent", "--tag", "custom_nolow"],
      effort_flag: "--budget", efforts: ["deep"], prompt_flag: "--prompt",
    },
  }));
  daemon = spawn(process.env.ACE_TEST_BIN || "./target/debug/ace",
    ["daemon", "--host", "127.0.0.1", "--port", port, "--workspace", dir, "--no-qr"], {
      env:{...process.env, HOME:dir, CODEX_HOME:dir+"/.codex", ACE_HOME:dir+"/home", PATH:dir+":"+process.env.PATH,
        ACE_NO_DESKTOP_NOTIFY:"1", ACE_NO_VOICE_DISCOVERY:"1"}, stdio:"ignore"});
  for (let i=0; i<100; i++) {
    assert.equal(daemon.exitCode, null);
    if (await api("health").catch(() => false)) break;
    await pause(50);
  }
  const workspace = (await api("workspaces")).items.find(w => w.path === dir);
  chat = await api("chats", {...target, workspace_id:workspace.id, completion_check:false});
  browser = await chromium.launch({executablePath:process.env.CHROMIUM || "/usr/bin/chromium", args:["--no-sandbox"]});
  page = await browser.newPage({viewport:{width:384,height:812},hasTouch:true,colorScheme:"dark",serviceWorkers:"block"});
  page.setDefaultTimeout(6000);
  page.on("pageerror", e => errors.push(e.message));
  if (peer) page.on("request", r => { if (r.url().includes("/api/chats")) errors.push("HTTP "+r.url()); });
  await page.addInitScript(({id,peer}) => {
    localStorage.setItem("ace.active",id);
    if (peer) localStorage.setItem("ace.transport","peer");
    window.spoken = [];
    window.starts = 0;
    window.AceNative = {
      startListening(){throw Error("untagged recognition");},
      startListeningSession(id,draft) {
        window.mic = id;
        window.starts++;
        window.draftMode = draft;
        window.started = performance.now();
      },
      stopListening(){window.stopped = window.mic;},
      cancelListening(){window.cancelled = window.mic;},
      speak(text){window.spoken.push({text, ms:Math.round(performance.now()-window.submitted)});},
      stopSpeaking(){}, haptic(){}, notifyCompletion(){},
    };
  }, {id:chat.id,peer});
  await page.goto(origin);
  await page.waitForSelector("#voiceModeBtn:enabled");
  await page.fill("#draft","My private draft");
  await page.click("#voiceModeBtn");
  await phase("listening");
  await say("Can you hear me?");
  await heard(1);
  const first = await page.evaluate(() => window.spoken[0]);
  console.log("First speech",first);
  if (bench) return;
  assert.equal(first.text,"Yes.");
  assert.equal(await page.isVisible("#stop"),true);
  assert.equal(turns()[0].effort,"low");
  await finishAudio();
  await heard(2);
  assert.equal(await page.evaluate(() => window.spoken[1].text),"I can hear you.");
  await finishAudio();
  await phase("listening");
  await capture("listening");
  const listeningTargets = await muteTargets();
  // Mute an in-progress phrase, then inject a stale result before and after unmute.
  const stale = await page.evaluate(() => { window.__aceNativePartial("ignore",window.mic); return window.mic; });
  assert.equal(await page.innerText("#voiceModeTranscript"), "Speak now — sends automatically");
  await page.click("#voiceModeMute");
  assert.equal(await page.evaluate(() => window.cancelled),stale);
  await phase("standby");
  await page.evaluate(id => window.__aceNativeResult("stale",id,0),stale);
  await page.evaluate(() => document.getElementById("prismStage").click());
  await page.waitForTimeout(420);
  assert.equal(await page.getAttribute("#voiceModeMute","aria-pressed"),"true");
  assert.equal(await page.evaluate(() => window.mic),stale);
  await capture("muted");
  assert.deepEqual(await muteTargets(), listeningTargets, "Unmute moved the microphone targets");
  await page.click("#voiceModeMute");
  await phase("listening");
  await page.evaluate(id => window.__aceNativeResult("stale",id,0),stale);
  await say("Investigate the slow tests");
  await heard(3);
  const plan = await page.evaluate(() => window.spoken[2]);
  console.log("Spoken plan",plan);
  assert.equal(plan.text,"I’ll time the slow tests and trace the bottleneck.");
  await phase("speaking");
  assert.deepEqual(await muteTargets(), listeningTargets, "playback controls moved a microphone target");
  if (!peer) {
    // Aim where Mute was while listening, before Pause and Interrupt appeared.
    const {x,y,width,height} = listeningTargets[page.viewportSize().width].bar;
    await page.touchscreen.tap(x + width/2, y + height/2);
    assert.equal(await page.getAttribute("#voiceModeMute","aria-pressed"),"true");
    assert.equal(await page.getAttribute("#voiceModeBar","data-phase"),"speaking");
    assert.deepEqual(await muteTargets(), listeningTargets, "Stop moved a microphone target");
  }
  await capture("plan");
  const count = await page.evaluate(() => window.starts);
  await finishAudio();
  if (!peer) {
    await phase("standby");
    await pause(450);
    assert.equal(await page.evaluate(() => window.starts),count);
    assert.equal(await page.getAttribute("#voiceModeMute","aria-pressed"),"true");
    await page.click("#voiceToggleBtn");
  }
  await phase("listening");
  assert.equal(await page.evaluate(() => window.starts),count+1);
  assert.equal((await api("chats/"+chat.id)).active_subagents,1);
  await say("Is that still running?");
  await heard(4);
  assert.equal(await page.evaluate(() => window.spoken[3].text),"It’s still running.");
  await finishAudio();
  await phase("listening");
  assert.equal((await api("chats/"+chat.id)).active_subagents,1);
  assert.equal(await page.inputValue("#draft"),"My private draft");
  assert.deepEqual(turns().map(t => [t.voice,t.effort,t.sandbox]),[
    [true,"low","workspace-write"],[true,"low","workspace-write"],
    [false,"xhigh","workspace-write"],[true,"low","workspace-write"],
  ]);
  assert.ok(turns().every(t => t.prompt.includes("[ACE dictation]") && t.prompt.includes("[ACE approvals]")));
  assert.ok(turns()[2].task && turns()[2].prompt.endsWith("Investigate the slow tests"));
  assert.ok(!turns()[2].prompt.includes(plan.text));
  // A standalone farewell closes only Voice Mode, even with a worker still running.
  for (const phrase of ["Goodbye.", "Bye!", "OK, thanks, bye-bye!", "See you later, ACE.", "Please end voice mode."]) {
    const id = await page.evaluate(() => window.mic);
    await say(phrase);
    assert.equal(await page.getAttribute("#voiceModeBar","data-phase"),"off",phrase);
    assert.equal(await page.getAttribute("#voiceModeBtn","aria-pressed"),"false");
    assert.equal(await page.getAttribute("#voiceToggleBtn","aria-label"),"Dictate message");
    await page.click("#voiceModeBtn");
    await phase("listening");
    await page.evaluate(id => window.__aceNativeResult("Goodbye",id,0),id);
    assert.equal(await page.getAttribute("#voiceModeBar","data-phase"),"listening");
  }
  assert.equal(await page.inputValue("#draft"),"My private draft");
  assert.equal((await api("chats/"+chat.id)).active_subagents,1);
  assert.equal(turns().length,4);
  writeFileSync(dir+"/release","");
  await page.waitForSelector("#stop",{state:"hidden"});
  const path = "chats/"+chat.id;
  const history = await api(path+"/messages");
  assert.equal(history.length,6);
  assert.ok(history.filter(m => m.role === "user").every(m => m.dictated));
  assert.equal(history.filter(m => m.task_id && m.role === "assistant").length,1);
  assert.equal((await api(path)).effort,"xhigh");
  assert.equal(await page.evaluate(() => window.spoken.length),4);
  await page.click("#voiceModeClose");
  await page.click("#voiceToggleBtn");
  assert.ok(await page.evaluate(() => window.draftMode));
  await page.evaluate(() => window.__aceNativePartial("ordering",window.mic));
  assert.equal(await page.inputValue("#draft"),"My private draft");
  await page.click("#voiceToggleBtn");
  assert.equal(await page.innerText("#dictationStatus"),"Transcribing…");
  await page.click("#send");
  await page.evaluate(() => window.__aceNativeResult("Goodbye.",window.stopped,0));
  await page.getByText("Ordinary reply.",{exact:true}).waitFor();
  assert.ok(turns()[4].prompt.endsWith("My private draft Goodbye."));
  assert.equal(turns()[4].voice,false);
  assert.equal(turns()[4].effort,"xhigh");
  if (!peer) {
    // Stall the configured synthesizer at the browser boundary.
    let attempts = 0;
    await page.route("**/api/voice/speak", async route => {
      attempts++;
      await pause(2600);
      await route.fulfill({json:{audio_wav_base64:null}}).catch(() => {});
    });
    const config = await api("voice/config");
    const change = await fetch(origin+"/api/voice/config", {method:"PUT",headers:{"Content-Type":"application/json"},
      body:JSON.stringify({...config,tts_endpoint:origin+"/no-engine"})});
    assert.ok(change.ok);
    await page.click("#voiceModeBtn");
    await phase("listening");
    await say("Test speech fallback");
    await heard(5);
    const fallback = await page.evaluate(() => window.spoken[4]);
    assert.equal(attempts,1);
    assert.equal(fallback.text,"Ordinary reply.");
    assert.ok(fallback.ms < 2100, "waited for the stalled speech service");
    console.log("Device speech fallback",fallback);
    await finishAudio();
    await page.click("#voiceModeClose");
    await page.unroute("**/api/voice/speak");
    const restore = await fetch(origin+"/api/voice/config", {method:"PUT",headers:{"Content-Type":"application/json"},
      body:JSON.stringify({...config,tts_endpoint:null})});
    assert.ok(restore.ok);
  }
  assert.equal((await api(path+"/messages")).length,peer ? 8 : 10);

  // Provider-agnostic voice effort step-down & clean fallbacks via real browser/transport.
  const runProviderVoice = async (spec, utterance, expectedSpeech, expectsDelegation) => {
    const created = await api("chats", {...spec, workspace_id:workspace.id, completion_check:false});
    await openChat(created.id);
    const beforeSpoken = await page.evaluate(() => window.spoken.length);
    const beforeTurns = turns().length;
    await page.click("#voiceModeBtn");
    await phase("listening");
    await say(utterance);
    await heard(beforeSpoken + 1);
    const said = await page.evaluate(i => window.spoken[i].text, beforeSpoken);
    assert.equal(said, expectedSpeech, "unexpected speech for " + JSON.stringify(spec));
    await finishAudio();
    const {info} = await waitChatIdle(created.id, 2);
    await page.click("#voiceModeClose");
    const newTurns = turns().slice(beforeTurns);
    if (expectsDelegation) assert.equal(newTurns.length, 2, "expected voice + worker turns for " + JSON.stringify(spec));
    else assert.equal(newTurns.length, 1, "expected single voice turn for " + JSON.stringify(spec));
    return {info, newTurns};
  };

  // A mention of a farewell in a longer request still goes to the agent verbatim.
  const question = "How do you say goodbye in Spanish?";
  const mention = await runProviderVoice(target, question, "Ordinary reply.", false);
  assert.ok(mention.newTurns[0].prompt.endsWith(question));

  // 1. Claude Code: voice pass uses --effort low, delegated worker keeps --effort xhigh.
  const claudeRun = await runProviderVoice(
    {provider:"claude_code", model:"opus", mode:"dontAsk", effort:"xhigh"},
    "Run the audit", "I’ll audit the module now.", true,
  );
  assert.equal(claudeRun.newTurns[0].effort, "low");
  assert.equal(claudeRun.newTurns[0].voice, true);
  assert.equal(claudeRun.newTurns[1].effort, "xhigh");
  assert.equal(claudeRun.newTurns[1].voice, false);
  assert.ok(claudeRun.newTurns[1].task);
  assert.equal(claudeRun.info.effort, "xhigh");

  // 2. Antigravity ACP: suffixed gemini-4-neon-xhigh runs voice at thought_level=low and worker at xhigh.
  const agyRun = await runProviderVoice(
    {provider:"antigravity", model:"gemini-4-neon-xhigh", mode:"full-access"},
    "Run the audit", "I’ll audit with Antigravity.", true,
  );
  assert.deepEqual(
    agyRun.newTurns.map(t => [t.voice, t.model, t.effort]),
    [[true, "gemini-4-neon", "low"], [false, "gemini-4-neon", "xhigh"]],
  );
  assert.equal(agyRun.info.model, "gemini-4-neon-xhigh");
  assert.equal(agyRun.info.effort ?? null, null);

  // 3. Antigravity ACP fallback: model without thought_level succeeds cleanly.
  const agyFallback = await runProviderVoice(
    {provider:"antigravity", model:"gemini-pro-orchestrator", mode:"full-access"},
    "Quick check", "Antigravity ready.", false,
  );
  assert.deepEqual(
    [agyFallback.newTurns[0].voice, agyFallback.newTurns[0].model, agyFallback.newTurns[0].effort],
    [true, "gemini-pro-orchestrator", null],
  );

  // 4. Codex fallback: model without "low" in models_cache.json keeps "xhigh".
  const codexNoLow = await runProviderVoice(
    {provider:"codex", model:"high-only", mode:"dontAsk", effort:"xhigh"},
    "Quick check", "Codex ready.", false,
  );
  assert.equal(codexNoLow.newTurns[0].effort, "xhigh");
  assert.equal(codexNoLow.info.effort, "xhigh");

  // 5. OpenCode: provider/model#high steps down to #low for voice and stays #high for worker.
  const ocRun = await runProviderVoice(
    {provider:"open_code", model:"vendor/model", mode:"build", effort:"high"},
    "Run the audit", "I’ll run the OpenCode audit.", true,
  );
  assert.deepEqual(
    ocRun.newTurns.map(t => [t.voice, t.modelArg]),
    [[true, "vendor/model#low"], [false, "vendor/model#high"]],
  );
  assert.equal(ocRun.info.model, "vendor/model");
  assert.equal(ocRun.info.effort, "high");

  // 6. Copilot: high steps down to --reasoning-effort low, stored chat keeps high.
  const copilotRun = await runProviderVoice(
    {provider:"copilot", mode:"ask", effort:"high"},
    "Quick check", "Copilot ready.", false,
  );
  assert.equal(copilotRun.newTurns[0].effort, "low");
  assert.equal(copilotRun.info.effort, "high");

  // 7. Gemini CLI: no effort choices -> voice turn runs cleanly with no effort flag.
  const geminiRun = await runProviderVoice(
    {provider:"gemini_cli", mode:"default"},
    "Quick check", "Gemini ready.", false,
  );
  assert.ok(!geminiRun.newTurns[0].args.some(a => /effort|reason|think/i.test(a)));

  // 8. Custom launchers: declaring "low" steps down to low + preserves deep for worker; omitting "low" keeps deep.
  const customLow = await runProviderVoice(
    {provider:"custom", launcher:"custom_low", effort:"deep"},
    "Run the audit", "I’ll audit with the custom launcher.", true,
  );
  assert.deepEqual(
    customLow.newTurns.map(t => [t.voice, t.launcher, t.effort]),
    [[true, "custom_low", "low"], [false, "custom_low", "deep"]],
  );
  assert.equal(customLow.info.effort, "deep");

  const customNoLow = await runProviderVoice(
    {provider:"custom", launcher:"custom_nolow", effort:"deep"},
    "Quick check", "Custom ready.", false,
  );
  assert.equal(customNoLow.newTurns[0].effort, "deep");
  assert.equal(customNoLow.info.effort, "deep");

  // Switch back to the original chat for browser SpeechRecognition + track cleanup check.
  await openChat(chat.id);
  await page.evaluate(() => {
    delete window.AceNative;
    localStorage.setItem("ace.sttEngine", "system");
    window.SpeechRecognition = class {
      start(){window.rec=this;}
      abort(){window.aborted=true;}
    };
    Object.defineProperty(navigator,"mediaDevices",{configurable:true,value:{
      getUserMedia:() => new Promise(resolve => { window.allowMic=resolve; })
    }});
  });
  await page.click("#voiceModeBtn");
  await page.waitForFunction(() => !!window.rec && !!window.allowMic);
  await page.click("#voiceModeMute");
  await page.evaluate(() => {
    window.rec.onresult({results:[Object.assign([{transcript:"late browser result"}],{isFinal:true})]});
    window.rec.onend();
    const ctx = window.ctx = new AudioContext();
    const stream = ctx.createMediaStreamDestination().stream;
    window.track = stream.getAudioTracks()[0];
    window.allowMic(stream);
  });
  await page.waitForFunction(() => window.aborted && window.track.readyState === "ended");
  // A partial farewell can become a longer sentence. Only act on the final turn.
  await page.click("#voiceModeMute");
  await page.evaluate(() => {
    const stream = window.ctx.createMediaStreamDestination().stream;
    window.track = stream.getAudioTracks()[0];
    window.allowMic(stream);
    window.rec.onresult({results:[Object.assign([{transcript:"Goodbye"}],{isFinal:false})]});
  });
  assert.equal(await page.getAttribute("#voiceModeBar","data-phase"),"listening");
  await page.evaluate(() => {
    window.rec.onresult({results:[Object.assign([{transcript:"Goodbye for now."}],{isFinal:true})]});
    window.rec.onend();
  });
  await page.waitForFunction(() => window.track.readyState === "ended");
  assert.equal(await page.getAttribute("#voiceModeBar","data-phase"),"off");
  await page.evaluate(() => window.ctx.close());
  assert.equal((await api(path+"/messages")).length,peer ? 8 : 10);
  assert.deepEqual(errors,[]);
  console.log("PASS", peer?"WebRTC":"HTTP", "multi-provider voice effort, ACP fallback, spoken plan, live follow-up, mute, spoken exit, stale events, draft and dictation");
}

run().catch(async e => {
  console.error(e,errors);
  if (page) console.error(await page.evaluate(() => [document.querySelector("#voiceModeBar")?.innerText,
    document.querySelector("#notice")?.innerText,window.spoken,document.querySelector("#messages")?.innerText?.slice(-600)]).catch(() => null));
  process.exitCode=1;
}).finally(async () => {
  await browser?.close();
  if (daemon?.exitCode === null) {daemon.kill(); await once(daemon,"exit");}
  rmSync(dir,{recursive:true,force:true});
});
