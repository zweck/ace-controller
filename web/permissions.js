// Reviews come exclusively from the paired host. Agent text, ACE cards, drafts
// and Assumed Intent timers never enter the decision path.
import { localDashboard as local } from "./pwa.js";
const $ = (id) => document.getElementById(id);

export function permissionQueue(api, onChange) {
  const dialog = $("permissionDialog"), items = $("permissionItems"), banner = $("permissionBanner");
  const taskButton = $("taskPermissions");
  const error = $("permissionError");
  const route = "chats/permissions";
  let generation = 0;
  let pending = new Set();
  let pendingTasks = new Set();

  function updateContexts(ids, taskIds = []) {
    pending = new Set(ids.filter(Boolean));
    pendingTasks = new Set(taskIds.filter(Boolean));
    onChange();
  }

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
    if (pending.size || pendingTasks.size) updateContexts([], []);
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
    const current = ++generation;
    try {
      if (local) {
        // The desktop can show a status without receiving review tickets.
        const ids = await api("chats/permission-contexts");
        if (current === generation && Array.isArray(ids)) updateContexts(ids);
        return;
      }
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
      updateContexts(requests.map((r) => r.chat_id), requests.map((r) => r.task_id));
    } catch {
      if (current === generation) clear();
    }
  }
  return { refresh, clear, pending: (id) => pending.has(id), pendingTask: (id) => Boolean(id && pendingTasks.has(id)) };
}
