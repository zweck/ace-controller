// The paired host is the only signaling endpoint. Never reroute an in-flight
// request on failure: the UI can retry it with the original request ID.
export const direct = !window.AceDirect && localStorage.getItem("ace.transport") === "peer";
const pending = new Map();
export const hasPendingPeerCall = () => pending.size > 0;
let pc,
  channel,
  sequence = 0;
const error = () => Error("Direct connection lost. Reconnect to send your draft.");
export function closePeer() {
  const previous = pc;
  pc = channel = null;
  previous?.close();
  for (const reply of pending.values()) reply.reject(error());
  pending.clear();
}
export function peerCall(path, body, method) {
  if (channel?.readyState !== "open") return Promise.reject(error());
  const id = ++sequence;
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      pending.delete(id);
      reject(Error("Host did not respond. Check the chat before retrying."));
    }, 30000);
    pending.set(id, {
      resolve(value) {
        clearTimeout(timeout);
        resolve(value);
      },
      reject(reason) {
        clearTimeout(timeout);
        reject(reason);
      },
    });
    try {
      const data = new TextEncoder().encode(JSON.stringify({ id, path, body, method }) + "\n");
      for (let at = 0; at < data.length; at += 12288) channel.send(data.subarray(at, at + 12288));
    } catch (e) {
      pending.get(id).reject(e);
      pending.delete(id);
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
    if (!buffer.endsWith("\n")) return;
    const packet = JSON.parse(buffer);
    buffer = "";
    if (!packet.status || typeof packet.id !== "number") {
      event(packet);
      return;
    }
    pending.get(packet.id)?.resolve(packet);
    pending.delete(packet.id);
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
