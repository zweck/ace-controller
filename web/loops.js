import { confirmMode, display, jobModes, key, targetOf } from "./profiles.js";
import { api, canSetLoopTimeout, LOOP_PRESETS, setLoopTimeout, syncSavedLoopMenu } from "./chat.js";
import { activeWorkspaces, defaultWorkspacePath } from "./workspaces.js";

const $ = (id) => document.getElementById(id);
const library = $("loopLibrary");
const editor = $("loopForm");
const confirmation = $("loopConfirm");
const provider = $("loopProvider");
const workspace = $("loopWorkspaceChoice");
let configs = [];
let pending = null;
let loadSequence = 0;

const path = (item, action = "") => `loop-configs/${item.id}${action}?revision=${item.revision}`;
const summary = (cfg) => [
  LOOP_PRESETS[cfg.methodology].label,
  cfg.infinite ? "Infinite" : cfg.max_iterations === 1 ? "1 iteration" : `Up to ${cfg.max_iterations} iterations`,
  cfg.iteration_timeout_minutes && `${cfg.iteration_timeout_minutes} min per iteration`,
].filter(Boolean).join(" · ");

function showMessage(el, message) {
  el.textContent = message;
  el.hidden = !message;
}

function button(label, action, style = "") {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "btn " + style;
  btn.textContent = label;
  btn.onclick = action;
  return btn;
}

function renderLibrary() {
  const list = $("loopConfigs");
  list.replaceChildren();
  if (!configs.length) {
    const empty = document.createElement("div");
    empty.className = "glass-card empty-card";
    empty.innerHTML = '<h3 class="card-title">No saved configurations</h3><p class="card-sub">Choose a method, set limits and add a verification command. Save it for chat or run it here.</p>';
    list.append(empty);
  }
  for (const item of configs) {
    const cfg = item.config;
    const card = document.createElement("div");
    card.className = "glass-card loop-config";
    card.innerHTML = '<h3 class="card-title"></h3><p class="card-sub"></p><p class="card-sub line-clamp-2"></p><div class="btn-row"></div>';
    card.querySelector("h3").textContent = cfg.name;
    card.querySelector("p").textContent = summary(cfg);
    showMessage(card.querySelector(".line-clamp-2"), cfg.goal || cfg.verify_command);
    card.querySelector(".btn-row").append(
      button("Edit", () => edit(item)),
      button("Duplicate", () => edit(null, cfg)),
      button("Delete", () => confirmAction(item, true), "danger"),
      button("Run", () => confirmAction(item, false), "primary"),
    );
    list.append(card);
  }
  syncSavedLoopMenu(configs);
}

export async function loadLoopConfigs() {
  const seq = ++loadSequence;
  try {
    const items = await api("loop-configs");
    if (seq !== loadSequence) return;
    if (!Array.isArray(items)) throw Error("Update the ACE host to manage loop configurations.");
    configs = items;
    renderLibrary();
    $("loopLoadError").hidden = true;
  } catch (e) {
    if (seq !== loadSequence) return;
    $("loopLoadError").hidden = false;
    $("loopLoadError").querySelector("p").textContent = e.message;
  }
}

let loopAgents = [], supportsTargets = false, loopTarget;

export function setLoopProviders(catalog) {
  if (!catalog?.agents) return;
  supportsTargets = !!catalog.loop_targets;
  loopAgents = catalog.agents.filter((a) => a.installed && a.enabled && (supportsTargets || !a.launcher));
  const options = loopAgents.map((a) => new Option(a.label, key(a)));
  options.push(new Option("ACE Conductor (verify only)", "conductor"), new Option("Direct Shell", "shell"));
  provider.replaceChildren(...options);
  if (!editor.hidden && loopTarget) selectProvider(loopTarget);
}

