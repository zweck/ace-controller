import { sharedWeb } from "./web-link.js";
import { peerCall } from "./peer.js";
import { openPanel, closePanel, isHostActive } from "./panel.js";
import { openCurrentHost } from "./hosts.js";
import { localDashboard as localHost } from "./pwa.js";

// Only the dedicated Android activity installs this bridge. The UI and device
// credential never need a web origin on the public internet.
export const internet = window.AceDirect;
const $ = (id) => document.getElementById(id);
const calls = new Map();
let online = false,
  sequence = 0,
  transportControls = false;
const focusState = { chat_id: null, terminal_id: null };
let hasFocusState = false;

let pendingRequests = 0;
export const hasPendingRequest = () => pendingRequests > 0;
const abortError = () => Object.assign(Error("Request cancelled"), { name: "AbortError" });

function pushDirectFocus() {
  if (!internet || !online || !transportControls || !hasFocusState) return;
  try {
    internet.send(JSON.stringify({ focus: { ...focusState } }));
  } catch {}
}

export function setDirectTransportControls(supported) {
  transportControls = Boolean(supported);
  if (transportControls) pushDirectFocus();
}

export function setDirectFocus({ chatId, terminalId } = {}) {
  let changed = false;
  if (chatId !== undefined) {
    const next = chatId || null;
    if (focusState.chat_id !== next) {
      focusState.chat_id = next;
      changed = true;
    }
  }
  if (terminalId !== undefined) {
    const next = terminalId || null;
    if (focusState.terminal_id !== next) {
      focusState.terminal_id = next;
      changed = true;
    }
  }
  const first = !hasFocusState;
  hasFocusState = true;
  if (changed || first) pushDirectFocus();
}

export async function request(url, init = {}, timeout = 30000) {
  if (sharedWeb) {
    if (!url.startsWith("/api/")) throw Error("Unsupported web request.");
    const packet = await peerCall(url.slice(5), init.body ? JSON.parse(init.body) : undefined,
      init.method || "GET", { signal: init.signal, timeoutMs: timeout });
    return new Response(packet.status === 204 ? null : JSON.stringify(packet.body), {
      status: packet.status, headers: { "Content-Type": "application/json" },
    });
  }
  if (!internet) {
    pendingRequests++;
    try {
      return await window.fetch(url, init);
    } finally {
      pendingRequests--;
    }
  }
  if (!online || !url.startsWith("/api/")) throw Error("Your computer is offline. Draft saved.");
  const signal = init.signal;
  if (signal?.aborted) throw abortError();
  const id = ++sequence;
  const call = JSON.stringify({
    id,
    path: url.slice(5),
    method: init.method || "GET",
    body: init.body ? JSON.parse(init.body) : undefined,
  });
  const packet = await new Promise((resolve, reject) => {
    let settled = false;
    const finish = (result, error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (signal) signal.removeEventListener("abort", onAbort);
      calls.delete(id);
      if (error) reject(error);
      else resolve(result);
    };
    const onAbort = () => {
      if (transportControls && online) {
        try {
          internet.send(JSON.stringify({ cancel: id }));
        } catch {}
      }
      finish(null, abortError());
    };
    const timer = setTimeout(() => {
      if (transportControls && online && (!init.method || init.method === "GET")) {
        try {
          internet.send(JSON.stringify({ cancel: id }));
        } catch {}
      }
      finish(
        null,
        Error(
          !init.method || init.method === "GET"
            ? "Refresh timed out. Some updates may be delayed."
            : "The host took too long. Check the chat before retrying.",
        ),
      );
    }, timeout);
    if (signal) signal.addEventListener("abort", onAbort, { once: true });
    calls.set(id, finish);
    if (!internet.send(call)) finish(null, Error("The connection is busy. Retry when ready."));
  });
  return new Response(packet.status === 204 ? null : JSON.stringify(packet.body), {
    status: packet.status,
    headers: { "Content-Type": "application/json" },
  });
}

