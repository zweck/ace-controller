// Imported before the rest of the UI. The dedicated HTTPS server marks its
// own document. Neither a query parameter nor a saved preference can opt in.
export const sharedWeb = document.querySelector('meta[name="ace-web-link"]')?.content === "1";
const $ = (id) => document.getElementById(id);
const bytes = (s) => new TextEncoder().encode(s);
const hex = (value) => Array.from(new Uint8Array(value), (b) => b.toString(16).padStart(2, "0")).join("");
function decode(s) {
  if (typeof s !== "string" || s.length % 2 || !/^[a-f0-9]+$/.test(s)) throw Error("Invalid connection details.");
  return Uint8Array.from(s.match(/../g), (x) => parseInt(x, 16));
}
const random = () => hex(crypto.getRandomValues(new Uint8Array(16)));
const importKey = (s) => crypto.subtle.importKey("raw", decode(s), "HKDF", false, ["deriveKey"]);
let db, credential;
const disabled = "Enable secure browser storage to pair with your computer.";

function openStore() {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open("ace-web-device-v1", 1);
    req.onupgradeneeded = () => req.result.createObjectStore("pairings");
    req.onsuccess = () => resolve(req.result);
    req.onerror = req.onblocked = () => reject(Error(disabled));
  });
}

function deviceStore(update) {
  return new Promise((resolve, reject) => {
    const tx = update ? db.transaction("pairings", "readwrite", { durability: "strict" }) :
      db.transaction("pairings", "readonly");
    const store = tx.objectStore("pairings");
    const req = store.get("current");
    req.onsuccess = () => {
      try { update?.(store, req.result); } catch { tx.abort(); }
    };
    tx.oncomplete = () => resolve(req.result);
    tx.onabort = () => reject(Error(disabled));
  });
}

function parse(raw) {
  const url = new URL(raw);
  const match = /^#ace-v1=([a-f0-9]{64})\.([a-f0-9]{32})\.([a-f0-9]{64})$/.exec(url.hash);
  if (!match || url.origin !== location.origin || url.pathname !== "/" || url.username || url.password || url.search) {
    throw Error("Invalid pairing link.");
  }
  const [, room, id, key] = match;
  return { room, id, key };
}

const android = navigator.userAgentData?.platform === "Android" || /Android/i.test(navigator.userAgent);

// Only recognised transport failures can enter draft mode. Invalid answers,
// lost credentials and an explicit denial still follow the pairing flow.
export function offlineError(message, { udp = false } = {}) {
  return Object.assign(Error(message), { offline: true, udp });
}

export function networkHelp(issue) {
  if (!issue.udp || !android) return "";
  return "Check Local network access for this site. Under Settings → Apps → your browser → Permissions, look for Nearby devices. It applies to the whole browser.";
}

function confirmPairing(raw, saved) {
  return new Promise((resolve) => {
    const dialog = $("pairDialog");
    $("androidHint").hidden = !android;
    let scanned;
    try {
      if (raw) scanned = parse(raw);
    } catch {
      $("pairIssue").textContent = "Use a fresh link from your computer for " + location.host + ".";
    }
    $("pairInput").required = !scanned;
    $("pairInput").closest(".field").hidden = !!scanned;
    $("pairInput").type = "password";
    $("pairHelp").textContent = (scanned
      ? "Only pair if you just scanned a code from your own ACE dashboard. This device can read files and run commands."
      : "On your computer, open Set up phone → ACE Web. Scan the QR code or paste the private link here.") +
      (saved ? " Pairing replaces the saved connection, signs out other tabs and clears its drafts and pending sends." : "");
    $("anotherHost").hidden = !saved;
    $("anotherHost").textContent = "Keep current pairing";
    const finish = result => {
      dialog.close();
      $("pasteInvite").onsubmit = $("anotherHost").onclick = null;
      resolve(result);
    };
    $("anotherHost").onclick = () => finish(saved);
    dialog.oncancel = (e) => e.preventDefault();
    $("pasteInvite").onsubmit = async (e) => {
      e.preventDefault();
      const input = $("pairInput").value.trim();
      $("pairInput").value = "";
      try {
        const { room, id, key } = scanned || parse(input);
        const secret = await importKey(key);
        finish({ room, id, kind: "invite", secret, scope: random() });
      } catch {
        $("pairIssue").textContent = "Paste a fresh HTTPS link for " + location.host + ".";
      }
    };
    dialog.showModal();
  });
}

// IndexedDB is authoritative. The marker contains only the random namespace,
// so even a tab waking before a storage event cannot write back an old draft.
const marker = "ace.web.current";
const prefix = (id) => "ace.web." + id + ".";
const sameDevice = (a, b) => a?.scope === b?.scope && a?.id === b?.id && a?.room === b?.room;
let changes, stopped = false, previous, shutdown;

function clearScope(id) {
  if (!id) return;
  for (const key of Object.keys(localStorage)) {
    if (key.startsWith(prefix(id))) localStorage.removeItem(key);
  }
}

