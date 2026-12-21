// Launched in the computer namespace by direct.cjs. Never enable mapping
// on a workstation when a developer runs this file by itself.
const { chromium } = require("playwright");
const { readlinkSync } = require("node:fs");
const { execFileSync } = require("node:child_process");
const assert = require("node:assert/strict");

async function check() {
  assert(
    process.env.ACE_ORIGINAL_NET && readlinkSync("/proc/self/ns/net") !== process.env.ACE_ORIGINAL_NET,
  );
  assert.equal(
    execFileSync("ip", ["-4", "-o", "addr", "show", "dev", "eth0"], { encoding: "utf8" })
      .split("inet ")[1]
      .split(" ")[0],
    "10.12.1.2/24",
  );
  const browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
    args: ["--no-sandbox", "--disable-dev-shm-usage"],
  });
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 840 } });
    page.setDefaultTimeout(12000);
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    page.on("dialog", (dialog) => dialog.accept());
    const shot = async (name) => {
      if (process.env.ACE_SETUP_SHOTS)
        await page
          .locator("#internetCard")
          .screenshot({ path: process.env.ACE_SETUP_SHOTS + "/" + name + ".png" });
    };
    const host = "http://127.0.0.1:17898/";
    await page.goto(host + "?setup=phone");
    await page.waitForSelector("#enableInternet");
    await shot("address");
    await page.click("#enableInternet");
    await page.waitForSelector("#firewallKind");
    await page.selectOption("#firewallKind", "ufw");
    const rule = await page.locator("#firewallHelp code").nth(1).textContent();
    assert(
      rule.startsWith("sudo ufw allow") &&
        rule.includes("to 10.12.1.2 port 7443") &&
        !rule.includes("17898"),
    );
    await shot("linux");
    await page.selectOption("#firewallKind", "firewalld");
    await page.fill("#firewallHelp input", "example;echo");
    assert(!(await page.innerText("#firewallHelp")).includes("--add-port"));
    await page.fill("#firewallHelp input", "home");
    assert((await page.innerText("#firewallHelp")).includes("--zone=home --permanent --add-port=7443/tcp"));
    await page.fill("#firewallHelp input", "work");
    assert.equal(await page.locator("#firewallHelp details").count(), 1);
    assert(!(await page.textContent("#firewallHelp")).includes("--zone=home"));
    await page.setViewportSize({ width: 390, height: 840 });
    assert(
      await page.evaluate(
        () =>
          document.querySelector("#internetCard").scrollWidth <=
          document.querySelector("#internetCard").clientWidth,
      ),
    );
    await page.setViewportSize({ width: 1280, height: 840 });
    // Use the same UI with a macOS host report. No firewall rules run.
    let connections = { private: 0, public: 0 };
    const devices = [{ id: "web", label: "Android · ACE" }];
    await page.route("**/api/devices", (route) => route.fulfill({ json: devices }));
    await page.route("**/api/internet", async (route) => {
      if (route.request().method() !== "GET") return route.continue();
      const response = await route.fetch();
      await route.fulfill({
        response,
        json: {
          ...(await response.json()),
          platform: "macos",
          firewall: "unknown",
          application: "/Applications/ACE/ace",
          connections,
        },
      });
    });
    await page.goto(host);
    await page.click("#phoneSetup");
    await page.waitForSelector("#firewallHelp code");
    assert.equal(await page.textContent("#firewallHelp code"), "/Applications/ACE/ace");
    assert.equal(await page.innerText("#pairedSummary"), "View 1 saved pairing");
    assert.equal(await page.innerText("#setupState"), "Address ready");
    assert((await page.innerText("#firewallHelp")).includes("System Settings"));
    assert(await page.locator("#firewallKind").isHidden());
    await shot("mac");
    await page.click('[data-go="pair"].btn.primary');
    await page.locator("#internetInvite").waitFor();
    assert.equal(await page.textContent("#internetEndpoint"), "192.0.0.9:48443");
    await page.click("#internetInvite");
    await page.locator("#internetCard #qrMount svg").waitFor();
    assert((await page.textContent("#pairUrlText")).startsWith("ace://direct?"));
    // A pairing can outlast the connection. Both lists update without reopening settings.
    devices.unshift({ id: "phone", label: "Android · Direct TLS" });
    connections = { private: 1, public: 0 };
    await page.waitForSelector("#testResult");
    assert((await page.innerText("#testResult")).includes("only a private connection"));
    await page.waitForSelector("#deviceList .toggle-line:nth-child(2)");
    assert.equal(await page.innerText("#pairedSummary"), "View 2 saved pairings");
    await shot("test");
    connections = { private: 0, public: 0 };
    await page.goto(host + "?setup=phone");
    await page.waitForSelector("#testResult");
    assert.equal(await page.innerText("#setupState"), "Paired · Disconnected");
    assert.equal(await page.getAttribute("#setupState", "data-live"), "idle");
    assert.match(await page.innerText("#testResult"), /remembers your pairing/);
    assert(await page.isHidden("#mobileTestSteps"));
    await shot("paired");
    await page.click("#pairedSummary");
    assert(await page.locator("#pairedTitle").evaluate((el) => document.activeElement === el));
    await page.route("**/api/pair", (route) => route.fulfill({ status: 400, json: { error: "Local access only" } }));
    await page.click("#invite");
    await page.waitForSelector("#deviceIssue");
    assert.equal(await page.locator("#deviceList .toggle-line").count(), 2);
    const revoke = page.locator("#deviceList button").first();
    await revoke.focus();
    connections = { private: 0, public: 1 };
    await page.waitForFunction(() => document.querySelector("#setupState").dataset.live === "public");
    assert(await revoke.evaluate((el) => document.activeElement === el));
    assert((await page.innerText("#testResult")).includes("public address"));
    assert(await page.isVisible("#mobileTestSteps"));
    await page.click('[data-step="pair"]');
    devices.shift();
    connections = { private: 0, public: 0 };
    await page.waitForFunction(() => document.querySelector("#deviceList").childElementCount === 1);
    assert.equal(await page.innerText("#setupState"), "Address ready");
    assert(await page.isVisible("#internetInvite"));
    await page.click("#disableInternet");
    await page.locator("#enableInternet").waitFor();
    assert(await page.locator("#qrPanel").isHidden());
    assert.deepEqual(errors, []);
    console.log("PASS desktop internet setup, mapping discovery, QR and turn off");
  } finally {
    await browser.close();
  }
}
check().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