// A network switch can trigger all three events in the same frame. Coalesce
// them and bypass the backoff once, without reloading the current context.
export function onReturn(resume) {
  let pending;
  function wake() {
    clearTimeout(pending);
    if (!document.hidden)
      pending = setTimeout(() => {
        if (!document.hidden) resume();
      }, 100);
  }
  window.addEventListener("ace-resume", wake);
  window.addEventListener("online", wake);
  window.addEventListener("pageshow", (e) => {
    if (e.persisted) wake();
  });
  document.addEventListener("visibilitychange", wake);
}

export function connectInternet(event, open, close) {
  let retry,
    probe,
    dialing = false,
    blocked = false,
    replacing = false,
    delay = 1500;
  const dialog = $("peerDialog");
  $("transportCard").hidden = true;
  $("directCard").hidden = false;
  $("directEndpoint").textContent = internet.host();
  $("useStandard").textContent = "Switch host";
  $("useStandard").onclick = () => window.AceNative.switchHost();
  const dial = () => {
    clearTimeout(retry);
    if (online || dialing || document.hidden) return;
    dialing = true;
    $("connLabel").textContent = "Linking";
    $("retryPeer").disabled = true;
    internet.connect();
  };
  $("retryPeer").onclick = () => {
    blocked = false;
    dial();
  };
  onReturn(() => {
    if (blocked || replacing) return;
    delay = 1500;
    if (!online) return dial();
    // A TCP connection can appear open after sleep even when its route
    // disappeared. Check the authenticated channel itself before replacing it.
    if (probe) return;
    const check = request("/api/metrics", {}, 3000);
    probe = check;
    check
      .catch(() => {
        if (probe !== check || !online) return;
        replacing = true;
        internet.disconnect();
      })
      .finally(() => {
        if (probe === check) probe = null;
      });
  });
  window.__aceDirect = (raw) => {
    if (raw === "ready") {
      clearTimeout(retry);
      delay = 1500;
      dialing = blocked = replacing = false;
      online = true;
      dialog.close();
      const lan = internet.isLocal?.();
      $("connLabel").textContent = lan ? "Private · TLS" : "P2P · TLS";
      $("directEndpoint").textContent = internet.host();
      $("directInfo").textContent = lan
        ? "Connected over a private route. Switch off Wi-Fi and VPN to test with mobile data."
        : "Computer identity verified. Chats and controls travel directly over this encrypted connection.";
      $("connDot").classList.remove("offline");
      transportControls = false;
      open();
    } else if (["denied", "identity", "offline"].includes(raw)) {
      probe = null;
      online = dialing = false;
      blocked = raw !== "offline";
      $("retryPeer").disabled = false;
      $("connLabel").textContent = blocked ? "Offline" : "Reconnecting";
      $("connDot").classList.add("offline");
      for (const finish of calls.values())
        finish(null, Error("Connection lost. Check the chat before retrying."));
      close();
      clearTimeout(retry);
      if (!blocked) {
        dialog.close();
        $("directInfo").textContent =
          "Reconnecting automatically. Your draft is saved. If this continues, check Set up phone on your computer.";
        if (!document.hidden) retry = setTimeout(dial, replacing ? 0 : delay);
        replacing = false;
        delay = Math.min(15000, delay * 2);
        return;
      }
      replacing = false;
      if (raw === "identity") {
        $("peerError").textContent =
          "Computer identity couldn’t be verified. Check your address and get a fresh link from your computer.";
      } else {
        $("peerError").textContent =
          "This pairing expired or was revoked. Create a new internet link on the computer and choose Switch host.";
      }
      $("directInfo").textContent = $("peerError").textContent;
      if (!dialog.open) dialog.showModal();
    } else {
      const packet = JSON.parse(raw);
      if (typeof packet.id === "number" && typeof packet.status === "number")
        calls.get(packet.id)?.(packet);
      else if (online) event(packet);
    }
  };
  dial();
}

// All setup actions use the loopback dashboard. A remote client can never
// issue setup invitations or request firewall changes through this screen.
if (localHost) {
  $("phoneSetup").hidden = false;
  $("phoneSetup").onclick = () => {
    openPanel("host", { trigger: $("phoneSetup"), scrollTop: true });
    openCurrentHost();
  };
  if (["phone", "iphone", "web"].includes(new URLSearchParams(location.search).get("setup"))) {
    window.addEventListener("DOMContentLoaded", () => $("phoneSetup").click(), { once: true });
  }
}

