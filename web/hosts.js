import { sharedWeb, deviceLabel } from "./web-link.js";
// Each browser dashboard has its own shortcuts. Only bundled app pages get the
// native directory. Never send one computer the list of other paired computers.
import { icon } from "./icons.js";

const $ = (id) => document.getElementById(id);
const native = window.AceHosts;
const setup = window.AceNative?.switchHost ? () => window.AceNative.switchHost() : null;
const key = "ace.hosts.v1";
let selected, openSettings;

function address(value) {
  const raw = value.trim();
  if (!raw || /[\s\\]/.test(raw) || /^(?!https?:)[a-z][\w+.-]*:\/\//i.test(raw)) throw Error();
  const url = new URL(/^https?:\/\//i.test(raw) ? raw : "http://" + raw);
  if (url.username || url.password || !url.hostname || url.pathname !== "/" || url.search ||
      (url.hash && !/^#pair=[a-f0-9]{48}$/.test(url.hash))) throw Error();
  return url;
}

function bookmarks() {
  const entries = new Map();
  try {
    for (const [id, name] of JSON.parse(localStorage.getItem(key) || "[]")) {
      if (typeof name === "string" && address(id).origin === id) entries.set(id, name.slice(0, 64));
    }
  } catch {}
  return entries;
}

function list() {
  if (sharedWeb) return [{ id: location.origin, address: deviceLabel(), current: true, direct: true }];
  if (native) return JSON.parse(native.list());
  const entries = setup ? new Map() : bookmarks();
  const current = window.AceDirect?.host() || location.origin;
  if (!entries.has(current)) entries.set(current, "");
  return Array.from(entries, ([id, name]) => ({
    id, name, address: id, current: id === current, direct: !!window.AceDirect,
  }));
}

function label(host) {
  return host.name || host.address.replace(/^https?:\/\//, "");
}

function page(title) {
  $("hostMenu").hidden = true;
  $("hostPage").hidden = false;
  $("hostTitle").textContent = title;
  $("hostError").textContent = "";
  $("hostConfirm").hidden = true;
  $("hostEditor").hidden = true;
  $("hostSettings").hidden = true;
  $("panelBody").scrollTop = 0;
}

export function showHostMenu() {
  $("hostPage").hidden = true;
  $("hostMenu").hidden = false;
  $("hostAddress").value = "";
  $("hostName").value = "";
  $("hostList").replaceChildren();
  $("switchHost").hidden = !setup || !!native;
  $("hostHint").textContent = sharedWeb ? "Tap your paired computer for connection settings." : setup
    ? "Tap the current host for settings. Switching computers leaves work running on the previous host."
    : "Tap the current host for settings. Shortcuts are saved in this browser for this dashboard and open in a new tab.";
  const hosts = list().sort((a, b) => Number(b.current) - Number(a.current) || label(a).localeCompare(label(b)));
  for (const host of hosts) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "glass-card host-entry";
    if (host.current) button.setAttribute("aria-current", "true");
    button.innerHTML = icon("host") + '<span><strong class="card-title"></strong><small class="card-sub"></small></span>'
      + (host.current ? '<em>Current</em>' : "") + icon("chevronRight");
    button.querySelector("strong").textContent = label(host);
    button.querySelector("small").textContent = host.name
      ? (host.direct ? "Direct · " : "") + host.address
      : host.direct ? "Direct connection" : "Web connection";
    button.onclick = () => host.current ? openCurrentHost() : edit(host);
    $("hostList").append(button);
  }
  $("panelBody").scrollTop = 0;
}

export function openCurrentHost() {
  const host = list().find((entry) => entry.current);
  if (!host) return;
  page(label(host));
  $("hostSettings").hidden = false;
  $("activeHostAddress").textContent = host.address;
  $("hostRename").hidden = sharedWeb || (!!setup && !native) || !!host.pending;
  $("hostRename").onclick = () => edit(host);
  $("backToHosts").focus({ preventScroll: true });
  openSettings();
}

function edit(host) {
  selected = host;
  page(host ? (host.current ? "Rename host" : label(host)) : "Add host");
  $("hostEditor").hidden = false;
  $("hostName").value = host?.name || "";
  $("hostAddress").value = "";
  $("hostAddress").disabled = $("hostAddressField").hidden = !!host;
  $("hostAddressText").textContent = host?.address || "";
  $("hostOpen").hidden = $("hostRemove").hidden = !host || host.current;
  $("hostOpen").textContent = native ? "Switch host" : "Open host ↗";
  $("hostOpen").classList.toggle("primary", !!host && !host.current);
  $("hostSave").classList.toggle("primary", !host || host.current);
  $("hostSave").textContent = "Save";
  if (!host || host.current) $("hostName").focus();
  else $("hostOpen").focus({ preventScroll: true });
}

function write(id, name) {
  try {
    if (native) {
      if (!(name == null ? native.remove(id) : native.rename(id, name))) throw Error();
    } else {
      const entries = bookmarks();
      if (name == null) entries.delete(id);
      else entries.set(id, name);
      localStorage.setItem(key, JSON.stringify([...entries]));
    }
    showHostMenu();
    return true;
  } catch {
    $("hostError").textContent = "Couldn’t update saved hosts. Check device storage and try again.";
    return false;
  }
}

export function configureHosts(loadSettings) {
  openSettings = loadSettings;
  $("backToHosts").onclick = () => {
    showHostMenu();
    $("hostList").querySelector("button")?.focus({ preventScroll: true });
  };
  $("addHost").onclick = setup || (() => edit(null));
  $("hostAddress").oninput = () => {
    $("hostSave").textContent = $("hostAddress").value.includes("#pair=") ? "Save and open ↗" : "Save";
  };
  $("hostEditor").onsubmit = (event) => {
    event.preventDefault();
    const name = $("hostName").value.trim();
    if (selected) return write(selected.id, name);
    let url;
    try {
      url = address($("hostAddress").value);
    } catch {
      $("hostError").textContent = "Enter an HTTP or HTTPS host address or its private pairing link.";
      return;
    }
    if (list().some((entry) => entry.id === url.origin)) {
      $("hostError").textContent = "This host is already listed. Select it from Hosts.";
      return;
    }
    if (write(url.origin, name) && url.hash) window.open(url.href, "_blank", "noopener,noreferrer");
  };
  $("hostOpen").onclick = () => {
    if (native) native.open(selected.id);
    else window.open(selected.id, "_blank", "noopener,noreferrer");
  };
  $("hostRemove").onclick = () => {
    $("hostConfirm").hidden = false;
    $("hostKeep").focus();
  };
  $("hostKeep").onclick = () => {
    $("hostConfirm").hidden = true;
    $("hostRemove").focus();
  };
  $("hostRemoveConfirm").onclick = () => write(selected.id, null);
  window.addEventListener("storage", (event) => {
    if (event.key === key && !$("hostMenu").hidden) showHostMenu();
  });
}
