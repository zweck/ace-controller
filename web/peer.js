// The paired host is the only signaling endpoint. Never reroute an in-flight
// request on failure: the UI can retry it with the original request ID.
export const direct = !window.AceDirect && localStorage.getItem("ace.transport") === "peer";
const pending = new Map();
export const hasPendingPeerCall = () => pending.size > 0;
let pc,
  channel,
  sequence = 0,
  transportControls = false;
const focusState = { chat_id: null, terminal_id: null };
let hasFocusState = false;

const error = () => Error("Direct connection lost. Reconnect to send your draft.");
const abortError = () => Object.assign(Error("Request cancelled"), { name: "AbortError" });

function sendPacket(packet) {
  if (channel?.readyState !== "open") return false;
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
  const previous = pc;
  pc = channel = null;
  previous?.close();
  for (const reply of pending.values()) reply.reject(error());
  pending.clear();
}

export function peerCall(path, body, method, options = {}) {
  if (channel?.readyState !== "open") return Promise.reject(error());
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
      sendPacket({ id, path, body, method });
    } catch (e) {
      finishReject(e);
      channel?.close();
    }
  });
}

export async function openPeer(event, lost) {
  closePeer();
  if (!window.RTCPeerConnection) throw Error("WebRTC isn’t available on this device.");
  const client = (pc = new RTCPeerConnection({ iceServers: [] }));
  const data = (channel = client.createDataChannel("ace-chat"));
  data.binaryType = "arraybuffer";
  const decode = new TextDecoder();
  let buffer = "";
  data.onmessage = ({ data: bytes }) => {
    if (pc !== client) return;
    buffer += decode.decode(bytes, { stream: true });
    let nl;
    while ((nl = buffer.indexOf("\n")) !== -1) {
      const line = buffer.slice(0, nl);
      buffer = buffer.slice(nl + 1);
      if (!line) continue;
      const packet = JSON.parse(line);
      if (!packet.status || typeof packet.id !== "number") {
        event(packet);
        continue;
      }
      pending.get(packet.id)?.resolve(packet);
    }
  };
  let timer,
    ready = false;
  try {
    await new Promise((resolve, reject) => {
      timer = setTimeout(
        () => reject(Error("Direct connection timed out. Check UDP access between these devices.")),
        10000,
      );
      const fail = () => {
        if (pc !== client) return;
        if (ready) lost();
        else reject(error());
      };
      data.onopen = () => {
        ready = true;
        pushFocus();
        resolve();
      };
      data.onclose = fail;
      client.onconnectionstatechange = () => {
        if (client.connectionState === "failed") fail();
      };
      (async () => {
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
    clearTimeout(timer);
  }
}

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
