import { icon } from "./icons.js";
import { agentName, confirmMode, display, jobModes, same, scheduleAgents, targetOf } from "./profiles.js";
import { activeSpace, activeWorkspaces, sidebarRow, spaceFor } from "./workspaces.js";

const $ = (id) => document.getElementById(id);
const dialog = $("scheduleDialog");
const form = $("scheduleForm");
const time = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
let api, select, getCurrent, notify, onChange, session, version = 0;
let schedules = [], pendingChats;
const byChat = new Map();
export const pendingSchedules = (id) => byChat.get(id)?.pending || [];
let collapsed = false;
let loaded = false;

function describe(job) {
  if (job.run_now) return "Queued";
  if (job.running) {
    if (!job.next_run) return "Running";
    return job.paused ? "Running · Future runs paused" : "Running · Next " + time.format(new Date(job.next_run));
  }
  if (job.error) return "Needs attention";
  if (job.expires_at && Date.parse(job.expires_at) <= Date.now()) return "Expired";
  if (job.max_runs && job.run_count >= job.max_runs) return "Run limit reached";
  if (job.paused) return "Paused";
  if (!job.next_run) return job.last_run ? "Sent · " + time.format(new Date(job.last_run)) : "Ended";
  return (job.cron ? "Repeats" : "Once") + " · " + time.format(new Date(job.next_run));
}

export function updateScheduledChat(chat) {
  // A live update may arrive before an older schedule list finishes loading.
  pendingChats?.set(chat.id, chat);
  const jobs = byChat.get(chat.id)?.all;
  if (!jobs) return;
  const previous = jobs[0].chat_subagent_target;
  if (jobs[0].chat_title === chat.title &&
      ((!previous && !chat.subagent_target) || same(previous, chat.subagent_target))) return;
  for (const job of jobs) {
    job.chat_title = chat.title;
    job.chat_subagent_target = chat.subagent_target;
  }
  render();
}

export function scheduleButton(job) {
  const button = document.createElement("button");
  button.className = "history-row schedule-link";
  button.type = "button";
  button.setAttribute("aria-label", "Manage schedule " + job.name);
  button.setAttribute("aria-haspopup", "dialog");
  button.innerHTML = "<span></span><small></small>" + icon("chevronRight");
  button.querySelector("span").textContent = job.name;
  button.querySelector("small").textContent = describe(job);
  button.onclick = () => editor(job);
  return button;
}

export function showContextSchedules(id) {
  const jobs = byChat.get(id)?.all || [];
  $("contextSchedules").hidden = !jobs.length;
  $("contextJobs").replaceChildren(...jobs.map(scheduleButton));
}

function render() {
  $("scheduleToggle").setAttribute("aria-expanded", String(!collapsed));
  $("scheduleList").hidden = collapsed;
  $("scheduleCount").textContent = schedules.length || "";
  const badge = $("sidebarScheduleBadge");
  if (badge) {
    badge.hidden = !schedules.length;
    badge.textContent = schedules.length > 9 ? "9+" : String(schedules.length);
  }
  // Keep the host's due-time order, including siblings in the same context.
  $("scheduleList").replaceChildren(...schedules.map((job) => {
    const link = document.createElement("button");
    link.type = "button";
    link.className = "history-row";
    if (job.chat_id) link.dataset.chatId = job.chat_id;
    const name = document.createElement("span");
    name.textContent = job.name;
    const meta = document.createElement("small");
    meta.textContent = describe(job);
    const parent = document.createElement("small");
    const workspace = activeWorkspaces().find((space) => space.id === job.workspace_id);
    const source = job.kind === "fresh" ? "Fresh chat" :
      (job.kind === "heartbeat" ? "Heartbeat · " : "") + (job.chat_title || "New context");
    parent.textContent = [source, job.chat_archived && "Archived", workspace?.name || "Archived workspace"].filter(Boolean).join(" · ");
    link.append(name, meta, parent);
    link.title = "Open " + parent.textContent + " · " + job.name + " · " + meta.textContent;
    link.onclick = () => job.chat_id ? openChat(job.chat_id) : editor(job);
    const row = sidebarRow(link, "Manage schedule " + job.name, "Manage schedule", () => editor(job));
    row.classList.add("schedule-row");
    row.dataset.scheduleId = job.id;
    row.classList.toggle("running", !!job.running);
    return row;
  }));
}

