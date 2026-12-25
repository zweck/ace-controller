import { storage as localStorage } from "./web-link.js";
import { closeComposerSheet } from "./panel.js";
import { icon } from "./icons.js";
import { cacheClearGroup, cacheGet, cacheSet } from "./cache.js";

const $ = (id) => document.getElementById(id);
const names = {
  codex: "Codex",
  claude_code: "Claude",
  open_code: "OpenCode",
  gemini_cli: "Gemini",
  aider: "Aider",
  pi: "Pi",
  grok: "Grok",
  antigravity: "Antigravity",
  hermes: "Hermes",
  copilot: "Copilot",
  muse: "Muse Code",
};
export const key = (t) => (t.launcher ? "@" + t.launcher : t.provider);
let agents = [],
  profiles = [],
  api,
  apply,
  selection,
  applySubagent = null,
  subagentSelection = () => null,
  customModelFor = "chat",
  onVisualChange = null,
  onReauth = null,
  currentModelIds = [],
  currentModelFixed = false;
const models = new Map();
const resolvedModels = new Map(); // key(a) -> string[] for cross-provider search
const levels = new Map();
const agyVariants = new Map(); // launcher -> model -> thinking level -> exact CLI ID

// Keep real agy IDs in chats and profiles, including when talking to an older host.
// Only the picker and labels split the ID into its model and thinking controls.
function groupAntigravity(t, ids) {
  const variants = new Map();
  const list = new Set();
  const order = agent(t).efforts;
  for (const id of ids) {
    const dash = id.lastIndexOf("-");
    const level = id.slice(dash + 1);
    if (dash < 1 || !order.includes(level)) {
      list.add(id);
      continue;
    }
    const model = id.slice(0, dash);
    list.add(model);
    if (!variants.has(model)) variants.set(model, new Map());
    variants.get(model).set(level, id);
  }
  agyVariants.set(key(t), variants);
  levels.set(key(t), Object.fromEntries([...list].map((model) => [
    model, order.filter((level) => variants.get(model)?.has(level)),
  ])));
  return [...list];
}

function pickerTarget(t) {
  if (t?.provider !== "antigravity" || !t.model) return t;
  const parts = t.model.match(/^(.+)-(none|low|medium|high|xhigh|max)$/);
  if (!parts) return t;
  const [, model, level] = parts;
  const variants = agyVariants.get(key(t))?.get(model);
  if (!variants?.has(level) && !/^(gemini|claude)-/.test(model)) return t;
  return { ...t, model, effort: t.effort || level };
}

function cliTarget(t) {
  if (t.provider !== "antigravity") return t;
  const choice = pickerTarget(t);
  const variants = agyVariants.get(key(t))?.get(choice.model);
  const id = variants?.get(choice.effort);
  return id ? { ...t, model: id, effort: null } : t;
}

function modelLabel(t, id) {
  if (t?.provider !== "antigravity" || !/^(gemini|claude)-/.test(id)) return id;
  return id.replace(/(\d+)-(\d+)$/, "$1.$2").split("-").filter(Boolean).map(titleCase).join(" ");
}

export function modelName(t) {
  return t.model ? modelLabel(t, pickerTarget(t).model) : "";
}

export function onTargetVisualChange(cb) {
  onVisualChange = cb;
}

export function onProviderReauth(cb) {
  onReauth = cb;
}

export const targetOf = (t) => ({
  provider: t.provider,
  model: t.model || null,
  launcher: t.launcher || null,
  mode: t.mode || null,
  effort: t.effort || null,
  swarm: !!t.swarm,
});
export const same = (a, b) => !!a && !!b && JSON.stringify(targetOf(a)) === JSON.stringify(targetOf(b));
const agent = (t) => t && agents.find((a) => key(a) === key(t));
export const available = (t) => !!agent(t)?.installed;
export const agentName = (t) =>
  t.launcher ? agent(t)?.label || t.launcher : names[t.provider] || t.provider;
export function display(t) {
  const { effort } = pickerTarget(t);
  return [
    agentName(t),
    modelName(t) || "Default",
    t.mode && modeName(t),
    effort && titleCase(effort),
    t.swarm && "Swarm",
  ]
    .filter(Boolean)
    .join(" · ");
}
const match = (t) => profiles.find((p) => same(p, t));

// Permission buttons are shortcuts, never new values in a saved target.
// A provider's "dontAsk" may deny requests or keep a workspace sandbox.
const permissionModes = {
  codex:       { ask: "on-request", full: "danger-full-access" },
  claude_code: { ask: "default", full: "bypassPermissions" },
  grok:        { ask: "default", full: "bypassPermissions" },
  antigravity: { ask: "default", full: "full-access" },
  open_code:   { ask: "build", full: "auto" },
  gemini_cli:  { ask: "default", full: "yolo" },
  aider:       { ask: "ask", full: "auto" },
  copilot:     { ask: "ask", full: "allow-all" },
  hermes:      { ask: "ask", full: "yolo" },
  muse:        { ask: "on-request", full: "yolo" },
  pi:          { full: "standard-tools" },
};
function shortcuts(t) {
  // Only the built-in Antigravity adapter has a permission channel.
  if (t.provider === "antigravity" && t.launcher) return {};
  return permissionModes[t.provider] || {};
}
const modeLabels = {
  "read-only": "Read only",
  "workspace-write": "Workspace",
  "auto-review": "Auto-review",
  acceptEdits: "Auto-edit",
  "accept-edits": "Auto-edit",
  auto_edit: "Auto-edit",
  "allow-tools": "Allow tools",
  "no-tools": "No tools",
  never: "No prompts (sandboxed)",
};
const titleCase = (s) => (s === "xhigh" ? "Extra high" : s[0].toUpperCase() + s.slice(1));
export function modeName(t) {
  if (!t.mode) return "CLI default";
  if (t.provider === "custom") return t.mode;
  if (t.mode === shortcuts(t).full) return "Don’t ask";
  if (t.mode === shortcuts(t).ask) return "Ask";
  if (t.provider === "antigravity" && !t.launcher) {
    if (t.mode === "auto") return "Auto (sandboxed)";
    if (t.mode === "native-auto") return "Native Auto";
  }
  if (t.mode === "dontAsk") return t.provider === "codex" ? "Workspace only" : "Deny prompts";
  return modeLabels[t.mode] || titleCase(t.mode);
}
const broad = (t) =>
  (!!t.mode && t.mode === shortcuts(t).full) ||
  (t.provider === "antigravity" && !t.launcher && t.mode === "native-auto") ||
  t.mode === "yolo" || t.mode === "allow-tools";