function firewallGuide(config, copyButton) {
  const help = $("firewallHelp");
  const kind = $("firewallKind");
  const mac = config.platform === "macos";
  const linux = config.platform === "linux";
  const port = config.port;
  const iface = /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,14}$/.test(config.interface || "") ? config.interface : "";
  const ipv6 = config.endpoint?.match(/^\[([0-9a-f:]+)\]:\d+$/i)?.[1];
  const local = ipv6 || config.local?.match(/^(\d+\.\d+\.\d+\.\d+):\d+$/)?.[1];
  const line = (target, content, tag = "p") => {
    const node = document.createElement(tag);
    node.textContent = content;
    target.append(node);
    return node;
  };
  const code = (target, value) => {
    const group = line(target, "", "div");
    group.className = "setup-code";
    line(group, value, "code");
    group.append(copyButton(value));
  };
  const removal = (value, target = help) => {
    const box = line(target, "", "details");
    line(box, "Remove this rule later", "summary");
    line(box, "Only remove a rule you added for ACE.");
    code(box, value);
  };
  $("firewallChoice").hidden = !linux;
  $("firewallTitle").textContent = mac
    ? "Allow ACE on this Mac"
    : linux
      ? "Check the Linux firewall"
      : "Check your firewall";
  $("firewallExplanation").textContent = mac
    ? "If macOS asks whether ACE can accept incoming connections, choose Allow. If you previously denied access, follow these steps."
    : "Allow incoming TCP on port " +
      port +
      " for this computer. A router mapping alone can’t confirm that your phone can connect.";
  $("firewallNote").textContent =
    "Keep HTTP port " +
    (location.port || "80") +
    " private. Leave the firewall on. ACE never runs these changes automatically.";
  kind.value = ["ufw", "firewalld"].includes(config.firewall) ? config.firewall : "unknown";
  const render = () => {
    help.replaceChildren();
    if (mac) {
      const list = line(help, "", "ol");
      line(list, "Open System Settings → Network → Firewall → Options.", "li");
      line(list, "Click + and press ⌘⇧G. Paste the path below, select ACE and click Open.", "li");
      line(
        list,
        "Choose Allow incoming connections, then click OK. If your Mac blocks all incoming connections, ask the administrator before changing that policy.",
        "li",
      );
      if (config.application) code(help, config.application);
      line(help, "After turning access off, remove ACE from Firewall Options if you added it here.");
    } else if (linux && kind.value === "ufw") {
      const target =
        (iface ? " in on " + iface : " in") + " proto tcp to " + (local || "any") + " port " + port;
      line(help, "Check whether UFW is active in Terminal. Authenticate locally when prompted.");
      code(help, "sudo ufw status");
      line(
        help,
        "If UFW is active and this port is blocked, check the interface and address before adding the rule.",
      );
      code(help, "sudo ufw allow" + target + " comment 'ACE direct TLS'");
      if (local)
        line(help, "This rule applies to " + local + ". Review it if your computer changes addresses.");
      removal("sudo ufw delete allow" + target);
    } else if (linux && kind.value === "firewalld") {
      line(
        help,
        "Check the active zones in Terminal. Find the one for " +
          (iface || "your trusted network interface") +
          ".",
      );
      code(help, "sudo firewall-cmd --get-active-zones");
      const label = line(help, "Active zone", "label");
      const input = line(label, "", "input");
      input.placeholder = "Enter the zone shown above";
      input.spellcheck = false;
      const commands = line(help, "", "div");
      input.oninput = () => {
        commands.replaceChildren();
        if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,63}$/.test(input.value)) return;
        const base = "sudo firewall-cmd --zone=" + input.value;
        const rules = (verb) =>
          ["", " --permanent"]
            .map((opt) => base + opt + " --" + verb + "-port=" + port + "/tcp")
            .join("\n");
        line(
          commands,
          "Allow this port now and after restart. Confirm the zone before running both commands.",
        );
        code(commands, rules("add"));
        removal(rules("remove"), commands);
      };
    } else {
      line(
        help,
        "If a firewall is active, allow only TCP " +
          port +
          " on " +
          (config.local || "the computer running ACE") +
          ". Ask your administrator if this is a managed device.",
      );
      if (linux)
        line(
          help,
          "On Ubuntu or Debian check sudo ufw status. On Fedora or RHEL check sudo firewall-cmd --state. Select your active firewall above for the commands.",
        );
    }
  };
  kind.onchange = render;
  render();
}