// Also retire orphaned namespaces and answer text from earlier builds.
// Run in a serialized store transaction so a newly paired tab is never swept.
function reconcile(_store, saved) {
  if (saved) localStorage.setItem(marker, saved.scope);
  else localStorage.removeItem(marker);
  for (const key of Object.keys(localStorage)) {
    const match = /^ace\.web\.([a-f0-9]{32})\.(.+)$/.exec(key);
    if (!match) continue;
    if (match[1] !== saved?.scope) localStorage.removeItem(key);
    else if (match[2].startsWith("ace.genui.answered.")) localStorage.setItem(key, "Answer submitted.");
  }
}

function exitSession(reason) {
  if (stopped) return;
  stopped = true;
  shutdown?.();
  changes?.close();
  try {
    if (reason !== "storage" && credential?.kind === "device") clearScope(credential.scope);
  } catch {
    reason = "storage";
  }
  credential = previous = undefined;
  document.body.hidden = true;
  // A stale tab must never quietly switch to a different computer.
  location.replace(reason ? "/?signed-out=" + reason : "/");
}

function signedOut(reason) {
  const dialog = $("peerDialog");
  dialog.querySelector("h2").textContent = "Pairing ended";
  $("peerError").textContent = reason === "revoked" ? "This device was revoked on the computer." :
    reason === "storage" ? "Couldn’t verify saved access. Clear this site’s data before sharing this device." :
    "This browser’s pairing changed in another tab.";
  dialog.querySelector(".card-sub").textContent = "Reopen ACE to check the current pairing.";
  $("retryPeer").hidden = true;
  $("useStandard").textContent = reason === "revoked" ? "Pair again" : "Reopen ACE";
  $("useStandard").onclick = () => location.replace("/");
  dialog.oncancel = e => e.preventDefault();
  dialog.showModal();
  return new Promise(() => {}); // Stop here, before loading private UI state.
}

if (sharedWeb) {
  const raw = location.hash ? location.href : "";
  const reason = new URL(location.href).searchParams.get("signed-out");
  history.replaceState(null, "", "/");
  window.addEventListener("hashchange", () => { if (location.hash) location.reload(); });
  if (reason && !raw) await signedOut(reason);
  try {
    if (!isSecureContext || location.protocol !== "https:" || !crypto.subtle || self !== top) throw Error(disabled);
    db = await openStore();
    const saved = await deviceStore(reconcile);
    credential = raw || !saved ? await confirmPairing(raw, saved) : saved;
    if (credential.kind === "invite" && saved) {
      previous = { room: saved.room, id: saved.id, scope: saved.scope };
    }
  } catch {
    $("pairHelp").textContent = disabled;
    $("pairInput").closest(".field").hidden = $("pasteInvite").querySelector(".primary").hidden = true;
    $("pairDialog").oncancel = (e) => e.preventDefault();
    $("pairDialog").showModal();
    throw Error(disabled);
  }
}

export const enrolling = () => credential?.kind === "invite";
export const deviceLabel = () => "ACE Web · " + (credential?.id.slice(0, 6) || "unpaired");
export const scope = sharedWeb ? prefix(credential.scope) : "";
export const currentPairing = () => !sharedWeb ||
  (!stopped && !enrolling() && localStorage.getItem(marker) === credential.scope);

export const storage = sharedWeb ? {
  getItem: (key) => currentPairing() ? localStorage.getItem(scope + key) : null,
  setItem: (key, value) => { if (currentPairing()) localStorage.setItem(scope + key, value); },
  removeItem: (key) => { if (currentPairing()) localStorage.removeItem(scope + key); },
} : localStorage;

export async function checkPairing() {
  if (stopped) return false;
  if (enrolling()) return true;
  const expected = credential;
  try {
    const saved = await deviceStore();
    if (sameDevice(expected, saved) && currentPairing()) return true;
  } catch {
    if (!stopped) exitSession("storage");
    return false;
  }
  exitSession("changed");
  return false;
}

export function watchPairing(close) {
  shutdown = close;
  if (typeof BroadcastChannel === "function") {
    changes = new BroadcastChannel("ace-web-pairing");
    changes.onmessage = checkPairing;
  }
  window.addEventListener("storage", (e) => {
    if (e.key === marker || e.key === null) checkPairing();
  });
  window.addEventListener("pageshow", checkPairing);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) checkPairing(); });
}

export async function enrolled(packet, signal) {
  if (!enrolling() || !/^[a-f0-9]{32}$/.test(packet.id) || !/^[a-f0-9]{64}$/.test(packet.key)) {
    throw Error("Unexpected pairing response.");
  }
  const next = { room: credential.room, id: packet.id, kind: "device",
    secret: await importKey(packet.key), scope: credential.scope };
  try {
    // Compare and swap in one strict transaction. An old scan cannot overwrite
    // a pairing that another tab replaced or forgot while this dialog was open.
    await deviceStore((store, saved) => {
      if (signal.aborted || stopped || !sameDevice(previous, saved)) return store.transaction.abort();
      store.put(next, "current");
    });
    const saved = await deviceStore(reconcile);
    if (!sameDevice(next, saved) || !(saved.secret instanceof CryptoKey) || saved.secret.extractable) {
      throw Error(disabled);
    }
    credential = saved;
    previous = undefined;
    changes?.postMessage("changed");
  } catch {
    throw Object.assign(Error("Couldn’t save this pairing. Check browser storage and use a new code."), { denied: true });
  }
}