function swarmShort(t) {
  const kind = agent(t)?.swarm_support;
  if (kind === "fleet") return "Copilot Fleet parallel subagents · higher usage";
  if (kind === "native") return "Host-configured parallel agent options · higher usage";
  return "Request parallel subagent delegation · higher usage";
}

function swarmHint(t) {
  const kind = agent(t)?.swarm_support;
  const lead =
    kind === "fleet"
      ? "Use Copilot Fleet to run parallel subagents."
      : kind === "native"
        ? "Use the host-configured parallel agent options."
        : "Ask this provider to delegate independent tasks to subagents. Actual delegation depends on its tools and settings.";
  return (
    lead +
    " This can increase usage." +
    (t.provider === "codex" ? " Codex keeps a local session for subagents." : "")
  );
}

function modeHint(t) {
  if (t.provider === "custom") return "This provider controls its own permissions.";
  if (t.mode && t.mode === shortcuts(t).full) {
    if (t.provider === "antigravity")
      return "Full access. ACE chooses Allow once for eligible files and commands, even outside the workspace. Host rules still apply.";
    if (t.provider === "codex")
      return "Full access. Codex can edit files and run commands outside the workspace without its sandbox or approval prompts.";
    if (t.provider === "muse")
      return "Full access. Muse trusts this workspace for the run and disables its sandbox and approvals.";
    if (t.provider === "pi")
      return "Full access to Pi’s standard file and shell tools. Pi has no approval prompts.";
    if (t.provider === "aider")
      return "Full access. Aider answers yes to confirmations. Automatic commits stay off.";
    return "Full access. The agent can change files and run commands without asking, subject to host rules.";
  }
  if (t.mode && t.mode === shortcuts(t).ask) {
    if (t.provider === "antigravity") return "Review requests from Antigravity on a paired device.";
    if (t.provider === "aider") return "Aider answers questions without editing files.";
    return "Uses the provider’s review rules. Actions that need a prompt may be blocked in ACE.";
  }
  if (t.provider === "pi") return "Pi has no Ask mode. Use Advanced to limit its tools.";
  if (t.provider === "antigravity" && !t.launcher) {
    if (t.mode === "native-auto") return "Antigravity decides which actions to allow, including edits outside the workspace.";
    if (t.mode === "auto") return "Commands may need approval.";
  }
  if (t.mode === "dontAsk")
    return t.provider === "codex"
      ? "Codex can edit and run commands inside the workspace sandbox without prompting."
      : "Actions that need approval are denied.";
  if (["acceptEdits", "accept-edits", "auto_edit"].includes(t.mode))
    return "Edits are automatic. Other actions may need approval.";
  if (broad(t)) return "Approves tool use automatically, including commands.";
  return "Uses the provider’s configured rules.";
}

const pref = (a) => "ace.settings." + key(a);
function preferred(a, fallback) {
  const saved = JSON.parse(localStorage.getItem(pref(a)) || "null");
  const base = saved || fallback || {};
  const t = targetOf({ ...base, mode: a.suggested_mode, provider: a.provider, launcher: a.launcher });
  if (t.mode && !a.modes.includes(t.mode)) t.mode = null;
  t.swarm = false;
  if (a.model_selection === false) t.model = null;
  if (!a.efforts.includes(t.effort)) t.effort = null;
  return t;
}
export function remember(t) {
  const { mode: _mode, ...rest } = targetOf(t);
  localStorage.setItem(pref(t), JSON.stringify(rest));
  localStorage.setItem("ace.target", JSON.stringify(rest));
}
function efforts(t) {
  if (t.provider === "open_code" && (!t.model?.includes("/") || t.model.includes("#"))) return [];
  return levels.get(key(t))?.[t.model] || agent(t)?.efforts || [];
}
function withModel(t, model) {
  const next = { ...pickerTarget(t), model: model || null };
  if (t.provider === "antigravity" && pickerTarget(next).model !== next.model)
    return { ...next, effort: null };
  const ids = efforts(next);
  if (!ids.includes(next.effort)) {
    next.effort = agyVariants.get(key(t))?.has(model)
      ? (ids.includes("medium") ? "medium" : ids[0])
      : null;
  }
  return next;
}
function fillEffort(select, t, profile = false) {
  if (!select) return;
  const ids = efforts(t);
  const empty = !ids.length
    ? t.provider === "open_code" ? "Pick model" : "CLI managed"
    : profile ? "CLI default" : "Default";
  const required = agyVariants.get(key(t))?.has(t.model);
  select.replaceChildren(...(required ? [] : [new Option(empty, "")]), ...ids.map((id) => new Option(titleCase(id), id)));
  if (t.effort && !ids.includes(t.effort) && !required) select.add(new Option(titleCase(t.effort), t.effort));
  select.value = t.effort || "";
  select.disabled = !ids.length;
  select.title = !ids.length ? empty : "Thinking effort for the next message";
}
function choices(t, profile = false) {
  const prefix = profile ? "profile" : "chat";
  permissionPicker($(prefix + "Mode"), t);
  fillEffort($(prefix + "Effort"), t, profile);
}

