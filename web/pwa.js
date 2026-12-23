const $ = (id) => document.getElementById(id);
export const localDashboard = !window.AceDirect && location.protocol === "http:" &&
  ["127.0.0.1", "localhost", "[::1]"].includes(location.hostname);
export const secureWeb = !window.AceDirect && !window.AceNative && location.protocol === "https:";
const appleMobile = /iPhone|iPad|iPod/i.test(navigator.userAgent) ||
  (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
const standalone = navigator.standalone || matchMedia("(display-mode: standalone)").matches;
const offerInstall = secureWeb && appleMobile && !standalone;
export const webDeviceLabel = appleMobile ? "iOS · ACE Web" : navigator.platform + " · ACE Web";

if (secureWeb) {
  $("pairHelp").textContent =
    "On your computer, choose Set up phone → Connect an iPhone or iPad. Create a new QR code, copy its link and paste it here. Each link works once.";
  $("pairInput").placeholder = "Paste the HTTPS pairing link";
  $("transport").querySelector('[value="standard"]').textContent = "Standard · HTTPS + secure WebSocket";
}
if (offerInstall) {
  $("installHost").textContent = location.host;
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
