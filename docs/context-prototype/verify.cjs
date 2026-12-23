// Run with Playwright on NODE_PATH. Only a fresh browser profile and the local HTML file are used.
const assert = require("node:assert/strict");
const { chromium } = require("playwright");
const { pathToFileURL } = require("node:url");
const { join } = require("node:path");
const url = pathToFileURL(process.argv[2] || join(__dirname,"index.html")).href;

async function check(browser, width, height, test, options = {}) {
  const page = await browser.newPage({viewport: {width,height}, offline:true, ...options});
  const errors = [];
  page.setDefaultTimeout(3500);
  page.on("pageerror",e=>errors.push(e.message));
  page.on("console",m=>{ if (m.type()==="error") errors.push(m.text()); });
  page.on("request",r=>{ if (r.url()!==url) errors.push(r.url()); });
  const click = async (...actions)=>{
    for (const key of actions) await page.locator(`[data-action="${key}"]:visible:not([inert] *)`).first().click();
  };
  const submit = async (value)=>{
    if (value) await page.locator("#modal textarea").fill(value);
    await page.locator("#modal .primary").click();
  };
  const contains = async (selector, text) => {
    assert.ok((await page.innerText(selector)).includes(text),`${selector} should contain ${text}`);
  };
  const fits = async ()=>{
    // The incoming panel temporarily extends one viewport beyond the app.
    await page.locator("#panel").evaluate(async panel=>{
      const slide = panel.getAnimations().find(a=>a.animationName==="slideIn");
      if (slide) await slide.finished;
    });
    const overflow = await page.evaluate(()=>[...document.querySelectorAll("#stage,#toolbar,#app,.pane,.head,.scroll,#tabs,#composer,.stats,#taskHeading,#taskDock,#steering,dialog")]
      .filter(el => el.clientWidth && el.scrollWidth > el.clientWidth+1)
      .map(el=>[el.id||el.className,el.scrollWidth,el.clientWidth]));
    assert.deepEqual(overflow,[]);
  };
  try {
    await page.goto(url);
    await fits();
    await test({page,click,submit,contains,fits});
    assert.deepEqual(errors,[]);
    console.log(`Passed ${test.name} at ${width} × ${height}`);
  } finally {
    if (errors.length) console.error(errors);
    await page.close();
  }
}

async function layouts({page,click,submit,contains,fits}) {
  assert.ok(await page.isHidden("#panel"));
  const header = page.locator("#chatHead button");
  assert.deepEqual(await header.evaluateAll(buttons=>buttons.map(b=>b.dataset.action)),["overview","tasks"]);
  assert.equal(await page.innerText("#tasksButton"),"");
  assert.ok(await page.isVisible("#tasksButton.attention"));
  await page.fill("#draft","Keep my draft.");
  await click("tasks");
  assert.ok(await page.isHidden("#tabs"));
  await contains("#panelHead","Tasks");
  await contains("#content","Prevent duplicates on reconnect");
  assert.match(await page.locator("#content .entry").first().innerText(), /Check sending on both Fold screens/);
  await click("task:connection");
  await contains("h1","Prevent duplicates on reconnect");
  await contains(".activity","Keep the original ID");
  await page.fill("#instruction","Check after a lost receipt <b>too</b>.");
  await click("mode:outer","taskList","task:recovery");
  assert.equal(await page.inputValue("#instruction"),"");
  await click("taskList","task:connection");
  assert.equal(await page.inputValue("#instruction"),"Check after a lost receipt <b>too</b>.");
  await page.locator("#steering .primary").click();
  await contains(".activity","<b>too</b>");
  assert.equal(await page.locator(".activity b b, .activity p b").count(),0);
  await click("pause:connection","mode:inner");
  await contains("#taskHeading","Paused");
  assert.equal(await page.inputValue("#draft"),"Keep my draft.");
  await fits();
  await click("resume:connection","finish:connection","mode:desktop");
  await contains("#content","12 retry scenarios passed");
  await click("continue:connection");
  await submit("Check a second retry");
  await contains("#content","Previous results");
  await click("finish:connection");
  await page.reload();
  assert.equal(await page.inputValue("#draft"),"Keep my draft.");
  await click("tasks","task:connection");
  await contains("#content","Check a second retry");
  await page.locator("#content details:not(.shared) summary").click();
  await contains("#content","12 retry scenarios passed");
  await click("taskList","task:verify","include:verify");
  assert.ok(await page.isHidden("#tasksButton.attention"));
  await contains(".latest","Comparing the Fold with desktop");
  await click("finish:verify","taskList","task:recovery","finish:recovery","panel","tasks");
  await contains("#content","Completed");
  assert.equal(await page.locator("#content .entry").count(),5);
  assert.equal(await page.locator("#content section").count(),1);
  await click("new");
  await submit("Check the offline window");
  await contains("h1","Check the offline window");
  await click("taskList");
  await page.selectOption("#workFilter","open");
  assert.equal(await page.locator("#content .entry").count(),1);
  await page.keyboard.press("Alt+4");
  await contains("#content","Task started");
  await page.selectOption("#historyFilter","Decision");
  await contains("#content","Question answered");
  await page.locator(".timeline button").first().click();
  await click("task:verify");
  await contains("h1","Check sending on both Fold screens");
  await page.keyboard.press("Escape");
  await contains("h1","Question answered");
  await click("settings","reset");
  await submit();
  assert.equal(await page.inputValue("#draft"),"");
  await click("tasks");
  await contains("#content","Should I check the desktop");
}