// All four editors use the same native select and change handler. This keeps
// confirmations, cancellation and saved job IDs identical on either path.
function permissionPicker(select, t, supported = true) {
  const field = select.parentElement;
  if (!field.querySelector(".permission-heading")) field.prepend($("permissionChoices").content.cloneNode(true));
  const toggle = field.querySelector(".permission-advanced");
  const buttons = field.querySelector(".permission-options");
  const hint = field.querySelector("p");
  const ids = supported ? agent(t)?.modes || [] : [];
  const modes = shortcuts(t);
  const simple = Object.values(modes).some((mode) => ids.includes(mode));
  // An unavailable saved choice must survive unrelated edits.
  const opts = new Set([...ids, ...(t.mode ? [t.mode] : [])]);
  select.replaceChildren(new Option("CLI default", ""), ...Array.from(opts, (mode) =>
    new Option(modeName({ ...t, mode }), mode)));
  select.value = t.mode || "";
  select.disabled = !ids.length;
  select.title = modeHint(t);
  select.classList.toggle("permissive", broad(t));
  select.setAttribute("aria-describedby", hint.id);
  for (const button of buttons.children) {
    const mode = modes[button.dataset.permission];
    button.disabled = !ids.includes(mode);
    button.title = button.disabled
      ? (mode ? "Unavailable on this host" : "This provider has no approval mode")
      : modeHint({ ...t, mode });
    button.setAttribute("aria-pressed", String(!!mode && mode === t.mode));
    button.setAttribute("aria-describedby", hint.id);
    button.onclick = () => {
      if (button.disabled || select.value === mode) return;
      select.value = mode;
      select.dispatchEvent(new Event("change", { bubbles: true }));
    };
  }
  function expand(open) {
    toggle.setAttribute("aria-expanded", String(open));
    toggle.textContent = open ? "Simple" : "Advanced";
    buttons.hidden = open || !simple;
    select.hidden = !buttons.hidden;
    const extra = !t.mode || !Object.values(modes).includes(t.mode);
    const label = !buttons.hidden && extra ? modeName(t) + " · " : "";
    hint.textContent = label + modeHint(t);
  }
  toggle.hidden = !simple;
  toggle.setAttribute("aria-controls", select.id);
  toggle.onclick = () => expand(select.hidden);
  expand(simple && field.dataset.agent === key(t) && toggle.getAttribute("aria-expanded") === "true");
  field.dataset.agent = key(t);
}

export function jobModes(select, target, supported = true) {
  permissionPicker(select, target, supported);
  select.parentElement.hidden = select.disabled && !target.mode;
}

function shortModel(model) {
  if (!model) return "";
  const seg = model.includes("/") ? model.split("/").pop() : model;
  return seg.length > 16 ? seg.slice(0, 15) + "…" : seg;
}

function shortMinutes(mins) {
  const m = Math.max(1, Math.min(120, Math.round(Number(mins) || 30)));
  if (m >= 60 && m % 60 === 0) return m / 60 + "h";
  return m + "m";
}

let lastAssumedIntent = null;
export function syncComposerSummary(
  t,
  autoCheckEnabled = true,
  assumedIntent = undefined,
  subagentTarget = undefined,
) {
  if (assumedIntent !== undefined) lastAssumedIntent = assumedIntent;
  const effectiveAssumed = assumedIntent === undefined ? lastAssumedIntent : assumedIntent;
  const effectiveSubagent = subagentTarget === undefined ? subagentSelection?.() || null : subagentTarget;
  const btn = $("composerOptionsBtn");
  const host = $("composerSummary");
  if (!btn || !host) return;
  const info = t ? agent(t) : null;
  const isPermissive = !!t && broad(t);
  const isSwarm = !!t?.swarm;
  const isAssumed = !!effectiveAssumed?.enabled;
  const tokens = [];

  if (isPermissive) tokens.push({ text: "⚠ " + modeName(t), cls: "warn" });
  if (isSwarm) tokens.push({ text: "Swarm", cls: "swarm" });
  if (isAssumed) tokens.push({ text: "Auto " + shortMinutes(effectiveAssumed.timeout_minutes), cls: "assumed" });
  if (t?.model && !match(t)) tokens.push({ text: shortModel(modelName(t)), cls: "model" });
  const effort = pickerTarget(t)?.effort;
  if (effort) tokens.push({ text: titleCase(effort), cls: "effort" });
  if (effectiveSubagent) {
    const subProfile = match(effectiveSubagent);
    const subTag = subProfile
      ? subProfile.name
      : shortModel(modelName(effectiveSubagent)) || agentName(effectiveSubagent);
    tokens.push({ text: "Sub · " + subTag, cls: "subagent" });
  }
  if (t?.mode && !isPermissive && t.mode !== info?.suggested_mode)
    tokens.push({ text: modeName(t), cls: "mode" });
  if (!autoCheckEnabled) tokens.push({ text: "No check", cls: "muted" });

  btn.classList.toggle("has-warn", isPermissive);
  btn.classList.toggle("has-swarm", isSwarm);
  btn.classList.toggle("has-custom", tokens.length > 0);
  btn.title = t
    ? "Model settings · " +
      display(t) +
      (effectiveSubagent ? " · Subagent: " + display(effectiveSubagent) : "") +
      (autoCheckEnabled ? "" : " · Auto-check off") +
      (isAssumed ? " · Assumed intent (" + shortMinutes(effectiveAssumed.timeout_minutes) + ")" : "")
    : "Model settings";

  host.hidden = !tokens.length;
  if (!tokens.length) {
    host.replaceChildren();
  } else {
    host.replaceChildren(
      ...tokens.slice(0, 3).map((tok, i) => {
        const span = document.createElement("span");
        span.className = "sum-chip " + tok.cls + (i >= 2 ? " sum-extra" : "");
        span.textContent = tok.text;
        return span;
      }),
    );
  }

  if (t) {
    const profile = match(t);
    $("composerSheetSub").textContent = profile
      ? "Profile · " + profile.name
      : agentName(t) + " · Next message";
    $("chatSwarmSub").textContent = swarmShort(t);
  } else {
    $("composerSheetSub").textContent = "Next message settings";
  }
  onVisualChange?.(t);
}

