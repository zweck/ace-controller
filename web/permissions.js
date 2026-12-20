// Reviews come exclusively from the paired host. Agent text, ACE cards, drafts
// and Assumed Intent timers never enter the decision path.
const $ = (id) => document.getElementById(id);
const local = !window.AceDirect && ["127.0.0.1", "localhost", "[::1]"].includes(location.hostname);

export function permissionQueue(api) {
  const dialog = $("permissionDialog"), items = $("permissionItems"), banner = $("permissionBanner");
  const taskButton = $("taskPermissions");
  const error = $("permissionError");
  const route = "chats/permissions";
  let generation = 0;

  function show() {
    if (!dialog.open && items.childElementCount) dialog.showModal();
  }
  banner.onclick = taskButton.onclick = show;

  function clear() {
    generation++;
    if (dialog.open) dialog.close();
    items.replaceChildren();
    error.textContent = "";
    banner.hidden = taskButton.hidden = true;
  }

  function card(r) {
    const section = document.createElement("section");
    const add = (tag, text) => {
      const child = document.createElement(tag);
      child.textContent = text;
      section.append(child);
      return child;
    };
    section.dataset.request = r.id;
    const source = r.source === "loop" ? "Loop · Iteration " + r.iteration
      : r.source === "agent" ? "Agent" : (r.task_id ? "Subagent" : "Chat") + " · #" + r.message_id;
    add("small", source + (r.title ? " · " + r.title : ""));
    add("h3", r.action);
    add("pre", r.target).dir = "ltr";
    add("p", "Workspace · " + r.workspace);
    if (r.recommendation) {
      const [choice, times] = r.recommendation;
      const label = choice === "allow_once" ? "Allow once" : "Deny";
      add("p", "Assumed Intent recommends “" + label + "”. You chose it " + times +
        " times for this same request in this chat.").className = "permission-hint";
    }
    const actions = add("div", "");
    actions.className = "btn-row";
    for (const [decision, label] of [["deny", "Deny"], ["allow_once", "Allow once"]]) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = decision === "deny" ? "btn" : "btn primary";
      button.textContent = label;
      button.onclick = async (event) => {
        if (!event.isTrusted || !dialog.open || !section.isConnected) return;
        for (const b of actions.children) b.disabled = true;
        error.textContent = "";
        try {
          await api(route + "/" + r.id, { decision });
        } catch (e) {
          // Never replay a decision after losing the connection.
          error.textContent = e.message;
        }
        await refresh();
      };
      actions.append(button);
    }
    return section;
  }

  async function refresh() {
    if (local) return;
    const current = ++generation;
    try {
      const requests = await api(route);
      if (current !== generation || !Array.isArray(requests)) return;
      if (!requests.length) return clear();
      // A disappearing item must never move a different Allow button under a tap.
      if (dialog.open && [...items.children].some((el) => !requests.some((r) => r.id === el.dataset.request)))
        dialog.close();
      items.replaceChildren(...requests.map(card));
      $("permissionCount").textContent = requests.length === 1
        ? "Antigravity needs permission" : requests.length + " permissions pending";
      banner.hidden = taskButton.hidden = false;
    } catch {
      if (current === generation) clear();
    }
  }
  return { refresh, clear };
}

// Keep standing consent outside the transcript, agent-generated cards and
// chat defaults. A failed save is never retried on a new connection.
export function updateControls(api, chatId, notice) {
  const sheet = $("composerSheet"), box = $("updatePermissions");
  const buttons = { android: $("allowAndroidUpdates"), computer: $("allowComputerUpdates") };
  const supported = typeof window.AceNative?.updateInstallationId === "function";
  let active, saved, generation = 0;

  function render(settings) {
    saved = settings;
    box.hidden = !settings.available && !settings.android && !settings.computer;
    buttons.android.hidden = !supported && !settings.android;
    for (const [target, button] of Object.entries(buttons)) {
      button.setAttribute("aria-checked", String(settings[target]));
      button.disabled = !settings.available && !settings[target];
    }
  }

  async function sync(force = false) {
    const id = !local && sheet.dataset.open === "true" && chatId();
    if (!force && active === id) return;
    active = id;
    const seq = ++generation;
    saved = null;
    box.hidden = true;
    if (!id) return;
    try {
      const settings = await api("chats/" + id + "/update-permissions");
      if (seq === generation && settings?.revision) render(settings);
    } catch {
      // Old hosts and unpaired clients cannot manage these permissions.
    }
  }

  for (const [target, button] of Object.entries(buttons)) {
    button.onclick = async (event) => {
      if (!event.isTrusted || !saved || !active || active !== chatId() || sheet.inert) return;
      const allow = !saved[target];
      const device = target === "android" ? "this Android device" : "the host computer when idle";
      if (allow && !confirm("Always allow ACE updates on " + device + "?\n\n" +
        "For future requests from this device in this chat, the agent can install and verify tested ACE builds without asking again. Turn this off here at any time.")) return;
      const change = { target, allow, revision: saved.revision };
      const seq = ++generation;
      for (const b of Object.values(buttons)) b.disabled = true;
      try {
        if (allow && target === "android") {
          change.installation_id = window.AceNative.updateInstallationId();
          if (!change.installation_id) throw Error("Couldn’t identify this ACE installation. Permission remains off.");
        }
        const settings = await api("chats/" + active + "/update-permissions", change, "PUT");
        if (seq === generation) render(settings);
      } catch (e) {
        if (seq !== generation) return;
        notice(e.message);
        sync(true);
      }
    };
  }
  new MutationObserver(() => sync()).observe(sheet, { attributes: true, attributeFilter: ["data-open"] });
  return sync;
}