async function handoffs({page,click,submit,contains,fits}) {
  await click("tasks","task:recovery","consult:recovery");
  await contains(".activity","How should the message look");
  await contains(".activity","Keep it grey");
  await contains("#taskHeading","In progress");
  await contains("#taskDock","ACE replied");
  assert.doesNotMatch(await page.innerText("#thread"),/Keep it grey/);
  await page.locator(".shared summary").click();
  await click("memory:pending","edit:pending");
  await submit("Leave the message grey until the receipt comes back.");
  await click("back","consult:recovery");
  await contains(".activity","until the receipt comes back");
  await page.keyboard.press("Alt+4");
  await contains(".timeline","ACE answered the agent");
  await click("tasks","task:verify","defer:verify");
  await contains("#taskHeading","Paused");
  await click("resume:verify");
  await contains("#taskHeading","Needs your input");
  await click("foldOnly:verify","consult:verify");
  await contains(".activity","Keep this check on the Fold only");
  await contains(".latest","outer and inner screens");
  await click("overview","tab:2","memory:receipt","retire:receipt");
  await click("tasks","task:connection","consult:connection");
  await contains("#taskHeading","Needs your input");
  await contains(".activity","I can’t confirm that");
  await contains(".latest","Can the host save a message");
  await page.fill("#instruction","Yes, compare with the host log.");
  await page.keyboard.press("Enter");
  await contains("#taskHeading","In progress");
  await contains(".activity","I can continue now");
  await click("consult:connection");
  await contains(".activity .update:last-child","compare with the host log");
  await click("taskList");
  await contains("#content","compare with the host log");
  await page.fill("#draft","What’s everyone doing?");
  await page.keyboard.press("Enter");
  await contains("#thread","compare with the host log");
  await fits();
}