// Copy the reviewed settings. Changing a profile later must not change a saved job.
export function scheduleAgents(current) {
  const choices = [];
  if (current) choices.push({ name: "Current settings", target: targetOf(current) });
  for (const p of profiles.filter(available)) choices.push({ name: p.name, target: targetOf(p) });
  for (const a of agents.filter(available)) choices.push({ name: agentName(a), target: preferred(a) });
  return choices;
}

export function initialTarget() {
  const saved = JSON.parse(localStorage.getItem("ace.target") || "null");
  const profile = profiles.find((p) => p.is_default && available(p));
  if (profile) return targetOf(profile);
  const first =
    (available(saved) && agent(saved)) ||
    agents.find((a) => a.installed && a.provider === "codex") ||
    agents.find((a) => a.installed);
  return first
    ? preferred(first, available(saved) ? saved : null)
    : null;
}
function option(a, label, value) {
  const opt = new Option(label, value);
  opt.disabled = !available(a);
  return opt;
}
function renderAgents() {
  const options = agents.map((a) => {
    const opt = option(a, agentName(a) + (a.installed ? "" : " · unavailable"), key(a));
    if (a.provider !== "codex" || a.launcher) return opt;
    const group = document.createElement("optgroup");
    group.label = "OpenAI · ChatGPT";
    group.append(opt);
    return group;
  });
  $("profileAgent").replaceChildren(...options.map((o) => o.cloneNode(true)));
  if (profiles.length) {
    const group = document.createElement("optgroup");
    group.label = "Profiles";
    for (const p of profiles) group.append(option(p, p.name + (p.is_default ? " ★" : ""), "#" + p.name));
    options.unshift(group);
  }
  $("chatAgent").replaceChildren(...options);
  const sub = $("subagentAgent");
  if (sub) {
    sub.replaceChildren(new Option("Same as orchestrator", ""), ...options.map((o) => o.cloneNode(true)));
  }
}
export function setProviders(data) {
  for (const path of models.keys()) if (path.startsWith("providers/custom/")) models.delete(path);
  for (const k of resolvedModels.keys()) if (k.startsWith("@")) resolvedModels.delete(k);
  $("providersList").replaceChildren(
    ...data.agents.map((a) => {
      const row = document.createElement("label");
      row.className = "toggle-line provider-row";
      const lead = document.createElement("span");
      lead.className = "provider-lead";
      const dot = document.createElement("i");
      dot.className = "prov-dot" + (a.installed ? "" : " missing");
      dot.dataset.provider = a.provider;
      const title = document.createElement("span");
      title.className = "provider-name";
      title.textContent = a.label;
      lead.append(dot, title);
      if (a.launcher) {
        const tag = document.createElement("em");
        tag.className = "custom-tag";
        tag.textContent = "Custom";
        lead.append(tag);
      }
      row.append(lead);
      if (a.installed) {
        const right = document.createElement("div");
        right.className = "provider-actions";
        const reauth = document.createElement("button");
        reauth.type = "button";
        reauth.className = "reauth-btn";
        reauth.innerHTML = icon("key") + "<span>Re-auth</span>";
        reauth.title = "Sign in or re-authenticate " + a.label;
        reauth.setAttribute("aria-label", "Re-authenticate " + a.label);
        reauth.onclick = (e) => {
          e.preventDefault();
          e.stopPropagation();
          onReauth?.(a.provider, a.launcher || null, reauth);
        };
        const toggle = document.createElement("input");
        toggle.className = "ace-switch";
        toggle.type = "checkbox";
        toggle.checked = a.enabled;
        toggle.onchange = async () => {
          toggle.disabled = true;
          $("providerIssue").textContent = "";
          try {
            await api(
              "catalog",
              { provider: a.provider, launcher: a.launcher, enabled: toggle.checked },
              "PATCH",
            );
          } catch (e) {
            toggle.checked = !toggle.checked;
            $("providerIssue").textContent = e.message;
          } finally {
            toggle.disabled = false;
          }
        };
        right.append(reauth, toggle);
        row.append(right);
      } else {
        const missing = document.createElement("small");
        missing.className = "missing-pill";
        missing.textContent = (a.binary || "CLI") + " not found";
        row.append(missing);
      }
      return row;
    }),
  );
  agents = data.agents.filter((a) => a.enabled);
  profiles = data.profiles;
  const editing = $("profileDialog").open && $("profileAgent").value;
  renderAgents();
  if (editing) $("profileAgent").value = editing;
}
const MODELS_TTL_MS = 30 * 60 * 1000;
function applyModelsResult(t, result) {
  let list = Array.isArray(result) ? result : result?.models || [];
  if (result && !Array.isArray(result) && result.efforts) levels.set(key(t), result.efforts);
  if (t.provider === "antigravity") list = groupAntigravity(t, list);
  resolvedModels.set(key(t), list);
  return list;
}
function fetchModelsRemote(t, path) {
  return api(path).then((result) => {
    const list = applyModelsResult(t, result);
    if (list.length && t.provider !== "custom") {
      cacheSet("models:" + path, { result, savedAt: Date.now() }, { group: "models", maxGroupItems: 24 });
    }
    return list;
  });
}
function getModels(t) {
  if (!available(t)) return Promise.resolve([]);
  const path =
    "providers/" +
    t.provider +
    "/models?details=true" +
    (t.launcher ? "&launcher=" + encodeURIComponent(t.launcher) : "");
  if (!models.has(path)) {
    const job = (async () => {
      if (t.provider !== "custom") {
        const cached = await cacheGet("models:" + path);
        if (cached?.result) {
          const list = applyModelsResult(t, cached.result);
          if (Date.now() - (cached.savedAt || 0) >= MODELS_TTL_MS) {
            fetchModelsRemote(t, path).catch(() => {});
          }
          return list;
        }
      }
      return fetchModelsRemote(t, path);
    })().catch(() => {
      models.delete(path);
      return [];
    });
    models.set(path, job);
  }
  return models.get(path);
}
function setModelPickerOpen(open) {
  const panel = $("modelPickerPanel");
  const trigger = $("chatModelTrigger");
  if (!panel || !trigger) return;
  const allow = open && !trigger.disabled;
  panel.dataset.open = String(allow);
  panel.inert = !allow;
  trigger.setAttribute("aria-expanded", String(allow));
  if (allow) {
    const search = $("modelSearchInput");
    if (search) {
      search.value = "";
      renderModelList(selection(), currentModelIds, currentModelFixed, "");
      if (!matchMedia("(pointer: coarse)").matches) {
        requestAnimationFrame(() => search.focus());
      }
    }
  }
}