function selectProvider(target) {
  loopTarget = targetOf(target);
  const value = key(target);
  if (![...provider.options].some((o) => o.value === value)) {
    provider.add(new Option(value + " (unavailable)", value));
  }
  provider.value = value;
  jobModes($("loopMode"), loopTarget, supportsTargets);
}

function changeProvider() {
  const a = loopAgents.find((a) => key(a) === provider.value);
  selectProvider(a ? { ...a, mode: supportsTargets ? a.suggested_mode || null : null } : { provider: provider.value });
}

function selectWorkspace(path = "") {
  const options = activeWorkspaces().map((w) => new Option(w.name, w.path));
  workspace.replaceChildren(new Option("Host default workspace", ""), ...options, new Option("Other folder…", "custom"));
  workspace.value = !path || options.some((o) => o.value === path) ? path : "custom";
  $("loopWorkspace").value = path;
  workspace.onchange();
}

function showView(view) {
  for (const el of [library, editor, confirmation]) el.hidden = view !== el;
  $("panelBody").scrollTop = 0;
  const error = view.querySelector(".loop-error");
  if (error) showMessage(error, "");
  showMessage($("loopFeedback"), "");
}

function closeForm(message = "") {
  pending = null;
  showView(library);
  showMessage($("loopFeedback"), message);
  $("newLoopConfig").focus({ preventScroll: true });
}

function updateLimits() {
  const infinite = $("loopInfinite").checked;
  $("loopMaxIter").disabled = infinite;
  $("loopLimitHint").textContent = infinite
    ? "Repeats until stopped or the consecutive failure limit is reached."
    : "Stops on success, at the iteration cap or after consecutive failures reach the limit.";
}

function copyName(name) {
  for (let n = 1; ; n++) {
    const suffix = n === 1 ? " copy" : " copy " + n;
    const candidate = name.slice(0, 64 - suffix.length) + suffix;
    if (!configs.some((c) => c.config.name.toLowerCase() === candidate.toLowerCase())) return candidate;
  }
}

function edit(item, cfg = item?.config) {
  pending = item;
  editor.reset();
  selectWorkspace(cfg?.workspace_path);
  setLoopTimeout($("loopTimeout"), cfg?.iteration_timeout_minutes);
  $("loopFormTitle").textContent = item ? "Edit configuration" : "New configuration";
  if (cfg) {
    $("loopName").value = item ? cfg.name : copyName(cfg.name);
    $("loopGoal").value = cfg.goal;
    $("loopMethod").value = cfg.methodology;
    $("loopVerify").value = cfg.verify_command || "";
    selectProvider(cfg);
    $("loopInfinite").checked = cfg.infinite;
    $("loopMaxIter").value = cfg.max_iterations ?? 8;
    $("loopBreaker").value = cfg.breaker_threshold;
    $("loopCooldown").value = Math.max(2, cfg.cooldown_secs);
    $("loopReview").checked = cfg.adversarial_review;
  } else changeProvider();
  updateLimits();
  showView(editor);
  $("loopName").focus({ preventScroll: true });
}

function readConfig() {
  return {
    name: $("loopName").value.trim(),
    goal: $("loopGoal").value.trim(),
    workspace_path: workspace.value === "custom" ? $("loopWorkspace").value.trim() : workspace.value,
    ...loopTarget,
    methodology: $("loopMethod").value,
    verify_command: $("loopVerify").value.trim() || null,
    infinite: $("loopInfinite").checked,
    max_iterations: $("loopInfinite").checked ? null : $("loopMaxIter").valueAsNumber,
    iteration_timeout_minutes: Number($("loopTimeout").value) || null,
    breaker_threshold: $("loopBreaker").valueAsNumber,
    cooldown_secs: $("loopCooldown").valueAsNumber,
    adversarial_review: $("loopReview").checked,
    context_hygiene_pct: pending?.config.context_hygiene_pct ?? 65,
    isolate_worktree: pending?.config.isolate_worktree ?? false,
  };
}

