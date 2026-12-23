// Exercise the first-run and offline entry points extracted from the APK.
// Only a saved host may reopen automatically. No network requests leave this test.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");

module.exports = async function phoneSetup(browser, dir) {
  const page = await browser.newPage({ viewport: { width: 384, height: 822 }, isMobile: true });
  page.setDefaultTimeout(4000);
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/connect.html") {
      const body = readFileSync(dir + "/assets/connect.html", "utf8").replace(
        "file:///android_res/drawable/prism.jpg",
        "/prism.jpg",
      );
      return route.fulfill({ contentType: "text/html", body });
    }
    if (url.pathname === "/prism.jpg")
      return route.fulfill({ path: dir + "/assets/ui" + url.pathname });
    if (url.pathname === "/ui/prism-light.svg")
      return route.fulfill({ path: dir + "/assets" + url.pathname });
    return route.abort();
  });
  await page.addInitScript(() => {
    const options = new URLSearchParams(location.search);
    window.attempts = 0;
    window.opened = [];
    window.AceNative = {
      suggestedHost: () => options.get("suggested") || "",
      getSavedHost: () => (options.has("saved") ? "http://example.test:7070" : ""),
      connectHost: (target) => window.opened.push(target),
    };
    if (options.has("multiple")) {
      const hosts = [
        { id: "first", name: "Office", address: "example.test:7443", direct: true },
        { id: "second", name: "Home", address: "http://example.test:7070", direct: false },
      ];
      window.AceHosts = {
        ...window.AceNative,
        list: () => JSON.stringify(hosts),
        open: (id) => window.opened.push(id),
        rename: (id, name) => { hosts.find((entry) => entry.id === id).name = name; return true; },
        remove: (id) => { hosts.splice(hosts.findIndex((entry) => entry.id === id), 1); return true; },
      };
    }
    window.fetch = async () => {
      window.attempts++;
      if (window.attempts === 1) throw Error("Offline");
      return Response.json({ status: "ok" });
    };
  });
  const url = "https://pair.ace.invalid/connect.html";
  await page.goto(url);
  assert(await page.isVisible("#setup[open] li"));
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  if (process.env.ACE_SETUP_SHOT)
    await page.screenshot({ path: process.env.ACE_SETUP_SHOT, fullPage: true });
  await page.goto(url + "?saved#offline");
  await page.waitForFunction(() => document.getElementById("status").textContent.includes("automatically"));
  await page.evaluate(() => window.dispatchEvent(new Event("ace-resume")));
  await page.waitForFunction(() => window.opened.length === 1);
  assert.deepEqual(await page.evaluate(() => window.opened), ["http://example.test:7070/"]);
  await page.goto(url + "?saved&other#offline");
  await page.fill("#hostUrl", "http://another.test");
  await page.evaluate(() => window.dispatchEvent(new Event("online")));
  assert.equal(await page.evaluate(() => window.attempts), 1);
  assert.deepEqual(await page.evaluate(() => window.opened), []);
  await page.goto(url + "?saved&suggested=ace%3A%2F%2Fdirect%3Ftest#offline");
  await page.evaluate(() => window.dispatchEvent(new Event("ace-resume")));
  assert.deepEqual(await page.evaluate(() => window.opened), []);
  await page.click("button");
  assert.deepEqual(await page.evaluate(() => window.opened), ["ace://direct?test"]);
  await page.goto(url + "?multiple&saved");
  assert.equal(await page.inputValue("#hostUrl"), "");
  assert.equal(await page.locator(".saved-row:visible").count(), 2);
  await page.getByText("Edit", { exact: true }).first().click();
  await page.fill("#savedName", "New office");
  await page.click("#editSaved button");
  await page.getByText("New office").click();
  assert.deepEqual(await page.evaluate(() => window.opened), ["first"]);
  await page.getByText("Edit", { exact: true }).first().click();
  await page.click("#removeSaved");
  await page.click("#removeSaved");
  assert.equal(await page.locator("#computers .saved-row").count(), 1);
  await page.goto(url + "?multiple&saved&retry#offline");
  await page.waitForFunction(() => document.getElementById("status").textContent.includes("automatically"));
  await page.getByText("Office").click();
  await page.evaluate(() => window.dispatchEvent(new Event("ace-resume")));
  assert.deepEqual(await page.evaluate(() => window.opened), ["first"]);
  assert.equal(await page.evaluate(() => window.attempts), 1);
  await page.close();
  console.log("PASS phone onboarding, saved private host recovery and explicit link confirmation");
};
