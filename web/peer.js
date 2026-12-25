import { sharedWeb, negotiate, enrolling, enrolled, currentPairing, offlineError } from "./web-link.js";
// Never reroute in-flight requests on failure. Standalone ACE has no HTTP fallback.
export const direct = sharedWeb || (!window.AceDirect && localStorage.getItem("ace.transport") === "peer");
const pending = new Map();
export const hasPendingPeerCall = () => pending.size > 0;
let handoff, pc,
  connecting,
  authorised = false,
  channel,
  sequence = 0,
  transportControls = false;
const focusState = { chat_id: null, terminal_id: null };
let hasFocusState = false;

const error = () => Error("Direct connection lost. Reconnect to send your draft.");
const abortError = () => Object.assign(Error("Request cancelled"), { name: "AbortError" });

function sendPacket(packet) {
  if (!authorised || !currentPairing() || channel?.readyState !== "open") return false;
  const data = new TextEncoder().encode(JSON.stringify(packet) + "\n");
  for (let at = 0; at < data.length; at += 16384) channel.send(data.subarray(at, at + 16384));
  return true;
}

function pushFocus() {
  if (!transportControls || !hasFocusState || channel?.readyState !== "open") return;
  try {
    sendPacket({ focus: { ...focusState } });
  } catch {}
}

export function setPeerTransportControls(supported) {
  transportControls = Boolean(supported);
  if (transportControls) pushFocus();
}

export function setPeerFocus({ chatId, terminalId } = {}) {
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
  if (changed || first) pushFocus();
}

export function closePeer() {
  handoff = null;
  authorised = false;
  connecting?.abort();
  connecting = null;
  const previous = pc;
  pc = channel = null;
  previous?.close();
  for (const reply of pending.values()) reply.reject(error());
  pending.clear();
}

export function peerCall(path, body, method, options = {}) {
  if (!authorised || !currentPairing() || channel?.readyState !== "open") return Promise.reject(error());
  const signal = options?.signal;
  if (signal?.aborted) return Promise.reject(abortError());
  const timeoutMs = options?.timeoutMs || 30000;
  const id = ++sequence;
  return new Promise((resolve, reject) => {
    let settled = false;
    const cleanup = () => {
      clearTimeout(timeout);
      if (signal) signal.removeEventListener("abort", onAbort);
      pending.delete(id);
    };
    const finishResolve = (value) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(value);
    };
    const finishReject = (reason) => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(reason);
    };
    const onAbort = () => {
      if (transportControls && channel?.readyState === "open") {
        try {
          sendPacket({ cancel: id });
        } catch {}
      }
      finishReject(abortError());
    };
    const timeout = setTimeout(() => {
      if (transportControls && channel?.readyState === "open" && (!method || method === "GET")) {
        try {
          sendPacket({ cancel: id });
        } catch {}
      }
      finishReject(
        Error(
          method === "GET"
            ? "Refresh timed out. Some updates may be delayed."
            : "Host did not respond. Check the chat before retrying.",
        ),
      );
    }, timeoutMs);
    if (signal) signal.addEventListener("abort", onAbort, { once: true });
    pending.set(id, { resolve: finishResolve, reject: finishReject });
    try {
      if (!sendPacket({ id, path, body, method })) finishReject(error());
    } catch (e) {
      finishReject(e);
      channel?.close();
    }
  });
}

// The launcher makes the first normal peer call. Hand the channel to the
// app without navigating, opening a second connection or replaying the QR.
export async function receiveUI(progress) {
  const session = {
    hello: null,
    event(packet) { if (packet.type === "hello") this.hello = packet; },
    lost: closePeer,
  };
  await openPeer(packet => session.event(packet), () => session.lost());
  progress();
  const reply = await peerCall("web-ui", undefined, "GET", { timeoutMs: 45000 });
  if (reply.status !== 200 || !session.hello) throw Error("Update ACE on your computer and try again.");
  handoff = session;
  return JSON.stringify(reply.body);
}