function updateTargetPill(t) {
  const provEl = $("chatTargetProvider");
  const dotEl = $("chatTargetDot");
  const pickerDot = $("chatPickerDot");
  const pickerProv = $("chatPickerProvider");
  if (!t) {
    if (provEl) provEl.textContent = "No agent";
    if (pickerProv) pickerProv.textContent = "No agent";
    return;
  }
  const profile = match(t);
  const name = profile ? profile.name : agentName(t);
  if (provEl) provEl.textContent = name;
  if (dotEl) dotEl.dataset.provider = t.provider;
  if (pickerDot) pickerDot.dataset.provider = t.provider;
  if (pickerProv) pickerProv.textContent = name;
}

function renderProviderChips(t, filter = "") {
  const strip = $("providerChipStrip");
  if (!strip) return;
  const q = filter.trim().toLowerCase();
  const activeProfile = t ? match(t) : null;
  const activeKey = t ? key(t) : "";

  const installedAgents = agents.filter((a) => a.installed);
  const installedProfiles = profiles.filter((p) => available(p));

  const matchingAgents = q
    ? installedAgents.filter((a) => (agentName(a) + " " + a.provider + " " + (a.launcher || "")).toLowerCase().includes(q))
    : installedAgents;
  const matchingProfiles = q
    ? installedProfiles.filter((p) => (p.name + " " + agentName(p)).toLowerCase().includes(q))
    : installedProfiles;

  // If user is searching for a model name (no provider name matched), keep all installed providers visible
  const showAgents = matchingAgents.length || !q ? matchingAgents : installedAgents;
  const showProfiles = matchingProfiles;

  const nodes = [];
  for (const p of showProfiles) {
    const selected = activeProfile?.name === p.name;
    const chip = document.createElement("button");
    chip.type = "button";
    chip.role = "option";
    chip.className = "prov-chip prov-chip-profile" + (selected ? " selected" : "");
    chip.dataset.targetValue = "#" + p.name;
    chip.setAttribute("aria-selected", String(selected));
    const dot = document.createElement("i");
    dot.className = "prov-dot";
    dot.dataset.provider = p.provider;
    const label = document.createElement("span");
    label.textContent = (p.is_default ? "★ " : "") + p.name;
    chip.append(dot, label);
    chip.onclick = () => {
      apply(targetOf(p));
      setModelPickerOpen(false);
    };
    nodes.push(chip);
  }

  for (const a of showAgents) {
    const selected = !activeProfile && activeKey === key(a);
    const chip = document.createElement("button");
    chip.type = "button";
    chip.role = "option";
    chip.className = "prov-chip" + (selected ? " selected" : "");
    chip.dataset.targetValue = key(a);
    chip.setAttribute("aria-selected", String(selected));
    const dot = document.createElement("i");
    dot.className = "prov-dot";
    dot.dataset.provider = a.provider;
    const label = document.createElement("span");
    label.textContent = agentName(a);
    chip.append(dot, label);
    chip.onclick = () => {
      const search = $("modelSearchInput");
      if (search && q && agentName(a).toLowerCase().includes(q)) search.value = "";
      // Reopening the current provider to change models keeps the selected mode.
      if (!selected) apply(preferred(a));
    };
    nodes.push(chip);
  }

  strip.hidden = !nodes.length;
  strip.replaceChildren(...nodes);
}