async function understanding({page,click,submit,contains,fits}) {
  await click("overview","tab:2","memory:review","edit:review");
  await submit("Only request review for substantial changes.");
  await contains("#content","Previously inferred");
  await contains("#content","Confirmed");
  await click("retire:review","restore:review","tab:2","memory:pending","edit:pending");
  await submit("Keep the pending state visible while offline.");
  await click("tab:3");
  await page.selectOption("#historyFilter","Decision");
  await page.locator(".timeline button").first().click();
  await click("memory:pending");
  await contains("#content","Keep the pending state visible while offline.");
  await click("tab:2","memory:receipt","message:3");
  assert.ok(await page.locator("#msg3.highlight").count());
  await page.fill("#draft","Remember that I like concise updates.");
  await page.keyboard.press("Enter");
  await contains("h1","concise updates");
  await page.getByRole("button",{name:"Forget",exact:true}).click();
  await submit();
  assert.doesNotMatch(await page.innerText("#content"),/concise updates/);
  await click("tab:2","remember");
  await submit("Only make changes to the Fold.");
  await contains("#content","Only make changes to the Fold.");
  await click("tab:0","task:verify","defer:verify");
  await contains("#taskHeading","Paused");
  await click("suggest","ask:2");
  assert.equal(await page.inputValue("#workFilter"),"open");
  await click("dictate","insert:1","mode:outer","panel");
  assert.equal(await page.inputValue("#draft"),"What’s waiting for me?");
  await click("mode:desktop","overview");
  await page.locator("#resize").focus();
  const width = (await page.locator("#panel").boundingBox()).width;
  await page.keyboard.press("ArrowLeft");
  assert.ok((await page.locator("#panel").boundingBox()).width>width);
  await click("settings");
  await page.uncheck('[name="keepOpen"]');
  await page.uncheck('[name="times"]');
  await submit();
  assert.ok(await page.locator(".byline time").first().isHidden());
  await click("context:1");
  assert.ok(await page.isHidden("#panel"));
  assert.equal(await page.inputValue("#draft"),"");
  await click("overview","tab:2");
  assert.doesNotMatch(await page.innerText("#content"),/Second-agent review/);
  await page.fill("#search","Delivery");
  await click("context:0");
  assert.equal(await page.inputValue("#draft"),"What’s waiting for me?");
  await fits();
}

// Dispatch real touch sequences through Chromium, including vertical scroll.
async function swipe(page,x,y,dx,dy=0) {
  const client = await page.context().newCDPSession(page);
  try {
    for (let i=0;i<=6;i++) {
      await client.send("Input.dispatchTouchEvent",{
        type:i===0?"touchStart":"touchMove",
        touchPoints:[{x:x+dx*i/6, y:y+dy*i/6}]
      });
    }
    await client.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});
  } finally { await client.detach(); }
}

async function fold({page,click,contains,fits}) {
  assert.ok(await page.isHidden("#panel"));
  await swipe(page,340,370,2,-105);
  await swipe(page,160,370,-120);
  assert.ok(await page.isHidden("#panel"));
  await swipe(page,343,370,-165);
  await page.waitForSelector("#workFilter");
  await page.reload();
  await page.waitForSelector("#draft");
  assert.equal(page.url(),url);
  assert.ok(await page.isHidden("#panel"));
  const original = await page.evaluate(()=>history.length);
  for (let i=0; i<3; i++) {
    await click("tasks","panel");
    await page.waitForFunction(()=>!history.state);
  }
  assert.ok(await page.evaluate(()=>history.length)<=original+1);
  for (let i=0; i<4; i++) {
    await page.fill("#draft","What's everyone doing?");
    await page.keyboard.press("Enter");
  }
  await page.fill("#draft","Unsent");
  await page.locator("#conversation").evaluate(el=>el.scrollTop=573);
  const reading = () => page.locator("#conversation").evaluate(el=>{
    const article = [...el.querySelectorAll("article")].find(a=>a.offsetTop+a.offsetHeight>el.scrollTop);
    return [article.id, article.offsetTop-el.scrollTop];
  });
  const before = await reading();
  await swipe(page,340,350,-160);
  await click("task:connection");
  await fits();
  await page.goBack();
  await page.waitForSelector("#workFilter");
  await click("task:connection");
  await page.fill("#instruction","A separate task draft");
  await page.setViewportSize({width:824,height:892});
  await page.waitForSelector('[data-mode="inner"]');
  await contains("h1","Prevent duplicates on reconnect");
  assert.equal(await page.inputValue("#instruction"),"A separate task draft");
  assert.equal(await page.inputValue("#draft"),"Unsent");
  await fits();
  await page.setViewportSize({width:360,height:800});
  await page.waitForSelector('[data-mode="outer"]');
  await contains("h1","Prevent duplicates on reconnect");
  assert.equal(await page.inputValue("#instruction"),"A separate task draft");
  await swipe(page,70,362,170);
  await page.waitForSelector("#workFilter");
  await swipe(page,81,413,140);
  await page.waitForSelector("#panel",{state:"hidden"});
  assert.equal(await page.inputValue("#draft"),"Unsent");
  assert.deepEqual(await reading(),before);
  await click("rail","settings");
  await contains("#modal","All chats");
  await click("dismiss","context:2","tasks");
  await contains("#content","Completed");
  assert.equal(await page.locator("#content .entry").count(),1);
  await page.goBack();
  await page.waitForSelector("#panel",{state:"hidden"});
  await fits();
}