let statusTimer,
  generation = 0;
export async function internetSettings(api, invite, copyButton, renderDevices) {
  if (!localHost) return;
  clearTimeout(statusTimer);
  const id = ++generation;
  const box = $("internetCard");
  box.hidden = false;
  const summary = $("pairedSummary");
  summary.hidden = true;
  summary.onclick = () => {
    $("pairedTitle").focus({ preventScroll: true });
    $("pairedTitle").scrollIntoView({ block: "start" });
  };
  let config,
    step,
    qrDeadline,
    qrConnections,
    guideKey,
    deviceKey,
    directPairing = false,
    pending = false;
  const active = () => id === generation && isHostActive();
  const clearQr = () => {
    if ($("qrPanel").parentElement === $("internetQr")) {
      $("qrPanel").hidden = true;
      $("qrMount").replaceChildren();
      $("pairUrlText").replaceChildren();
    }
    $("internetInvite").textContent = "Create internet link";
    qrDeadline = undefined;
  };
  const error = (msg) => {
    $("internetIssue").hidden = !msg;
    $("internetIssue").textContent = msg || "";
  };
  const stepOrder = ["address", "firewall", "pair", "test"];
  const navigate = (next) => {
    if (next !== "address" && !config?.endpoint) return;
    step = next;
    const stepIndex = stepOrder.indexOf(step);
    for (const button of box.querySelectorAll("[data-step]")) {
      const idx = stepOrder.indexOf(button.dataset.step);
      if (button.dataset.step === step) button.setAttribute("aria-current", "step");
      else button.removeAttribute("aria-current");
      button.dataset.done = String(idx >= 0 && idx < stepIndex);
    }
    for (const panel of box.querySelectorAll("[data-panel]")) {
      const show = panel.dataset.panel === step;
      panel.hidden = !show;
      if (show) {
        panel.classList.remove("step-enter");
        void panel.offsetWidth;
        panel.classList.add("step-enter");
      }
    }
    if (step !== "pair") clearQr();
  };
  for (const button of box.querySelectorAll("[data-step],[data-go]")) {
    button.onclick = () => navigate(button.dataset.step || button.dataset.go);
  }
  $("toFirewall").onclick = () => navigate("firewall");
  $("finishSetup").onclick = () => closePanel({ restoreFocus: false });
  const count = (cfg) => (cfg.connections?.private || 0) + (cfg.connections?.public || 0);
  const render = (next) => {
    const previous = config;
    config = next;
    const { enabled, endpoint, managed, connections } = config;
    const external = connections?.public > 0;
    const live = count(config) > 0;
    const disconnected = directPairing && !live;
    $("internetSetup").hidden = enabled || managed;
    $("setupActive").hidden = !enabled;
    $("toFirewall").hidden = !endpoint;
    $("disableInternet").hidden = !enabled || managed;
    $("internetEndpoint").textContent = endpoint || "";
    $("internetStatus").textContent =
      (config.message ||
        "Use the Android app over Wi-Fi or cellular. ACE starts an encrypted listener on TCP 7443 and asks a compatible router for a temporary port mapping. No VPN or relay is required.") +
      (managed ? " Managed by the daemon launch settings." : "");
    $("localTarget").textContent = config.local ? "Forward to " + config.local : "";
    let state = "Address ready";
    if (external) state = "Public connection active";
    else if (live) state = "Private connection active";
    else if (!enabled) state = "Internet access off";
    else if (!endpoint) state = "Finding an address…";
    else if (disconnected) state = "Paired · Disconnected";
    if ($("setupState").textContent !== state) $("setupState").textContent = state;
    $("setupState").dataset.live = external ? "public" : live ? "private" : "idle";
    $("testTitle").textContent = disconnected
      ? "Open ACE on your phone"
      : external ? "Public connection detected" : "Test from mobile data";
    $("mobileTestSteps").hidden = disconnected;
    const result = external
      ? "ACE sees an authenticated connection from a public address. Confirm that your phone is using cellular data with Wi-Fi and VPN off."
      : live
        ? "ACE sees only a private connection. Your phone is paired. A local or VPN session doesn’t confirm internet access."
        : disconnected
          ? "This computer remembers your pairing. Select it under Settings → Hosts on your phone. This screen updates when ACE reconnects."
          : "Waiting for an encrypted phone connection. This screen updates automatically.";
    if ($("testResult").textContent !== result) $("testResult").textContent = result;
    for (const button of box.querySelectorAll("[data-step]"))
      button.disabled = button.dataset.step !== "address" && !endpoint;
    if (config.enabled) {
      const key = JSON.stringify([
        config.interface,
        config.local,
        config.firewall,
        config.port,
        config.application,
        config.platform,
      ]);
      if (guideKey !== key) {
        firewallGuide(config, copyButton);
        guideKey = key;
      }
    }
    if (!endpoint) navigate("address");
    else if (!step || previous?.endpoint !== endpoint) navigate(live || directPairing ? "test" : "firewall");
    if (qrDeadline && count(config) > qrConnections) navigate("test");
    else if (qrDeadline && Date.now() >= qrDeadline) {
      clearQr();
      error("This link has expired. Create a new one to pair.");
    }
  };
  const schedule = () => {
    clearTimeout(statusTimer);
    if (active()) statusTimer = setTimeout(refresh, config?.enabled ? 2500 : 12000);
  };
  const refresh = async () => {
    if (!active() || pending) return;
    try {
      const [status, devices] = await Promise.allSettled([api("internet"), api("devices")]);
      if (!active() || pending) return;
      const rows = devices.value || [];
      const issue = devices.reason?.message;
      // Keep the focused Revoke button intact across unchanged polls.
      const key = JSON.stringify([rows, issue]);
      if (key !== deviceKey) {
        renderDevices(rows, issue);
        deviceKey = key;
        summary.hidden = !rows.length;
        summary.textContent = "View " + rows.length + (rows.length === 1 ? " saved pairing" : " saved pairings");
        // The label guides setup. Only the listener can report a live phone.
        directPairing = rows.some((row) => row.label === "Android · Direct TLS");
      }
      if (status.status === "rejected") throw status.reason;
      render(status.value);
      if ($("internetIssue").dataset.connection) {
        error("");
        delete $("internetIssue").dataset.connection;
      }
    } catch (e) {
      if (active()) {
        error(e.message);
        $("internetIssue").dataset.connection = "lost";
        $("setupState").textContent = "Host unreachable";
        $("setupState").dataset.live = "idle";
      }
    } finally {
      if (active()) schedule();
    }
  };
  const toggle = async (endpoint) => {
    if (pending) return;
    pending = true;
    clearTimeout(statusTimer);
    $("enableInternet").disabled = $("disableInternet").disabled = true;
    clearQr();
    error("");
    try {
      const next = await api("internet", { endpoint });
      if (active()) render(next);
    } catch (e) {
      if (active()) error(e.message);
    } finally {
      pending = false;
      if (id === generation) $("enableInternet").disabled = $("disableInternet").disabled = false;
      if (active()) schedule();
    }
  };
  $("enableInternet").onclick = () => {
    const host = $("internetHost").value.trim();
    if (
      confirm(
        (host
          ? "Start encrypted access on TCP 7443?"
          : "Start encrypted access on TCP 7443 and request a temporary router mapping?") +
          " Paired devices can run commands on this computer.",
      )
    )
      toggle(host || "auto");
  };
  $("disableInternet").onclick = () => {
    if (
      confirm(
        "Disconnect phones and stop the listener? Remove any manual forwarding and firewall rules you added for ACE.",
      )
    )
      toggle(null);
  };
  $("internetInvite").onclick = async () => {
    error("");
    $("internetInvite").disabled = true;
    try {
      qrConnections = count(config);
      const expires = await invite("internet/pair");
      if (step !== "pair" || !active()) {
        clearQr();
        return;
      }
      qrDeadline = Date.parse(expires);
      $("internetInvite").textContent = "Create another link";
    } catch (e) {
      error(e.message);
    } finally {
      $("internetInvite").disabled = false;
    }
  };
  error("");
  clearQr();
  await refresh();
}
