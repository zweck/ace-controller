const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const { setTimeout: pause } = require("node:timers/promises");

// Use a different chat while the phone has a draft open.
module.exports = async (page, host, reconnect) => {
  const target = { provider: "antigravity", model: "gemini-4-neon-xhigh", mode: "plan" };
  const chat = host("chats", { ...target, title: "Read example", completion_check: false,
    assumed_intent: { enabled: true, timeout_minutes: 1 } });
  const path = "chats/" + chat.id;
  const needsInput = page.locator('#spaces .history-row[data-chat-id="' + chat.id + '"][data-status="needs_input"]');
  const send = (text) => host(path + "/messages", { ...target, text, new_task: true, request_id: randomUUID() });
  const rpc = (route, decision) => page.evaluate(async ({route,decision}) => {
    try { return await (await import("/chat.js")).api(route, decision ? {decision} : undefined); }
    catch (e) { return { error: e.message }; }
  }, {route,decision});
  const waitFor = async (test) => {
    for (let i=0;i<80;i++) { if (test()) return; await pause(80); }
    throw Error("Expected ACP state did not arrive " + JSON.stringify(host(path + "/messages")));
  };
  const review = async () => {
    await page.click("#permissionBanner");
    const box = page.locator("#permissionDialog");
    await box.waitFor();
    const content = await box.innerText();
    assert.match(content,/Approval required/);
    assert.match(content,/\/example\/SampleTool\/<SKILL>.md/);
    assert.doesNotMatch(content,/private|foreign|Always allow|Auto-proceed/);
    assert(await box.evaluate(e => e.scrollWidth <= e.clientWidth));
    return box;
  };
  await page.fill("#draft","unsent text");
  const full = { provider:"antigravity", mode:"full-access" };
  const unattended = host("chats", { ...full, title:"Automatic tool check", completion_check:false });
  const route = "chats/" + unattended.id + "/messages";
  host(route, { ...full, text:"Mode probe read", new_task:true, request_id:randomUUID() });
  await waitFor(() => host(route).at(-1)?.status === "completed");
  assert.match(host(route).at(-1).text, /Continued in the same ACP session/);
  assert.equal((await rpc("chats/permissions")).length, 0);
  assert(await page.isHidden("#permissionBanner"));
  console.log("PASS Full access selects a single Allow once without a review banner");
  send("Choose report layout");
  await waitFor(() => JSON.stringify(host(path + "/messages")).includes("Compact report delivered"));
  assert(!host(path).pending_clarification);
  assert.equal((await rpc("chats/permissions")).length,0);
  console.log("PASS routine ACP clarification auto-continues without a tool grant");
  for (let i=0; i<3; i++) {
    const {message_id} = send(i===2 ? "Deny this read" : "Read a file");
    await page.waitForSelector("#permissionBanner");
    await needsInput.waitFor({state:"attached"});
    assert.deepEqual(host("chats/permission-contexts"), [chat.id]);
    const [item] = await rpc("chats/permissions");
    assert.equal(item.message_id,message_id);
    assert.equal(item.chat_id,chat.id);
    assert.equal(item.action,"Read");
    assert.doesNotMatch(JSON.stringify(item), /private|foreign/);
    if (!i) {
      await reconnect();
      await page.waitForSelector("#permissionBanner");
      await needsInput.waitFor({state:"attached"});
      assert.equal((await rpc("chats/permissions"))[0].id,item.id);
      assert((await rpc("chats/permissions/"+item.id,"allow_always")).error);
    }
    const box = await review();
    assert.equal(await box.locator(".permission-hint").count(), i===2 ? 1 : 0);
    if (i===2) {
      assert.match(await box.innerText(), /Allow once.+2 times/);
      if (process.env.ACE_PERMISSION_SHOT) await page.screenshot({path:process.env.ACE_PERMISSION_SHOT, animations:"disabled"});
      await pause(1400);
    }
    assert.equal(host(path).active_message,message_id);
    assert(!host(path).pending_clarification);
    await box.getByRole("button",{name:i===2 ? "Deny" : "Allow once"}).click();
    await box.waitFor({state:"hidden"});
    await waitFor(() => !host(path).active_message);
    await needsInput.waitFor({state:"detached"});
    assert.deepEqual(host("chats/permission-contexts"), []);
    const transcript = host(path + "/messages");
    assert.doesNotMatch(JSON.stringify(transcript), /private|foreign|SampleTool/);
    const response = transcript.at(-1);
    assert.equal(response.status, i===2 ? "failed" : "completed",JSON.stringify(response));
    assert.match(JSON.stringify(response), i===2 ? /I skipped it/ : /Continued in the same ACP session/);
    assert.match((await rpc("chats/permissions/"+item.id,"allow_once")).error,/no longer pending/);
  }
  const {message_id} = send("Stop pending read");
  const box = await review();
  assert.equal(await box.locator(".permission-hint").count(),0);
  const [stopped] = await rpc("chats/permissions");
  host(path + "/stop",{message_id,active_only:true});
  await box.waitFor({state:"hidden"});
  assert.match((await rpc("chats/permissions/"+stopped.id,"allow_once")).error,/no longer pending/);
  const {loop} = host(path + "/loop/start", {name:"ACP test", goal:"Review file"});
  const loopBox = await review();
  assert.match(await loopBox.innerText(),/Loop · Iteration 1 · ACP test/);
  await loopBox.getByRole("button",{name:"Allow once"}).click();
  await waitFor(() => host("loops").find(l => l.id === loop.id)?.status === "completed");
  const denied = host(path + "/loop/start", {name:"Denied loop", goal:"Deny loop"}).loop;
  await (await review()).getByRole("button",{name:"Deny"}).click();
  await waitFor(() => host("loops").find(l => l.id === denied.id)?.status === "paused");
  assert.equal(host("loops").find(l => l.id === denied.id).consecutive_failures,0);
  host("loops/" + denied.id + "/stop", {});
  assert.equal(await page.inputValue("#draft"),"unsent text");
  assert.equal((await rpc("chats/permissions")).length,0);
  // Opening the chat with an active paired permission request must show only #permissionBanner, never #needsInputBanner.
  const prevChatId = await page.evaluate(() => localStorage.getItem("ace.active"));
  await page.click("#historyButton");
  await page.click('#sidebarSwitcher [data-sidebar-tab="chats"]');
  await page.locator('#spaces .history-row[data-chat-id="' + chat.id + '"]').click();
  const {message_id: noDupId} = send("Stop pending read");
  await page.waitForSelector("#permissionBanner:visible");
  assert(await page.isHidden("#needsInputBanner"), "Paired device showed duplicate #needsInputBanner under #permissionBanner");
  host(path + "/stop",{message_id: noDupId, active_only:true});
  await page.waitForSelector("#permissionBanner", {state:"hidden"});
  if (prevChatId && prevChatId !== chat.id) {
    await page.click("#historyButton");
    await page.locator('#spaces .history-row[data-chat-id="' + prevChatId + '"]').click();
  }
  console.log("PASS paired ACP approval, same process, denial, reconnect, Stop, replay protection, Assumed Intent and loop");
};
