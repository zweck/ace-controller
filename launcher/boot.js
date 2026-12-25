import { enrolling, checkPairing, forget, networkHelp } from "./web-link.js";
import { receiveUI, closePeer } from "./peer.js";

// Keep the native prompt behind a deliberate tap. Browsers without this
// event still have the in-app instructions and their own install menu.
let install;
window.addEventListener("beforeinstallprompt", event => {
  event.preventDefault();
  install = event;
  offerInstall();
});
window.addEventListener("appinstalled", () => {
  install = null;
  $("installDialog")?.close();
  if ($("showInstall")) $("showInstall").hidden = true;
});

function offerInstall() {
  const dialog = $("installDialog");
  if (!install || !dialog || $("showInstall").hidden || $("nativeInstall")) return;
  const action = document.createElement("button");
  action.id = "nativeInstall";
  action.className = "btn primary";
  action.textContent = "Install ACE";
  action.style.marginBottom = "10px";
  const steps = dialog.querySelector("ol");
  steps.hidden = true;
  action.onclick = async () => {
    const prompt = install;
    install = null;
    action.remove();
    steps.hidden = false;
    try { await prompt.prompt(); } catch { /* Menu instructions remain available. */ }
  };
  dialog.querySelector("button").before(action);
  dialog.querySelector("[data-close]").classList.remove("primary");
}

const $ = id => document.getElementById(id);
const status = text => { $("step").textContent = text; };

async function controller() {
  if (!navigator.serviceWorker || !window.caches) throw Error("Allow site storage to open ACE.");
  if (!navigator.serviceWorker.controller) {
    await navigator.serviceWorker.register("/sw.js", { updateViaCache: "none" });
    await new Promise((resolve, reject) => {
      const workers = navigator.serviceWorker;
      const timer = setTimeout(() => finish(Error("Service worker unavailable. Reload ACE.")), 20000);
      const finish = error => {
        clearTimeout(timer);
        workers.removeEventListener("controllerchange", check);
        if (error) reject(error);
        else resolve();
      };
      const check = () => { if (workers.controller) finish(); };
      workers.addEventListener("controllerchange", check);
      check();
    });
  }
  return navigator.serviceWorker.controller;
}

function save(worker, text) {
  return new Promise((resolve, reject) => {
    const { port1, port2 } = new MessageChannel();
    const timer = setTimeout(() => {
      port1.close();
      reject(Error("ACE couldn’t finish saving. Retry in this browser."));
    }, 20000);
    port1.onmessage = ({ data }) => {
      clearTimeout(timer);
      port1.close();
      if (data === "ready") resolve();
      else if (data === "mismatch") reject(Error("The interface failed verification. Check that your computer and launcher have matching versions."));
      else reject(Error("Couldn’t save ACE. Check available browser storage and retry."));
    };
    worker.postMessage({ type: "ace-ui", text }, [port2]);
  });
}

async function start() {
  const firstPairing = enrolling();
  const worker = await controller();
  // A new pairing always obtains its own host's package. A saved device can
  // load the verified copy without contacting either the computer or relay.
  let index = enrolling() ? null : await fetch("/index.html");
  if (!index?.ok) {
    status("Connecting to your computer…");
    if (!await checkPairing()) return;
    const text = await receiveUI(() => status("Receiving ACE over WebRTC…"));
    status("Verifying and saving ACE…");
    if (!await checkPairing()) return;
    await save(worker, text);
    index = await fetch("/index.html");
  }
  if (!index.ok) throw Error("ACE is missing from storage. Reload to try again.");
  if (!await checkPairing()) return;
  status("Opening ACE…");
  const page = new DOMParser().parseFromString(await index.text(), "text/html");
  page.querySelectorAll("script").forEach(node => node.remove());
  const styles = [...page.querySelectorAll('link[rel="stylesheet"]')].map(link =>
    new Promise((ok, fail) => {
      link.onload = ok;
      link.onerror = () => fail(Error("Reload ACE to restore its styles."));
    }));
  const marker = document.querySelector('meta[name="ace-web-link"]');
  document.head.replaceChildren(marker, ...page.head.childNodes);
  await Promise.all(styles);
  document.body.replaceChildren(...page.body.childNodes);
  await import("/app.js");
  offerInstall();
  if (firstPairing) (await import("/pwa.js")).pairedSession();
}

async function launch() {
  try {
    await start();
  } catch (issue) {
    closePeer();
    if (issue.revoked) return forget(true);
    if (!$("step")) {
      document.body.replaceChildren("Unable to open the saved interface. Reload ACE to retry.");
      return;
    }
    const dialog = $("peerDialog");
    $("peerTitle").textContent = issue.udp ? "Can’t reach your computer" : "Can’t open ACE";
    $("peerError").textContent = issue.message;
    dialog.querySelector(".card-sub").textContent = issue.udp && enrolling()
      ? "On your computer, open ACE Web → Having trouble connecting? Then retry here with the same unexpired code."
      : "";
    const help = networkHelp(issue);
    $("androidHelp").hidden = !help;
    $("androidHelp").querySelector("span").textContent = help;
    $("retryPeer").hidden = Boolean(issue.denied);
    $("retryPeer").onclick = () => { dialog.close(); launch(); };
    $("useStandard").textContent = issue.denied ? "Pair again" : "Change pairing";
    $("useStandard").onclick = () => {
      if (enrolling() || confirm("Forget this pairing in all tabs and clear drafts and pending sends? Revoke the device on the computer too."))
        forget();
    };
    dialog.oncancel = e => e.preventDefault();
    if (!dialog.open) dialog.showModal();
  }
}
launch();