export async function loadSchedules() {
  const revision = ++version;
  pendingChats = new Map();
  try {
    const list = await api("schedules");
    if (revision !== version) return;
    // Older hosts return the app shell for unrecognised routes.
    if (!Array.isArray(list)) {
      $("schedules").dataset.state = "unsupported";
      $("addSchedule").disabled = true;
      return;
    }
    loaded = true;
    delete $("schedules").dataset.state;
    $("addSchedule").disabled = false;
    schedules = list;
    byChat.clear();
    for (const job of list) {
      if (!job.chat_id) continue;
      const chat = pendingChats.get(job.chat_id);
      if (chat) {
        job.chat_title = chat.title;
        job.chat_subagent_target = chat.subagent_target;
      }
      if (!byChat.has(job.chat_id)) byChat.set(job.chat_id, { all: [], pending: [] });
      const group = byChat.get(job.chat_id);
      group.all.push(job);
      if (job.next_run) group.pending.push(job);
    }
    $("schedules").hidden = false;
    render();
    if ($("contextDialog").open) showContextSchedules($("contextId").textContent);
    if (dialog.open && $("scheduleHistory").open) loadRuns();
    onChange();
  } catch (error) {
    if (revision === version) {
      if (!loaded) $("schedules").dataset.state = "error";
      else notify(error.message);
    }
  } finally {
    if (revision === version) pendingChats = null;
  }
}

function timing() {
  for (const group of form.querySelectorAll("[data-timing]")) {
    group.hidden = group.dataset.timing !== $("scheduleKind").value;
    for (const input of group.querySelectorAll("input,select")) input.disabled = group.hidden;
  }
  for (const preset of $("schedulePresets").children)
    preset.setAttribute("aria-pressed", String(preset.dataset.cron === $("scheduleCron").value.trim()));
}