async function compact({page,click,fits}) {
  await click("tasks","task:verify");
  await fits();
  await click("foldOnly:verify","taskList","task:recovery","consult:recovery");
  await fits();
  await click("panel","overview");
  for (const tab of [0,2,3]) {
    await click("tab:"+tab);
    await fits();
  }
  await click("tab:2","memory:review","edit:review");
  await fits();
  await click("dismiss","panel");
  await fits();
  for (const mode of ["inner","desktop","outer"]) {
    await click("mode:"+mode);
    await fits();
  }
}

async function switching({page,click,contains,fits}) {
  await swipe(page,785,435,-170);
  await click("task:recovery");
  await page.fill("#instruction","Keep this separate");
  await page.fill("#draft","What’s waiting for me?");
  await page.keyboard.press("Enter");
  await contains("h1","Show pending messages immediately");
  await contains("#thread","Should I check the desktop app as well?");
  await click("rail","context:1");
  assert.equal(await page.locator("#content .entry").count(),1);
  await click("task:review");
  assert.doesNotMatch(await page.innerText("#panel"),/Keep this separate|Fold offline/);
  await click("rail","context:0","task:recovery");
  assert.equal(await page.inputValue("#instruction"),"Keep this separate");
  await page.reload();
  await click("tasks","task:recovery");
  assert.equal(await page.inputValue("#instruction"),"Keep this separate");
  for (let i=0; i<6; i++) {
    await page.fill("#instruction","Retry once with a delay of "+i+" seconds.");
    await page.keyboard.press("Enter");
  }
  await click("taskList","task:recovery");
  await contains(".latest","5 seconds");
  const heading = await page.locator("h1").boundingBox();
  assert.ok(await page.locator("#content").evaluate(el=>el.scrollTop>0 && el.scrollHeight-el.scrollTop-el.clientHeight<2));
  await page.locator("#content").evaluate(el=>el.scrollTop=0);
  assert.deepEqual(await page.locator("h1").boundingBox(),heading);
  await fits();
}

async function sessionOnly({page,click,contains,fits}) {
  await page.addInitScript(()=>{
    Object.defineProperty(window,"localStorage",{get(){throw new Error("Disabled");}});
  });
  await page.reload();
  await contains("#storage","Session only");
  await click("tasks","task:connection","finish:connection");
  await contains("#content","12 retry scenarios passed");
  await fits();
  await page.reload();
  await click("tasks");
  await contains("#content","Retrying with the original message ID");
}
(async()=>{
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || "/usr/bin/chromium"});
  try {
    await check(browser,1440,930,layouts);
    await check(browser,824,892,handoffs,{hasTouch:true,isMobile:true});
    await check(browser,1280,800,understanding);
    await check(browser,375,812,fold,{hasTouch:true,isMobile:true});
    await check(browser,320,720,compact,{hasTouch:true,isMobile:true});
    await check(browser,824,760,switching,{hasTouch:true,isMobile:true});
    await check(browser,720,810,sessionOnly);
  } finally { await browser.close(); }
})().catch(e=>{console.error(e); process.exitCode=1;});