function renderModelList(t, ids, fixed, filter = "") {
  const listEl = $("modelPickerList");
  const labelEl = $("chatModelLabel");
  const trigger = $("chatModelTrigger");
  if (!listEl || !labelEl || !trigger) return;

  updateTargetPill(t);
  renderProviderChips(t, filter);

  const active = pickerTarget(t)?.model || "";
  const label = active && modelLabel(t, active);
  labelEl.textContent = fixed && !active ? "Fixed" : active ? shortModel(label) : "Default";
  labelEl.title = label || "Use the agent’s configured default";
  trigger.disabled = !t || $("chatAgent").disabled;
  if (!t) {
    $("modelPickerPanel").dataset.open = "false";
    $("modelPickerPanel").inert = true;
    trigger.setAttribute("aria-expanded", "false");
  }

  const allIds = Array.from(new Set([...ids, ...(active ? [active] : [])]));
  const q = filter.trim().toLowerCase();
  const filtered = q ? allIds.filter((m) => m.toLowerCase().includes(q) || modelLabel(t, m).toLowerCase().includes(q)) : allIds;

  const makeRow = (id, primary, secondary, isSelected, onPick = null) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.role = "option";
    btn.className = "model-opt" + (isSelected ? " selected" : "");
    btn.dataset.model = id;
    btn.setAttribute("aria-selected", String(isSelected));
    const copy = document.createElement("span");
    copy.className = "model-opt-copy";
    const strong = document.createElement("strong");
    strong.textContent = primary;
    copy.append(strong);
    if (secondary) {
      const small = document.createElement("small");
      small.textContent = secondary;
      copy.append(small);
    }
    btn.append(copy);
    if (isSelected) {
      const chk = document.createElement("span");
      chk.className = "model-opt-check";
      chk.innerHTML = icon("check");
      btn.append(chk);
    }
    btn.onclick = () => {
      setModelPickerOpen(false);
      if (onPick) onPick();
      else apply(withModel(selection(), id));
    };
    return btn;
  };

  const nodes = [];
  if (fixed) {
    const note = document.createElement("div");
    note.className = "model-fixed-note";
    note.textContent = "Model is fixed by this provider. Switch provider above to change models.";
    nodes.push(note);
  } else {
    if (!q || "default".includes(q)) {
      nodes.push(makeRow("", "Default", "Provider configured default", !active));
    }

    // Group provider/model entries cleanly (e.g. OpenCode catalogs)
    const grouped = new Map();
    for (const id of filtered) {
      const slash = id.indexOf("/");
      const group = slash > 0 ? id.slice(0, slash) : "";
      if (!grouped.has(group)) grouped.set(group, []);
      grouped.get(group).push(id);
    }
    const hasGroups = grouped.size > 1 || (grouped.size === 1 && !grouped.has(""));

    for (const [group, items] of grouped.entries()) {
      if (hasGroups && group) {
        const head = document.createElement("div");
        head.className = "model-group-head";
        head.textContent = group;
        nodes.push(head);
      }
      for (const id of items) {
        const slash = id.indexOf("/");
        const short = slash > 0 ? id.slice(slash + 1) : id;
        nodes.push(makeRow(id, modelLabel(t, short), slash > 0 ? id : "", active === id));
      }
    }

    // Cross-provider model matches when searching across cached provider catalogs
    if (q) {
      const currentKey = t ? key(t) : "";
      const otherHits = [];
      for (const a of agents) {
        if (!a.installed || a.model_selection === false || key(a) === currentKey) continue;
        const cached = resolvedModels.get(key(a)) || [];
        for (const id of cached) {
          if (id.toLowerCase().includes(q) || (agentName(a) + " " + modelLabel(a, id)).toLowerCase().includes(q)) {
            otherHits.push({ a, id });
          }
        }
      }
      if (otherHits.length) {
        const head = document.createElement("div");
        head.className = "model-group-head";
        head.textContent = "Other providers";
        nodes.push(head);
        for (const { a, id } of otherHits.slice(0, 12)) {
          const slash = id.indexOf("/");
          const short = slash > 0 ? id.slice(slash + 1) : id;
          nodes.push(
            makeRow(id, modelLabel(a, short), agentName(a) + " · " + id, false, () => apply(withModel(preferred(a), id))),
          );
        }
      }
    }

    const trimmed = filter.trim();
    if (trimmed && !allIds.includes(trimmed)) {
      const customUse = makeRow(trimmed, `Use "${trimmed}"`, "Custom model ID", false);
      customUse.classList.add("model-opt-custom");
      nodes.push(customUse);
    } else {
      const customBtn = document.createElement("button");
      customBtn.type = "button";
      customBtn.className = "model-opt model-opt-custom";
      customBtn.innerHTML =
        '<span class="model-opt-copy"><strong>Custom model ID…</strong><small>Enter any model identifier</small></span>' +
        icon("chevronRight");
      customBtn.onclick = () => {
        setModelPickerOpen(false);
        customModelFor = "chat";
        $("modelId").value = active;
        closeComposerSheet({ restoreFocus: false });
        $("modelDialog").showModal();
      };
      nodes.push(customBtn);
    }
  }

  listEl.replaceChildren(...nodes);
}

let revision = 0;
export async function showTarget(t) {
  const seq = ++revision;
  $("chatSwarm").hidden = !agent(t)?.swarm_support && !t?.swarm;
  if (!t) {
    currentModelIds = [];
    currentModelFixed = true;
    renderModelList(null, [], true);
    syncComposerSummary(null, $("autoCheck").getAttribute("aria-checked") === "true");
    return;
  }
  $("chatSwarm").setAttribute("aria-checked", String(!!t.swarm));
  $("chatSwarm").title = swarmHint(t);
  choices(pickerTarget(t));
  const profile = match(t);
  const selected = profile ? "#" + profile.name : key(t);
  if (!agent(t) && !profile && !Array.from($("chatAgent").options).some((o) => o.value === selected))
    $("chatAgent").add(option(t, agentName(t) + " · unavailable", selected));
  $("chatAgent").value = selected;
  $("chatAgent").title = display(t);
  $("tune").classList.toggle("custom", !!(t.mode || t.effort || profile));
  $("tune").title = "Agent settings · " + display(t);
  $("composer").dataset.agent = t.provider;
  const model = $("chatModel");
  const fixed = agent(t)?.model_selection === false;
  currentModelFixed = fixed;
  model.dataset.fixed = String(fixed);
  model.disabled = fixed || $("turnOptions").disabled;
  function render(ids) {
    currentModelIds = ids;
    const active = pickerTarget(t).model;
    const opts = new Set([...ids, ...(active ? [active] : [])]);
    model.replaceChildren(
      new Option("Default", ""),
      ...Array.from(opts, (m) => new Option(modelLabel(t, m), m)),
      ...(fixed ? [] : [new Option("Custom…", "!custom")]),
    );
    model.value = active || "";
    model.title = modelName(t) || "Use the agent’s configured default";
    renderModelList(t, ids, fixed, $("modelSearchInput")?.value || "");
  }
  const cachedIds = resolvedModels.get(key(t));
  render(cachedIds || []);
  syncComposerSummary(t, $("autoCheck").getAttribute("aria-checked") === "true");
  if (cachedIds) return;
  const ids = await getModels(t);
  if (seq === revision) {
    render(ids);
    choices(pickerTarget(t));
    syncComposerSummary(t, $("autoCheck").getAttribute("aria-checked") === "true");
  }
}

