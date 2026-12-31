#!/usr/bin/env node
// Private ACP v1 fixture for the browser, paired Android transport and CLI suites.
const fs = require("node:fs");
const assert = require("node:assert/strict");
const args = process.argv.slice(2);
if (args[0] === "--version") { console.log("fixture"); process.exit(); }
if (args[0] === "models") {
  for (const id of ["gemini-4-neon-high", "gemini-4-neon-xhigh", "gemini-4-neon-medium", "gemini-4-neon-low",
    "gemini-4-carbon-low", "gemini-4-carbon-medium", "gemini-pro-orchestrator"]) console.log(id + "\tFixture");
  process.exit();
}
assert(["acp", "acp --sandbox"].includes(args.join(" ")));
const sessionId = "session-" + process.pid;
const emit = msg => console.log(JSON.stringify({ jsonrpc:"2.0", ...msg }));
const reply = (id, result) => emit({id, result});
const update = (sessionUpdate, fields, session = sessionId) =>
  emit({method:"session/update", params:{sessionId:session, update:{sessionUpdate, ...fields}}});
const text = result => update("agent_message_chunk", {content:{type:"text",text:result}});
const options = [
  {kind:"allow_always", optionId:"never", name:"Always allow"},
  {kind:"allow_once", optionId:"once-" + process.pid, name:"Allow once"},
  {kind:"reject_once", optionId:"no", name:"Deny"},
];
const configOptions = Object.entries({
  model:["gemini-4-carbon","gemini-4-neon"], thought_level:["low","medium","high"], mode:["default","plan","accept-edits","auto"]
}).map(([id, values]) => ({id, currentValue:values[0], options:values.map(value => ({value}))}));
const [model, effort, mode] = configOptions;
let turn, expected;
const done = value => {
  if (value) text(value);
  reply(turn, {stopReason:"end_turn"});
};
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {jsonrpc, id, method, params, result} = JSON.parse(line);
  assert.equal(jsonrpc, "2.0");
  if (method === "initialize") {
    assert.deepEqual(params.clientCapabilities,{});
    return reply(id, {protocolVersion:1});
  }
  if (method === "session/new") {
    assert.equal(params.cwd, process.cwd());
    assert.deepEqual(params.mcpServers, []);
    return reply(id, {sessionId,configOptions});
  }
  if (method === "session/set_config_option") {
    assert.equal(params.sessionId, sessionId);
    const option = configOptions.find(c => c.id === params.configId);
    assert(option.options.some(o => o.value === params.value));
    option.currentValue = params.value;
    if (option === model) effort.options.push({value:"xhigh"});
    return reply(id, {configOptions});
  }
  if (!method) {
    assert.equal(id,"approval");
    assert.deepEqual(result.outcome,{outcome:"selected",optionId:expected});
    update("tool_call_update", {toolCallId:"t", status:expected === "no" ? "failed" : "completed", rawOutput:"private-result"});
    return done(expected === "no" ? "I skipped it." : "Continued in the same ACP session.");
  }
  assert.equal(method,"session/prompt");
  assert.equal(params.sessionId, sessionId);
  assert.equal(turn, undefined, "a permission must not replay the prompt");
  turn = id;
  const prompt = params.prompt[0].text;
  if (prompt.includes("Measure the dashboard")) {
    assert.equal(mode.currentValue, "default");
    const check = prompt.includes("ACE completion check:");
    if (prompt.includes("Summarize the measurement")) {
      if (check) return done("Verified summary");
      assert(prompt.includes("Measured 42 on " + process.env.ACE_TASK_ID));
      assert(prompt.includes("Measurement verified"));
      return done("Summary of 42");
    }
    if (!check) return done("Measured 42 on " + process.env.ACE_TASK_ID);
    fs.writeFileSync("review.ready", "");
    const gate = setInterval(() => {
      if (!fs.existsSync("review.release")) return;
      clearInterval(gate);
      done("Measurement verified");
    }, 30);
    return;
  }
  update("agent_thought_chunk", {content:{type:"text", text:"private-thought"}});
  update("agent_message_chunk",{content:{type:"text",text:"foreign message"}},"another-session");
  if (prompt.includes("[ACE scheduled run]") && prompt.endsWith("Scheduled check")) {
    assert.equal(model.currentValue,"gemini-4-neon");
    assert.equal(effort.currentValue,"xhigh");
    assert(process.env.ACE_TASK_ID);
    update("tool_call", {toolCallId:"t",kind:"execute",name:"run_command",status:"in_progress",rawInput:{CommandLine:"private"}});
    const until = Date.now()+15000;
    assert.equal(mode.currentValue, prompt.endsWith("Fresh run\nScheduled check") ? "plan" : "default");
    const gate = prompt.endsWith("Fresh run\nScheduled check") ? "/fresh-next" : "/schedule-next";
    while(!fs.existsSync(__dirname+gate) && Date.now()<until)
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,30);
    update("tool_call_update", {toolCallId:"t",
      content:[{type:"content",content:{type:"text",text:"Scheduled build succeeded."}}]});
    update("tool_call_update", {toolCallId:"t",status:"completed",rawOutput:"private-result"});
    text("Scheduled ");
    return done("Neon answer");
  }
  if (prompt.includes("ITERATION: #1") && prompt.includes("GOAL: Successful edit")) {
    assert.equal(mode.currentValue,"default");
    return done("Finished editing");
  }
  if (prompt.includes("message:\nChoose report layout")) {
    assert(prompt.includes("[ACE Assumed Intent"));
    const fence = String.fromCharCode(96).repeat(3);
    return done("Which layout?\n" + fence + "ace-ui\n" + JSON.stringify({
      kind:"decision", title:"Layout", options:[{name:"Compact", recommended:true},{name:"Detailed"}]
    }) + "\n" + fence);
  }
  if (prompt.includes("Current user message:\nAssumed intent (auto-proceeded")) {
    assert(prompt.includes("go with Compact"));
    return done("Compact report delivered");
  }
  const sample = prompt.match(/(?:GOAL: |message:\n|run\] .*\n|^)(Mode probe [a-z-]+)/m)?.[1];
  if (sample) {
    assert.deepEqual(args, ["acp"]);
    const kind = sample.slice("Mode probe ".length);
    if (kind === "native") {
      assert.equal(mode.currentValue, "auto");
      return done("Native Auto verified");
    }
    assert.equal(mode.currentValue, "default");
    if (kind === "hold") {
      if (prompt.includes("ACE completion check:")) {
        return done("Checked " + model.currentValue + " " + effort.currentValue);
      }
      fs.writeFileSync(__dirname + "/asked-hold", String(process.pid));
      const until = Date.now() + 15000;
      while (!fs.existsSync(__dirname + "/release-hold") && Date.now() < until)
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 30);
    }
    if (kind === "drift") update("current_mode_update", {currentModeId:"plan"});
    const toolCall = {toolCallId:"t", name:"run_command", kind:"execute",
      rawInput:{CommandLine:"echo fixture", BypassSandbox:kind === "escape"}};
    if (kind === "read") Object.assign(toolCall,{kind:"read",name:"read_file",rawInput:{Path:"/example/SampleTool/SKILL.md"}});
    if (kind === "symlink" || kind === "mismatch") {
      const link = __dirname + "/tool-link";
      const real = fs.realpathSync(link);
      update("tool_call", {toolCallId:"t", kind:"read", name:"read_file", status:"pending", rawInput:{Path:link}});
      // The CLI checks the resolved path when requesting permission.
      const path = kind === "symlink" ? real : fs.realpathSync(__dirname + "/other-tool");
      expected = kind === "symlink" ? "once-" + process.pid : "no";
      fs.writeFileSync(__dirname + "/asked-" + kind, String(process.pid));
      return emit({method:"session/request_permission", id:"approval",
        params:{sessionId, toolCall:{toolCallId:"t", locations:[{path}]}, options}});
    }
    if (kind === "duplicate") options.push({kind:"allow_once",optionId:"twice"});
    if (kind === "persistent") options.splice(1,1);
    expected = ["escape","duplicate","persistent"].includes(kind) ? "no" : "once-" + process.pid;
    fs.writeFileSync(__dirname + "/asked-" + kind, String(process.pid));
    return emit({method:"session/request_permission", id:"approval",params:{sessionId, toolCall, options}});
  }
  const bypass = prompt.includes("GOAL: Blocked edit") || prompt.endsWith("Simulate a blocked command");
  if (bypass && !prompt.includes("ITERATION:")) {
    assert(args.includes("--sandbox") && prompt.includes("Never set BypassSandbox"));
    assert(["accept-edits","default"].includes(mode.currentValue));
  }
  if (!bypass) {
    assert.equal(mode.currentValue, "plan");
    assert.equal(model.currentValue, "gemini-4-neon");
    assert.equal(effort.currentValue, "xhigh");
    if (prompt.includes("ITERATION:")) assert(!prompt.includes("[ACE Assumed Intent — loop]"));
    text("Checking access.");
  }
  const tool = bypass ? {name:"run_command", kind:"execute", rawInput:{CommandLine:"private-command",BypassSandbox:true}}
    : {name:"read_file", kind:"read", rawInput:{Path:"/example/SampleTool/<SKILL>.md", Other:"private-argument"}};
  update("tool_call", {toolCallId:"t",status:"pending",...tool});
  expected = bypass || prompt.includes("GOAL: Deny loop") || prompt.includes("Current user message:\nDeny this read") ? "no" : "once-" + process.pid;
  emit({method:"session/request_permission",id:"approval",params:{sessionId,toolCall:{toolCallId:"t",title:"private-title"},options}});
});