function confirmAction(item, deleting) {
  pending = item;
  const cfg = item.config;
  const action = $("loopConfirmAction");
  action.className = deleting ? "btn danger" : "btn primary";
  action.textContent = deleting ? "Delete" : "Start loop";
  $("loopConfirmTitle").textContent = deleting ? `Delete “${cfg.name}”?` : `Run “${cfg.name}”`;
  $("loopRunFields").hidden = deleting;
  $("loopRunGoal").disabled = deleting;
  $("loopRunGoal").value = cfg.goal;
  const label = display(cfg);
  $("loopConfirmDetails").textContent = deleting
    ? "Existing chats, active runs and history will stay unchanged."
    : [summary(cfg), label, cfg.workspace_path || defaultWorkspacePath() || "Host default workspace",
       `Stop after ${cfg.breaker_threshold} consecutive failures · ${cfg.cooldown_secs}s delay`,
       cfg.adversarial_review ? "Adversarial review on" : "Adversarial review off"].join("\n");
  $("loopRunVerify").textContent = cfg.verify_command
    ? "The host will run this command after each iteration\n" + cfg.verify_command
    : "No verification command";
  showView(confirmation);
  confirmation.querySelector("[data-cancel]").focus({ preventScroll: true });
}

function submit(form, send) {
  form.querySelector("[data-cancel]").onclick = () => closeForm();
  form.onsubmit = async (e) => {
    e.preventDefault();
    if (form.inert) return;
    const error = form.querySelector(".loop-error");
    showMessage(error, "");
    form.inert = true;
    try {
      await send();
    } catch (e) {
      showMessage(error, e.message);
      error.scrollIntoView({ block: "nearest" });
    } finally {
      form.inert = false;
    }
  };
}

export function initLoopConfigs(refreshRuns) {
  for (const [value, { label }] of Object.entries(LOOP_PRESETS)) {
    $("loopMethod").add(new Option(label, value));
  }
  provider.onchange = changeProvider;
  $("loopMode").onchange = () => selectProvider({ ...loopTarget, mode: $("loopMode").value || null });
  $("loopInfinite").onchange = updateLimits;
  workspace.onchange = () => {
    const custom = workspace.value === "custom";
    $("loopWorkspace").hidden = !custom;
    $("loopWorkspace").disabled = !custom;
  };
  $("newLoopConfig").onclick = () => edit(null);
  $("retryLoopConfigs").onclick = loadLoopConfigs;
  submit(editor, async () => {
    const cfg = readConfig();
    if (!cfg.name) throw Error("Enter a configuration name.");
    if (workspace.value === "custom" && !cfg.workspace_path) throw Error("Enter a workspace path.");
    if (!canSetLoopTimeout(cfg.iteration_timeout_minutes)) throw Error("Update the ACE host to set a time limit per iteration.");
    if (!confirmMode(cfg, pending?.config)) return;
    const saved = await api(pending ? path(pending) : "loop-configs", cfg, pending ? "PUT" : "POST");
    if (!saved?.id) throw Error("Update the ACE host to save configurations.");
    if ((saved.config.mode || null) !== cfg.mode) throw Error("Update the ACE host to save this mode.");
    closeForm(`Saved “${saved.config.name}”.`);
    await loadLoopConfigs();
  });
  submit(confirmation, async () => {
    const name = pending.config.name;
    if ($("loopRunFields").hidden) {
      await api(path(pending), undefined, "DELETE");
      closeForm(`Deleted “${name}”.`);
      await loadLoopConfigs();
    } else {
      const goal = $("loopRunGoal").value.trim();
      if (!goal) throw Error("Enter a goal for this run.");
      const run = await api(path(pending, "/run"), { goal });
      if (!run?.id) throw Error("The host could not confirm this run.");
      closeForm(`Started “${name}”.`);
      await refreshRuns();
    }
  });
}

export function copyLoopRun(cfg) {
  if (!library.hidden) edit(null, cfg);
}