let subagentRevision = 0;
export async function showSubagentTarget(sub, mainTarget = selection?.()) {
  const seq = ++subagentRevision;
  const agentEl = $("subagentAgent");
  const optsEl = $("subagentOptions");
  const hintEl = $("subagentSameHint");
  const modelEl = $("subagentModel");
  const effortEl = $("subagentEffort");
  const modeEl = $("subagentMode");
  if (!agentEl || !optsEl || !modelEl || !effortEl || !modeEl) return;

  if (!sub) {
    agentEl.value = "";
    agentEl.title = mainTarget ? "Same as orchestrator (" + display(mainTarget) + ")" : "Same as orchestrator";
    optsEl.hidden = true;
    if (hintEl) {
      hintEl.hidden = false;
      hintEl.textContent = mainTarget
        ? "Inherits orchestrator (" + display(mainTarget) + ")."
        : "Uses the same model as the orchestrator.";
    }
    modelEl.dataset.fixed = "true";
    modelEl.disabled = true;
    effortEl.disabled = true;
    modeEl.disabled = true;
    return;
  }

  optsEl.hidden = false;
  if (hintEl) hintEl.hidden = true;
  const profile = match(sub);
  const selected = profile ? "#" + profile.name : key(sub);
  if (!agent(sub) && !profile && !Array.from(agentEl.options).some((o) => o.value === selected)) {
    agentEl.add(option(sub, agentName(sub) + " · unavailable", selected));
  }
  agentEl.value = selected;
  agentEl.title = display(sub);

  const picked = pickerTarget(sub);
  permissionPicker(modeEl, picked);
  fillEffort(effortEl, picked);

  const fixed = agent(sub)?.model_selection === false;
  modelEl.dataset.fixed = String(fixed);
  modelEl.disabled = fixed || Boolean($("subagentFieldset")?.disabled);

  const renderModels = (ids) => {
    const active = pickerTarget(sub).model;
    const opts = new Set([...ids, ...(active ? [active] : [])]);
    modelEl.replaceChildren(
      new Option("Default", ""),
      ...Array.from(opts, (m) => new Option(modelLabel(sub, m), m)),
      ...(fixed ? [] : [new Option("Custom…", "!custom")]),
    );
    modelEl.value = active || "";
    modelEl.title = modelName(sub) || "Use the subagent provider’s configured default";
  };

  const cachedIds = resolvedModels.get(key(sub));
  renderModels(cachedIds || []);
  if (cachedIds) return;
  const ids = await getModels(sub);
  if (seq === subagentRevision) {
    renderModels(ids);
    const updatedPicked = pickerTarget(sub);
    permissionPicker(modeEl, updatedPicked);
    fillEffort(effortEl, updatedPicked);
    syncComposerSummary(selection?.(), $("autoCheck").getAttribute("aria-checked") === "true", undefined, sub);
  }
}