function localTime(instant) {
  if (!instant) return "";
  const when = new Date(instant);
  return new Date(+when - when.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
}

// The editor displays minutes, but an agent-only edit must keep the original
// seconds and the exact occurrence of a repeated local time.
function formTime(field, original) {
  const value = $(field).value;
  return original && value === localTime(original) ? original : new Date(value).toISOString();
}

function selectDestination() {
  const { job, chat, target, chosen } = session;
  const kind = $("scheduleDestination").value;
  const fresh = kind === "fresh";
  const saved = fresh ? job?.target : job?.run_target;
  const agents = scheduleAgents(saved || (fresh ? target : null));
  if (saved) agents[0].name = "Saved settings";
  if (!fresh) {
    // An editor opened from the sidebar may belong to a different chat.
    const parent = job ? job.target : chat;
    const sub = job ? job.chat_subagent_target : chat.subagent_target;
    const inherited = kind === "subagent" && sub ? sub : parent;
    const defaults = [{ name: "Chat default", target: targetOf(inherited), inherit: true }];
    if (!same(inherited, parent)) defaults.push({ name: "Chat agent", target: targetOf(parent) });
    agents.splice(saved ? 1 : 0, 0, ...defaults);
  }
  // Carry an explicit selection across destination changes. Keep the original
  // profile and chat defaults available after customising permissions.
  let index = chosen ? agents.findIndex(a => a.name === chosen.name && same(a.target, chosen.target)) : 0;
  if (index < 0) index = agents.push(chosen) - 1;
  session.agents = agents;
  $("scheduleAgent").replaceChildren(...agents.map((a, i) => {
    const prefix = a.name === agentName(a.target) ? "" : a.name + " · ";
    return new Option(prefix + display(a.target), i);
  }));
  $("scheduleAgent").selectedIndex = index;
  destination();
}

function destination() {
  const { job, chat, agents } = session;
  const kind = $("scheduleDestination").value;
  const fresh = kind === "fresh", heartbeat = kind === "heartbeat";
  $("scheduleFresh").hidden = $("freshOptions").hidden = !fresh;
  $("scheduleWorkspace").disabled = !!job || !fresh;
  $("scheduleAgentSettings").hidden = $("scheduleAgent").disabled = !!job && !job.kind;
  $("immediateOption").hidden = !!job || heartbeat;
  $("scheduleKind").disabled = heartbeat;
  if (heartbeat) $("scheduleKind").value = "cron";
  const target = agents[$("scheduleAgent").value]?.target;
  if (target) jobModes($("scheduleMode"), target);
  else $("scheduleMode").parentElement.hidden = true;
  $("scheduleSummary").textContent = [
    fresh ? "Fresh chat" : (heartbeat ? "Heartbeat" : "Subagent"),
    !fresh && (job?.chat_title || chat?.title || "New context"),
    target && display(target),
  ].filter(Boolean).join(" · ");
  timing();
}

async function openChat(id) {
  try {
    const chat = await api("chats/" + id);
    const space = spaceFor(chat);
    if (!space || space.archived) throw Error("Restore this workspace to open its context.");
    if (!select(space.id, chat)) throw Error("Finish the current action before opening a run.");
    for (const el of [dialog, $("contextDialog"), $("taskDialog")]) if (el.open) el.close();
  } catch (error) {
    if (dialog.open) $("scheduleError").textContent = error.message;
    else notify(error.message);
  }
}

async function loadRuns() {
  const active = session;
  const revision = ++active.logVersion;
  const box = $("scheduleRuns");
  try {
    const runs = await api("schedules/" + active.job.id + "/runs");
    if (session !== active || active.logVersion !== revision) return;
    if (!runs?.length) {
      box.textContent = "No runs recorded yet.";
      return;
    }
    box.replaceChildren(...runs.map((run) => {
      const link = document.createElement("button");
      link.type = "button";
      link.className = "history-row schedule-link";
      link.innerHTML = "<span></span><small></small>" + icon("chevronRight");
      link.querySelector("span").textContent = time.format(new Date(run.started_at)) +
        " · " + run.status[0].toUpperCase() + run.status.slice(1);
      link.querySelector("small").textContent = [run.manual ? "Manual" : "Scheduled",
        run.archived && "Archived", run.error || "Open chat"].filter(Boolean).join(" · ");
      link.onclick = () => openChat(run.chat_id);
      return link;
    }));
  } catch (error) {
    if (session === active && active.logVersion === revision) box.textContent = error.message;
  }
}

export function editor(job = null) {
  const { chat, target } = getCurrent();
  const kind = job ? job.kind || "subagent" : "fresh";
  session = { job, target, chat, logVersion: 0 };
  form.reset();
  $("scheduleTitle").textContent = job ? (kind === "heartbeat" ? "Manage heartbeat" : "Manage schedule") : "New schedule";
  $("destinationField").hidden = !!job;
  for (const opt of $("scheduleDestination").options)
    opt.disabled = !job && opt.value !== "fresh" && (!chat || !!chat.archived || !!chat.loop_config);
  $("scheduleDestination").value = kind;
  const workspace = job?.workspace_id || activeSpace()?.id;
  $("scheduleWorkspace").replaceChildren(...activeWorkspaces().map((w) => new Option(w.name, w.id)));
  $("scheduleWorkspace").value = workspace;
  $("scheduleArchive").checked = job ? !!job.archive_on_finish : true;
  $("scheduleIsolate").checked = !!job?.isolate;
  $("schedulePrompt").readOnly = kind === "heartbeat";
  $("scheduleName").value = job?.name || "";
  $("schedulePrompt").value = job?.prompt || "";
  $("scheduleKind").value = !job || job.cron ? "cron" : job.next_run ? "at" : "delay";
  $("scheduleAt").value = localTime(job?.next_run || Date.now() + 3600000);
  $("scheduleZone").value = job?.timezone || Intl.DateTimeFormat().resolvedOptions().timeZone || "";
  $("scheduleCron").value = job?.cron || "0 9 * * 1-5";
  $("scheduleMax").value = job?.max_runs ?? "";
  $("scheduleExpires").value = localTime(job?.expires_at);
  $("scheduleOptions").open = !!(job?.max_runs || job?.expires_at || job?.isolate);
  $("scheduleHistory").hidden = !job || !job.kind;
  const refreshHistory = $("scheduleHistory").open && job?.run_count;
  $("scheduleHistory").open = !!job?.run_count;
  $("scheduleRuns").textContent = "Loading…";
  $("scheduleError").textContent = job?.error || "";
  $("scheduleStatus").hidden = !job;
  $("scheduleStatus").textContent = job ? [
    describe(job), job.last_run && "Last sent " + new Date(job.last_run).toLocaleString(),
    job.run_count > 0 && (job.run_count + (job.max_runs ? " of " + job.max_runs : "") + " started"),
    job.paused && "Saving keeps this schedule paused.",
  ].filter(Boolean).join(" · ") : "";
  $("schedulePause").hidden = !job?.next_run;
  $("schedulePause").textContent = job?.paused ? "Resume" : "Pause";
  $("schedulePause").disabled = !!job?.run_now && job.paused;
  $("scheduleRun").hidden = !job?.kind || kind === "heartbeat" || !!job.run_now || !!job.running ||
    (job.max_runs && job.run_count >= job.max_runs) || (job.expires_at && Date.parse(job.expires_at) <= Date.now());
  $("scheduleDelete").hidden = !job;
  $("scheduleSave").disabled = !!job?.run_now;
  $("scheduleSave").textContent = job ? "Save" : "Create schedule";
  selectDestination();
  if (refreshHistory) loadRuns();
  dialog.showModal();
  dialog.scrollTop = 0;
}

function planFromForm(active) {
  const kind = $("scheduleDestination").value;
  const plan = { prompt: $("schedulePrompt").value.trim(), name: $("scheduleName").value.trim() };
  if (!active.job || active.job.kind) {
    plan.kind = kind;
    const agent = active.agents[$("scheduleAgent").value];
    if (kind === "fresh") {
      plan.workspace_id = Number($("scheduleWorkspace").value);
      plan.target = agent.target;
      plan.isolate = $("scheduleIsolate").checked;
      plan.archive_on_finish = $("scheduleArchive").checked;
    } else {
      if (!active.job) {
        plan.chat_id = active.chat.id;
        plan.target = targetOf(active.chat);
        plan.workspace_id = spaceFor(active.chat)?.id;
      }
      if (!agent.inherit) plan.run_target = agent.target;
      else if (active.job?.run_target) plan.run_target = null;
    }
    if (!active.job && kind !== "heartbeat") plan.run_now = $("scheduleImmediate").checked;
    plan.clear_limits = true;
    if ($("scheduleMax").value) plan.max_runs = Number($("scheduleMax").value);
    if ($("scheduleExpires").value) plan.expires_at = formTime("scheduleExpires", active.job?.expires_at);
  }
  switch ($("scheduleKind").value) {
    case "delay":
      plan.delay_seconds = Number($("scheduleDelay").value) * Number($("scheduleUnit").value);
      break;
    case "at":
      plan.at = formTime("scheduleAt", active.job?.next_run);
      break;
    case "cron":
      plan.cron = $("scheduleCron").value.trim();
      plan.timezone = $("scheduleZone").value.trim() || undefined;
      break;
  }
  return plan;
}

async function change(action) {
  const active = session;
  if (!active || active.saving) return;
  const { job } = active;
  if (action === "delete" && !confirm("Delete this schedule? Existing chats and running tasks will be kept.")) return;
  if (action === "run" && !confirm("Run the saved prompt once now? This counts towards any run limit. Unsaved changes won’t be included.")) return;
  const path = job && "schedules/" + job.id + "?revision=" + job.revision;
  active.saving = true;
  $("scheduleError").textContent = "";
  try {
    if (action === "delete") await api(path, undefined, "DELETE");
    else if (action === "toggle") await api(path, { paused: !job.paused }, "PATCH");
    else if (action === "run") await api("schedules/" + job.id + "/runs?revision=" + job.revision, {});
    else {
      const plan = planFromForm(active);
      const agent = plan.run_target || plan.target;
      if (agent && !confirmMode(agent, job?.run_target || job?.target)) return;
      const saved = await api(path || "schedules", plan, job ? "PUT" : "POST");
      if (!saved?.id) throw Error("Update the ACE host to use schedules.");
      if (!job) {
        collapsed = false;
      }
    }
    if (active === session) dialog.close();
    await loadSchedules();
  } catch (error) {
    if (active === session) $("scheduleError").textContent = error.message;
    else notify(error.message);
  } finally {
    active.saving = false;
  }
}

export function initSchedules(request, open, notice, refresh, current) {
  getCurrent = current;
  api = request;
  select = open;
  notify = notice;
  onChange = refresh;
  $("addSchedule").disabled = !loaded;
  $("history")?.addEventListener("ace-sidebar-section", (event) => {
    if (event.detail === "schedules" && collapsed) {
      collapsed = false;
      render();
    }
  });
  $("scheduleToggle").onclick = () => {
    collapsed = !collapsed;
    render();
  };
  $("addSchedule").onclick = () => editor();
  $("scheduleDestination").onchange = selectDestination;
  $("scheduleAgent").onchange = () => {
    const selected = session.agents[$("scheduleAgent").value];
    session.chosen = selected.inherit ? null : selected;
    destination();
  };
  $("scheduleMode").onchange = () => {
    const selected = session.agents[$("scheduleAgent").value];
    const target = { ...selected.target, mode: $("scheduleMode").value || null };
    session.chosen = { name: "Custom", target };
    selectDestination();
  };
  $("scheduleHistory").ontoggle = () => {
    if (dialog.open && session?.job && $("scheduleHistory").open) loadRuns();
  };
  $("scheduleOptions").addEventListener("invalid", () => { $("scheduleOptions").open = true; }, true);
  $("scheduleRun").onclick = () => change("run");
  $("scheduleKind").onchange = $("scheduleCron").oninput = timing;
  for (const preset of $("schedulePresets").children) preset.onclick = () => {
    $("scheduleCron").value = preset.dataset.cron;
    timing();
  };
  $("scheduleDelete").onclick = () => change("delete");
  $("schedulePause").onclick = () => change("toggle");
  form.onsubmit = (event) => {
    event.preventDefault();
    change("save");
  };
}
