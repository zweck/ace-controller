import { sharedWeb } from "./web-link.js";
const $ = (id) => document.getElementById(id);
export const localDashboard = !window.AceDirect && location.protocol === "http:" &&
  ["127.0.0.1", "localhost", "[::1]"].includes(location.hostname);
export const secureWeb = !window.AceDirect && !window.AceNative && location.protocol === "https:";
const appleMobile = /iPhone|iPad|iPod/i.test(navigator.userAgent) ||
  (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
const standalone = navigator.standalone || matchMedia("(display-mode: standalone)").matches;
const offerInstall = secureWeb && (sharedWeb || appleMobile) && !standalone;
export const webDeviceLabel = appleMobile ? "iOS · ACE Web" : navigator.platform + " · ACE Web";

if (secureWeb && !sharedWeb) {
  $("pairHelp").textContent =
    "On your computer, choose Set up phone → Connect an iPhone or iPad. Create a new QR code, copy its link and paste it here. Each link works once.";
  $("pairInput").placeholder = "Paste the HTTPS pairing link";
  $("transport").querySelector('[value="standard"]').textContent = "Standard · HTTPS + secure WebSocket";
}
if (offerInstall) {
  if (sharedWeb) {
    $("installDialog").querySelector("p").textContent =
      "Your computer sent ACE over WebRTC. The interface is saved here. Keep the computer running for live chats.";
    if (!appleMobile) $("installDialog").querySelector("ol").innerHTML =
      "<li>Open your browser’s menu.</li><li>Choose <strong>Add to Home screen</strong> or <strong>Install ACE</strong>.</li><li>Tap <strong>Install</strong> and open ACE from its icon.</li>";
    $("installDialog").querySelector("button").textContent = "Continue in browser";
  } else $("installHost").textContent = location.host;
  $("showInstall").hidden = false;
  $("showInstall").onclick = () => $("installDialog").showModal();
}

// Safari copies cookies to a new Home Screen app on iOS 17.2+. Wait for
// confirmation that the cookie works. No credential goes in web storage.
export function pairedSession() {
  if (!offerInstall || $("installDialog").open) return;
  try {
    if (localStorage.getItem("ace.installGuide")) return;
    localStorage.setItem("ace.installGuide", "shown");
    $("installDialog").showModal();
  } catch {
    // The instructions remain accessible in host settings.
  }
}

let expiry, generation = 0;
function hideCode() {
  clearTimeout(expiry);
  $("pwaCode").replaceChildren();
  $("pwaCopy").replaceChildren();
  $("pwaQr").hidden = $("pwaHide").hidden = true;
  $("pwaInvite").textContent = "Create QR code";
}

export async function pwaSettings(api, copyButton) {
  if (!localDashboard) return;
  const id = ++generation;
  webSettings(api, copyButton, id);
  const card = $("pwaCard");
  const invite = $("pwaInvite");
  const issue = $("pwaIssue");
  hideCode();
  card.hidden = false;
  card.open = new URLSearchParams(location.search).get("setup") === "iphone";
  card.ontoggle = () => { if (!card.open) hideCode(); };
  $("pwaHide").onclick = hideCode;
  $("pwaReady").hidden = $("pwaSetup").hidden = true;
  $("pwaStatus").textContent = "Checking…";
  $("pwaAddress").textContent = issue.textContent = "";
  try {
    const { origin, local_only } = await api("pwa");
    if (id !== generation) return;
    $("pwaStatus").textContent = !origin ? "Set up HTTPS" : local_only ? "Local test" : "Private HTTPS";
    $("pwaSetup").hidden = !!origin && !local_only;
    $("pwaAddress").textContent = local_only
      ? origin + " is only available on this computer. Use a private network address for your phone."
      : origin || "Install ACE from Safari without the App Store.";
    if (!origin) return;
    $("pwaReady").hidden = false;
    invite.disabled = false;
    invite.onclick = async () => {
      issue.textContent = "";
      hideCode();
      invite.disabled = true;
      try {
        const pair = await api("pwa/pair");
        if (id !== generation || !card.open) return;
        $("pwaCode").innerHTML = pair.qr_svg;
        $("pwaCopy").replaceChildren(copyButton(pair.pair_url, "Copy link"));
        $("pwaQr").hidden = $("pwaHide").hidden = false;
        invite.textContent = "New QR code";
        expiry = setTimeout(() => {
          hideCode();
          issue.textContent = "This link expired. Create a new code to pair.";
        }, Math.max(0, Date.parse(pair.expires_at) - Date.now()));
      } catch (e) {
        if (id === generation) issue.textContent = e.message;
      } finally {
        if (id === generation) invite.disabled = false;
      }
    };
  } catch (e) {
    if (id !== generation) return;
    $("pwaStatus").textContent = "Unavailable";
    issue.textContent = e.message;
  }
}

let webTimer;
async function webSettings(api, copyButton, id) {
  const card = $("webCard"), create = $("webInvite"), issue = $("webIssue");
  const cancel = $("webCancel");
  let sequence = 0, code;
  function pending(next) {
    code = next;
    cancel.hidden = $("webPending").hidden = !code;
    create.textContent = code ? "New QR code" : "Create QR code";
  }
  function hide() {
    sequence++;
    $("webCode").replaceChildren();
    $("webCopy").replaceChildren();
    $("webQr").hidden = $("webHide").hidden = true;
  }
  clearTimeout(webTimer);
  hide();
  pending(null);
  card.hidden = true;
  issue.textContent = "";
  const info = await api("pwa/link").catch(() => null);
  if (id !== generation || !info?.origin) return;
  card.hidden = false;
  card.open = ["phone", "web"].includes(new URLSearchParams(location.search).get("setup"));
  card.ontoggle = () => { if (!card.open) hide(); };
  $("webOrigin").textContent = info.origin;
  $("webStatus").textContent = info.online ? "Signalling ready" : "Offline";
  $("webNetwork").textContent = info.lan_udp
    ? "LAN only · UDP " + info.lan_udp + (info.preferred_lan ? "" : " · Check the selected addresses")
    : info.preferred_lan ? "Automatic UDP · First local address " + info.preferred_lan
    : "No private IPv4 network found. Connect this computer to the local network.";
  $("webHide").onclick = hide;
  pending(info.pending_code);
  cancel.disabled = create.disabled = false;
  cancel.onclick = async () => {
    cancel.disabled = create.disabled = true;
    try {
      const result = await api("pwa/link", { code }, "DELETE");
      if (id !== generation) return;
      clearTimeout(webTimer);
      hide();
      pending(null);
      issue.textContent = result.cancelled ? "Code cancelled." :
        "This code is no longer pending. Check Paired devices to revoke an existing connection.";
    } catch (e) {
      if (id === generation) issue.textContent = "Cancellation failed. " + e.message;
    } finally {
      if (id === generation) cancel.disabled = create.disabled = false;
    }
  };
  create.onclick = async () => {
    hide();
    const request = sequence;
    issue.textContent = "";
    cancel.disabled = create.disabled = true;
    try {
      const pair = await api("pwa/link", {});
      if (id !== generation) return;
      clearTimeout(webTimer);
      pending(pair.code);
      $("webStatus").textContent = "Signalling ready";
      webTimer = setTimeout(() => {
        hide();
        pending(null);
        issue.textContent = "This code expired. Create another to pair.";
      }, Math.max(0, Date.parse(pair.expires_at) - Date.now()));
      if (request !== sequence || !card.open) return;
      $("webCode").innerHTML = pair.qr_svg;
      $("webCopy").replaceChildren(copyButton(pair.pair_url, "Copy link"));
      $("webQr").hidden = $("webHide").hidden = false;
    } catch (e) {
      if (id === generation) issue.textContent = e.message;
    } finally {
      if (id === generation) cancel.disabled = create.disabled = false;
    }
  };
}