function input(t, profile) {
  t = pickerTarget(t);
  $("profileAgent").value = key(t);
  const swarm = !!agent(t)?.swarm_support;
  $("swarmSetting").hidden = $("swarmHelp").hidden = !swarm;
  $("swarmHelp").textContent = swarmHint(t);
  $("profileSwarm").checked = swarm && !!t.swarm;
  $("profileModel").disabled = agent(t)?.model_selection === false;
  $("profileModel").value = t.model || "";
  $("modelChoices").replaceChildren();
  const options = () =>
    choices(
      withModel(
        { ...t, mode: $("profileMode").value || null, effort: $("profileEffort").value || null },
        $("profileModel").value.trim(),
      ),
      true,
    );
  choices(t, true);
  $("profileModel").oninput = options;
  $("profileMode").onchange = options;
  getModels(t).then((ids) => {
    if ($("profileAgent").value === key(t)) {
      $("modelChoices").replaceChildren(...ids.map((id) => new Option(modelLabel(t, id), id)));
      options();
    }
  });
  if (profile !== undefined) {
    $("profileName").value = profile?.name || "";
    $("defaultProfile").checked = !!profile?.is_default;
    $("deleteProfile").hidden = !profile;
  }
}
let manage = false;
function edit(host) {
  const t = available(selection()) ? selection() : initialTarget();
  if (!t) {
    $("profileHelp").textContent =
      "Sign in to a coding CLI on your computer, then choose Scan for CLIs in Host.";
    $("profileForm")
      .querySelectorAll(".field,.toggle-line,.btn-row")
      .forEach((el) => (el.hidden = true));
    $("profileDialog").showModal();
    return;
  }
  $("profileForm")
    .querySelectorAll(".field,.toggle-line,.btn-row")
    .forEach((el) => (el.hidden = false));
  manage = host;
  const p = match(t);
  $("profileIssue").textContent = "";
  $("profileList").replaceChildren(
    new Option("Custom settings", ""),
    ...profiles.map((p) => new Option(p.name, p.name)),
  );
  $("profileList").value = p?.name || "";
  $("profileHelp").textContent = host
    ? "Save a profile to use from any paired device. Reusing a name updates its settings."
    : "Leave the name blank to apply only to this chat. Reusing a name updates the saved profile.";
  $("applyProfile").textContent = host ? "Save profile" : "Apply to chat";
  input(t, p || null);
  $("profileDialog").showModal();
}
$("profileList").onchange = () => {
  const p = profiles.find((p) => p.name === $("profileList").value);
  input(p || initialTarget(), p || null);
};
const choice = () => agents.find((a) => key(a) === $("profileAgent").value);
$("profileAgent").onchange = () => input(preferred(choice()));
$("deleteProfile").onclick = async () => {
  const name = $("profileList").value;
  if (!confirm("Remove " + name + " from saved profiles? Existing chats keep their settings.")) return;
  try {
    await api("profiles/" + encodeURIComponent(name), undefined, "DELETE");
    $("profileDialog").close();
  } catch (e) {
    $("profileIssue").textContent = e.message;
  }
};
export function confirmMode(_t, _previous) {
  return true;
}
$("profileForm").onsubmit = async (e) => {
  e.preventDefault();
  if (!choice()?.installed) {
    $("profileIssue").textContent = "Select an installed provider.";
    return;
  }
  const t = cliTarget(targetOf({
    ...choice(),
    model: $("profileModel").value.trim(),
    mode: $("profileMode").value,
    effort: $("profileEffort").value,
    swarm: $("profileSwarm").checked,
  }));
  const name = $("profileName").value.trim(),
    is_default = $("defaultProfile").checked;
  try {
    if (!name && (manage || is_default)) throw Error("Give this profile a name.");
    if (!confirmMode(t, name ? null : selection())) return;
    if (name) await api("profiles", { name, ...t, is_default });
    if (!manage) await apply(t, true);
    $("profileDialog").close();
  } catch (e) {
    $("profileIssue").textContent = e.message;
  }
};
export function initProfiles(request, select, getTarget, selectSubagent = null, getSubagentTarget = () => null) {
  api = request;
  apply = async (t, confirmed = false) => {
    const previous = selection();
    if (!confirmed && !confirmMode(t, previous)) {
      showTarget(previous);
      return;
    }
    await select(cliTarget(t));
  };
  selection = getTarget;
  subagentSelection = getSubagentTarget;
  applySubagent = async (t, confirmed = false) => {
    if (!selectSubagent) return;
    if (!t) {
      await selectSubagent(null);
      return;
    }
    const previous = subagentSelection();
    if (!confirmed && !confirmMode(t, previous)) {
      showSubagentTarget(previous, selection());
      return;
    }
    await selectSubagent(cliTarget(t));
  };
  $("rescan").onclick = async () => {
    $("providerIssue").textContent = "";
    $("rescan").classList.add("spinning");
    $("rescan").disabled = true;
    try {
      models.clear();
      resolvedModels.clear();
      await cacheClearGroup("models");
      await api("catalog", {});
    } catch (e) {
      $("providerIssue").textContent = e.message;
    } finally {
      $("rescan").classList.remove("spinning");
      $("rescan").disabled = false;
    }
  };
  $("tune").onclick = () => {
    closeComposerSheet({ restoreFocus: false });
    edit(false);
  };
  $("hostProfiles").onclick = () => edit(true);
  $("chatAgent").onchange = (e) => {
    const id = e.target.value;
    const t = id.startsWith("#")
      ? profiles.find((p) => p.name === id.slice(1))
      : agents.find((a) => key(a) === id);
    if (t) apply(id.startsWith("#") ? targetOf(t) : preferred(t));
  };
  $("chatSwarm").onclick = () => {
    const t = selection();
    if (t.swarm || confirm(agentName(t) + " · Swarm\n" + swarmHint(t))) apply({ ...t, swarm: !t.swarm });
  };
  $("chatMode").onchange = (e) => apply({ ...selection(), mode: e.target.value || null });
  $("chatEffort").onchange = (e) => apply({ ...pickerTarget(selection()), effort: e.target.value || null });
  $("chatModel").onchange = (e) => {
    const t = pickerTarget(selection());
    if (e.target.value === "!custom") {
      customModelFor = "chat";
      e.target.value = t.model || "";
      $("modelId").value = t.model || "";
      closeComposerSheet({ restoreFocus: false });
      $("modelDialog").showModal();
    } else apply(withModel(t, e.target.value));
  };
  if ($("subagentAgent")) {
    $("subagentAgent").onchange = (e) => {
      const id = e.target.value;
      if (!id) {
        applySubagent(null);
        return;
      }
      const t = id.startsWith("#")
        ? profiles.find((p) => p.name === id.slice(1))
        : agents.find((a) => key(a) === id);
      if (t) applySubagent(id.startsWith("#") ? targetOf(t) : preferred(t));
    };
  }
  if ($("subagentModel")) {
    $("subagentModel").onchange = (e) => {
      const currentSub = subagentSelection();
      if (!currentSub) return;
      const t = pickerTarget(currentSub);
      if (e.target.value === "!custom") {
        customModelFor = "subagent";
        e.target.value = t.model || "";
        $("modelId").value = t.model || "";
        closeComposerSheet({ restoreFocus: false });
        $("modelDialog").showModal();
      } else applySubagent(withModel(t, e.target.value));
    };
  }
  if ($("subagentEffort")) {
    $("subagentEffort").onchange = (e) => {
      const currentSub = subagentSelection();
      if (!currentSub) return;
      applySubagent({ ...pickerTarget(currentSub), effort: e.target.value || null });
    };
  }
  if ($("subagentMode")) {
    $("subagentMode").onchange = (e) => {
      const currentSub = subagentSelection();
      if (!currentSub) return;
      applySubagent({ ...currentSub, mode: e.target.value || null });
    };
  }
  $("chatModelTrigger").onclick = () => {
    const isOpen = $("modelPickerPanel").dataset.open === "true";
    setModelPickerOpen(!isOpen);
  };
  $("modelSearchInput").oninput = () => {
    renderModelList(selection(), currentModelIds, currentModelFixed, $("modelSearchInput").value);
  };
  $("modelSearchInput").onkeydown = (e) => {
    if (e.key === "Enter") {
      const first =
        $("modelPickerList").querySelector(".model-opt") || $("providerChipStrip").querySelector(".prov-chip");
      if (first) {
        e.preventDefault();
        first.click();
      }
    }
  };
  $("customModel").onsubmit = (e) => {
    e.preventDefault();
    $("modelDialog").close();
    const val = $("modelId").value.trim();
    if (customModelFor === "subagent") {
      const cur = subagentSelection();
      if (cur) applySubagent(withModel(cur, val));
    } else {
      apply(withModel(selection(), val));
    }
    customModelFor = "chat";
  };
}