export async function forget(revoked = false) {
  if (stopped) return;
  if (enrolling()) return exitSession();
  const expected = credential;
  try {
    await deviceStore((store, saved) => {
      if (sameDevice(expected, saved)) store.delete("current");
    });
    await deviceStore(reconcile);
    changes?.postMessage("changed");
  } catch {
    return exitSession("storage");
  }
  exitSession(revoked ? "revoked" : "");
}

async function signal(packet, abort) {
  try {
    const response = await fetch("/signal", {
      method: "POST", credentials: "omit", cache: "no-store", redirect: "error",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ room: credential.room, packet }), signal: abort,
    });
    if (response.status === 503) throw offlineError("Check that ACE is running on your computer.");
    if (response.status === 408 || response.status === 429 || response.status >= 500)
      throw offlineError("The connection service is busy or unavailable.");
    if (!response.ok) throw Error("Couldn’t verify the connection. Check your pairing link.");
    return await response.json();
  } catch (error) {
    if (!(error instanceof TypeError) || abort.aborted) throw error;
    throw offlineError("ACE can’t reach the connection service. Check your network connection.");
  }
}

export async function negotiate(client, abort) {
  const { room, id, kind, secret } = credential;
  const { epoch, stun_port: port } = await signal(undefined, abort);
  if (!/^[0-9a-f]{32}$/.test(epoch)) throw Error("Invalid connection challenge.");
  if (kind === "device" && port != null) {
    if (!Number.isInteger(port) || port < 1 || port > 65535) throw Error("Invalid STUN port.");
    client.setConfiguration({ iceServers: [{ urls: "stun:" + location.hostname + ":" + port }] });
  }
  const offer = await client.createOffer();
  await client.setLocalDescription(offer);
  if (kind === "device" && port && client.iceGatheringState !== "complete") {
    await new Promise((resolve) => {
      const finish = () => {
        clearTimeout(timer);
        client.removeEventListener("icegatheringstatechange", check);
        resolve();
      };
      const check = () => { if (client.iceGatheringState === "complete") finish(); };
      const timer = setTimeout(finish, 2000);
      client.addEventListener("icegatheringstatechange", check);
    });
  }
  const request = random();
  const key = (role) => crypto.subtle.deriveKey({
    name: "HKDF", hash: "SHA-256", salt: bytes(epoch),
    info: bytes(["ace-link/v1", location.origin, room, kind, id, request, role].join("|")),
  }, secret, { name: "AES-GCM", length: 256 }, false, [role === "offer" ? "encrypt" : "decrypt"]);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const payload = bytes(JSON.stringify(kind === "device" && port ? client.localDescription : offer));
  const encrypted = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, await key("offer"), payload);
  const { answer } = await signal({ kind, id, request, body: hex(iv) + hex(encrypted) }, abort);
  if (typeof answer !== "string" || answer.length < 56 || answer.length > 49152) throw Error("Invalid answer.");
  const wire = decode(answer);
  const clear = await crypto.subtle.decrypt({ name: "AES-GCM", iv: wire.slice(0, 12) },
    await key("answer"), wire.slice(12));
  const sdp = JSON.parse(new TextDecoder().decode(clear));
  if (sdp.denied) throw Object.assign(Error(kind === "invite"
    ? "This code expired or was used. Create a fresh code on your computer."
    : "This device was revoked. Pair again from your computer."), { denied: true, revoked: kind === "device" });
  // A verified answer can report a recoverable host problem. Preserve the
  // invitation or stored pairing and show only messages defined here.
  if (sdp.connection_issue) {
    const messages = {
      no_lan: "Your computer has no active private IPv4 network. Connect it to your local network and retry.",
      lan_unavailable: "The selected local address is unavailable. Check the computer and phone addresses under ACE Web, then retry.",
      udp_busy: "The computer’s selected UDP ports are busy. Close other ACE sessions or wait a moment, then retry.",
      udp_unavailable: "ACE couldn’t open a UDP socket. Check the computer’s network and UDP settings, then retry.",
      at_capacity: "The computer has too many open connections. Close an unused ACE session and retry.",
    };
    const code = sdp.connection_issue;
    if (typeof code !== "string" || !Object.hasOwn(messages, code)) throw Error("Unknown connection problem.");
    throw offlineError(messages[code]);
  }
  if (sdp.type !== "answer" || !/^a=fingerprint:sha-256 /mi.test(sdp.sdp)) throw Error("Invalid host fingerprint.");
  await client.setRemoteDescription(sdp);
}