export async function openPeer(event, lost) {
  if (handoff && authorised && channel?.readyState === "open" && currentPairing()) {
    const session = handoff;
    handoff = null;
    session.event = event;
    session.lost = lost;
    event(session.hello);
    session.hello = null;
    return;
  }
  closePeer();
  if (!window.RTCPeerConnection) throw Error("WebRTC isn’t available on this device.");
  const client = (pc = new RTCPeerConnection({ iceServers: [] }));
  const data = (channel = client.createDataChannel("ace-chat"));
  data.binaryType = "arraybuffer";
  const abort = connecting = new AbortController();
  const decode = new TextDecoder();
  let accept, refuse, enrollingNow = false;
  let buffer = "";
  data.onmessage = ({ data: bytes }) => {
    if (pc !== client) return;
    buffer += decode.decode(bytes, { stream: true });
    if (buffer.length > 24 * 1024 * 1024) {
      data.close();
      return;
    }
    let nl;
    while ((nl = buffer.indexOf("\n")) !== -1) {
      const line = buffer.slice(0, nl);
      buffer = buffer.slice(nl + 1);
      if (!line) continue;
      const packet = JSON.parse(line);
      if (sharedWeb && !ready) {
        if (packet.type === "web_provisional" && enrolling() && !enrollingNow) {
          enrollingNow = true;
          enrolled(packet, abort.signal).then(() => {
            if (pc !== client || abort.signal.aborted || !currentPairing()) return;
            data.send(new TextEncoder().encode(JSON.stringify({ web_stored: packet.id }) + "\n"));
          }).catch(refuse);
          continue;
        }
        if (packet.type !== "hello" || !currentPairing()) {
          return refuse(Object.assign(Error("Pairing incomplete. Check the host version and use a new code."), { denied: true }));
        }
        accept();
      }
      if (!packet.status || typeof packet.id !== "number") {
        event(packet);
        continue;
      }
      pending.get(packet.id)?.resolve(packet);
    }
  };
  let timer, ready = false, opened = false;
  // Distinguish signalling, ICE connectivity and enrolment. A timeout alone
  // cannot tell whether Android, the access point or a firewall blocked UDP.
  const connectionError = () => {
    if (!sharedWeb) return error();
    if (opened) return offlineError("The connection closed before ACE finished signing in. Check your paired devices and retry.");
    if (!client.remoteDescription) return offlineError("No answer from your computer. Check the internet connection and that ACE is running.");
    return offlineError(enrolling()
      ? "Check that both devices are on the same Wi-Fi. Guest networks can block direct UDP connections."
      : "The direct UDP connection failed. Check that your network allows the devices to reach each other.", { udp: true });
  };
  try {
    await new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(sharedWeb ? connectionError() :
        Error("Direct connection timed out. Check UDP access between these devices.")), sharedWeb ? 20000 : 10000);
      const fail = () => {
        if (pc !== client) return;
        if (ready) lost();
        else reject(connectionError());
      };
      accept = () => {
        if (pc !== client) return;
        authorised = ready = true;
        pushFocus();
        resolve();
      };
      refuse = reject;
      data.onopen = () => {
        opened = true;
        if (!sharedWeb) accept();
      };
      data.onclose = fail;
      client.onconnectionstatechange = () => {
        if (client.connectionState === "failed") fail();
      };
      (async () => {
        if (sharedWeb) return negotiate(client, abort.signal);
        const offer = await client.createOffer();
        await client.setLocalDescription(offer);
        const res = await fetch("/api/peer", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(offer),
        });
        if (!res.ok) throw Error((await res.json()).error || "Unable to set up WebRTC.");
        await client.setRemoteDescription(await res.json());
      })().catch(reject);
    });
  } finally {
    abort.abort();
    clearTimeout(timer);
  }
}

if (!sharedWeb) {
  const transport = document.getElementById("transport");
  transport.value = direct ? "peer" : "standard";
  transport.onchange = () => {
    localStorage.setItem("ace.transport", transport.value);
    location.reload();
  };
  document.getElementById("useStandard").onclick = () => {
    transport.value = "standard";
    transport.onchange();
  };
}
