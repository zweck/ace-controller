import { icon } from "./icons.js";
import { agentName } from "./profiles.js";

const $ = (id) => document.getElementById(id);
const number = (n) => n.toLocaleString();
const short = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });
const compact = (n) => n < 10000 ? number(n) : short.format(n);
const count = (n, unit) => number(n) + " " + unit + (n === 1 ? "" : "s");
const sum = (rows, field) => rows.reduce((n, row) => n + (row[field] ?? 0), 0);
const day = 86400000;
// Calendar keys are already in the host's time zone. Keep them on that day
// even when a phone travels or the host crosses a daylight saving boundary.
const stamp = (date) => Date.parse(date + "T00:00:00Z");
const format = (time, options) => new Date(time).toLocaleDateString(undefined, { timeZone: "UTC", ...options });
const dateLabel = (time) => format(time, { day: "numeric", month: "short" });
const rangeFormatter = new Intl.DateTimeFormat(undefined, { timeZone: "UTC", day: "numeric", month: "short", year: "numeric" });
function period(start, end) {
  if (start === end) return rangeFormatter.format(start);
  return rangeFormatter.formatRange?.(start, end) || rangeFormatter.format(start) + " – " + rangeFormatter.format(end);
}

function node(tag, cls, text) {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text != null) el.textContent = text;
  return el;
}

function symbol(name) {
  const span = node("span", "stats-icon");
  span.innerHTML = icon(name);
  return span;
}

function overview(stats) {
  const rows = stats.history;
  const active = new Set(rows.filter(r => r.runs).map(r => stamp(r.date)));
  let longest = 0, streak = 0;
  // The API returns days in ascending order.
  for (const date of active) {
    streak = active.has(date - day) ? streak + 1 : 1;
    longest = Math.max(streak, longest);
  }
  const reports = sum(rows, "reports");
  const metrics = [
    ["pulse", "Total runs", sum(rows, "runs"), number(sum(rows, "completed")) + " completed"],
    ["memory", "Chat tokens", reports ? sum(rows, "tokens") : null, reports ? "From " + count(reports, "report") : "No reports yet"],
    ["calendar", "Active days", active.size, "Best streak · " + count(longest, "day")],
    ["tasks", "Tasks", stats.tasks, count(stats.task_replies, "subagent run")],
  ];
  $("statsOverview").replaceChildren(...metrics.map(([name, label, value, detail]) => {
    const cell = node("div");
    const heading = node("span");
    heading.append(symbol(name), label);
    const total = node("strong", "", value == null ? "—" : compact(value));
    if (value != null) total.title = total.ariaLabel = number(value);
    cell.append(heading, total, node("small", "", detail));
    return cell;
  }));
  const breakdown = [
    ["prism", "Prompts", stats.prompts], ["mic", "Dictated", stats.dictated],
    ["folder", "Workspaces", stats.workspaces], ["panelLeft", "Contexts", stats.contexts],
    ["calendar", "Scheduled runs", stats.scheduled], ["loops", "Loop iterations", stats.iterations],
    ["agents", "Standalone agents", stats.agents], ["check", "Checks", stats.checks],
  ];
  $("statsBreakdown").replaceChildren(...breakdown.map(([name, label, value]) => {
    const item = node("div");
    item.append(symbol(name), node("span", "", label), node("strong", "", number(value)));
    return item;
  }));
}

const series = ["codex", "claude_code", "gemini_cli", "pi", "open_code", "antigravity", "copilot", "aider",
  "grok", "hermes", "muse", "shell"];

function byProvider(rows) {
  const groups = new Map();
  for (const row of rows) {
    const key = row.launcher ? "@" + row.launcher : row.provider;
    if (!groups.has(key)) {
      const label = agentName(row);
      const name = row.launcher ? label : label.charAt(0).toUpperCase() + label.slice(1);
      groups.set(key, { key, name, runs: 0, tokens: null, daily: new Map() });
    }
    const provider = groups.get(key);
    provider.runs += row.runs;
    if (row.tokens != null) provider.tokens = (provider.tokens ?? 0) + row.tokens;
    provider.daily.set(stamp(row.date), row);
  }
  const providers = [...groups.values()].sort((a, b) => b.runs - a.runs || a.key.localeCompare(b.key));
  const free = series.map((_, i) => i).filter(i => !groups.has(series[i]));
  providers.forEach((p, i) => {
    const index = series.includes(p.key) ? series.indexOf(p.key) : free.shift() ?? i % series.length;
    p.color = "var(--series-" + index + ")";
  });
  return providers;
}

// Keep daily detail for a month. Bin longer periods into weeks, months or
// years with explicit empty intervals so gaps in history remain visible.
function buckets(stats, providers, metric) {
  const start = stamp(stats.from), end = stamp(stats.through);
  const length = (end - start) / day + 1;
  const bins = [];
  for (let t = start; t <= end;) {
    const d = new Date(t);
    let next = t + (length <= 35 ? 1 : 7) * day;
    let label = dateLabel(t);
    if (length > 210) {
      const yearly = length > 3 * 366;
      next = yearly ? Date.UTC(d.getUTCFullYear() + 1, 0) : Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1);
      label = format(t, yearly ? { year: "numeric" } : { month: "short", year: "2-digit" });
    }
    const last = Math.min(next - day, end);
    const parts = [];
    let total = 0;
    for (const p of providers) {
      let value = 0, reported = false;
      for (let i = t; i <= last; i += day) {
        const n = p.daily.get(i)?.[metric];
        if (n != null) {
          value += n;
          reported = true;
        }
      }
      if (value || (metric === "tokens" && reported)) parts.push({ name: p.name, color: p.color, value });
      total += value;
    }
    bins.push({ label, date: period(t, last), total, parts });
    t = next;
  }
  return bins;
}

function showPlot(bins, metric, selected) {
  const plot = $("statsPlot");
  const peak = bins.reduce((a, b) => b.total > a.total ? b : a);
  const caption = $("statsCaption");
  const name = selected?.name || "All providers";
  caption.replaceChildren(node("strong", "", name));
  if (!peak.total) {
    plot.replaceChildren(node("p", "stats-empty", metric === "tokens" ?
      "No token usage reported for these dates. Older chats have run counts only." : "No runs in this period."));
    return;
  }
  caption.append(node("span", "", "Peak · " + compact(peak.total) + " · " + peak.date));
  const magnitude = 10 ** Math.floor(Math.log10(peak.total / 4));
  const step = Math.max(1, Math.round(peak.total / 4 / magnitude) * magnitude);
  const intervals = Math.ceil(peak.total / step);
  const ceiling = step * intervals;
  const chart = node("div", "stats-graph");
  for (let i = 0; i <= intervals; i++) {
    const line = node("div", "stats-line", short.format(i * step));
    line.style.bottom = i * 100 / intervals + "%";
    chart.append(line);
  }
  const bars = node("div", "stats-bars");
  bars.setAttribute("role", "slider");
  bars.setAttribute("aria-label", name + " · " + metric + " by date");
  bars.setAttribute("aria-valuemin", 1);
  bars.setAttribute("aria-valuemax", bins.length);
  bars.tabIndex = 0;
  const labels = node("div", "stats-axis");
  const ticks = Math.min(5, bins.length);
  const positions = new Set(Array.from({ length: ticks }, (_, i) =>
    Math.round(i * (bins.length - 1) / Math.max(1, ticks - 1))));
  bins.forEach((bin, i) => {
    const col = node("div", "stats-column");
    const stack = node("div", "stats-stack");
    stack.style.height = bin.total ? "max(2px, " + (bin.total / ceiling * 100) + "%)" : "0";
    for (const part of bin.parts) {
      const segment = node("i");
      segment.style.flex = part.value;
      segment.style.background = part.color;
      stack.append(segment);
    }
    col.append(stack);
    bars.append(col);
    if (positions.has(i)) {
      const tick = node("span", "", bin.label);
      tick.style.left = (i + 0.5) * 100 / bins.length + "%";
      labels.append(tick);
    }
  });
  const tip = node("div", "stats-tip");
  tip.setAttribute("aria-hidden", "true");
  let current = bins.length - 1;
  function inspect(index, visible = true) {
    bars.children[current].classList.remove("selected");
    current = Math.max(0, Math.min(index, bins.length - 1));
    const bin = bins[current];
    const amount = metric === "tokens" && !bin.parts.length ? "No report" : count(bin.total, metric === "tokens" ? "token" : "run");
    bars.setAttribute("aria-valuenow", current + 1);
    bars.setAttribute("aria-valuetext", [bin.date, amount, ...bin.parts.map(p => p.name + " " + number(p.value))].join(", "));
    tip.hidden = !visible;
    if (!visible) return;
    bars.children[current].classList.add("selected");
    tip.replaceChildren(node("strong", "", bin.date), node("div", "", amount));
    for (const p of bin.parts.slice(0, 5)) {
      const line = node("div", "stats-tip-part");
      line.style.setProperty("--color", p.color);
      line.append(node("span", "", p.name), node("b", "", number(p.value)));
      tip.append(line);
    }
    if (bin.parts.length > 5) tip.append(node("div", "", "+" + count(bin.parts.length - 5, "provider")));
    tip.style.left = (current + 0.5) * 100 / bins.length + "%";
    tip.classList.toggle("left", current >= bins.length / 2);
  }
  inspect(current, false);
  const point = (e) => {
    const box = bars.getBoundingClientRect();
    inspect(Math.floor((e.clientX - box.left) * bins.length / box.width));
  };
  bars.onpointerdown = point;
  bars.onpointermove = point;
  bars.onpointerleave = e => { if (e.pointerType !== "touch") inspect(current, false); };
  bars.onpointercancel = bars.onblur = () => inspect(current, false);
  bars.onfocus = () => inspect(current);
  bars.onkeydown = e => {
    const keys = { ArrowLeft: current - 1, ArrowRight: current + 1, ArrowDown: current - 1,
      ArrowUp: current + 1, Home: 0, End: bins.length - 1 };
    if (Object.hasOwn(keys, e.key)) {
      e.preventDefault();
      inspect(keys[e.key]);
    }
  };
  chart.append(bars, labels, tip);
  plot.replaceChildren(chart);
}

export function initStats(api) {
  const dialog = $("statsDialog");
  const status = $("statsStatus");
  let days = 30, metric = "runs", selected = null;
  let data, pending, providers = [];

  function focusProvider(provider) {
    selected = provider;
    $("statsUnit").hidden = !!selected;
    $("statsReset").hidden = !selected;
    for (const btn of $("statsProviders").children) {
      btn.setAttribute("aria-pressed", btn.dataset.key === selected?.key);
    }
    showPlot(buckets(data, selected ? [selected] : providers, metric), metric, selected);
  }

  function history() {
    for (const btn of $("statsMetric").children) btn.setAttribute("aria-pressed", btn.dataset.metric === metric);
    $("statsUnit").textContent = metric === "runs" ? "Runs" : "Tokens";
    const total = sum(providers, metric);
    const share = $("statsShare");
    share.replaceChildren();
    const sorted = [...providers].sort((a, b) => (b[metric] ?? -1) - (a[metric] ?? -1));
    $("statsProviders").replaceChildren(...sorted.map(p => {
      const value = p[metric];
      if (value) {
        const segment = node("i");
        segment.style.background = p.color;
        segment.style.flex = value;
        share.append(segment);
      }
      const btn = node("button", "stats-provider");
      btn.type = "button";
      btn.dataset.key = p.key;
      btn.style.setProperty("--color", p.color);
      const percent = value / total * 100;
      const portion = !total || value == null ? "" : percent > 0 && percent < 1 ? "<1%" : Math.round(percent) + "%";
      btn.title = p.name + " · " + (value == null ? "No token report" : number(value) + " " + metric);
      btn.setAttribute("aria-label", btn.title + (portion ? " · " + portion : ""));
      btn.append(node("span", "", p.name), node("b", "", value == null ? "—" : compact(value)), node("small", "", portion));
      btn.disabled = value == null;
      btn.onclick = () => focusProvider(selected === p ? null : p);
      return btn;
    }));
    focusProvider(selected?.[metric] != null ? selected : null);
  }

  function message(heading, detail) {
    $("statsContent").hidden = true;
    status.hidden = false;
    status.replaceChildren(symbol("stats"), node("h3", "", heading), node("p", "", detail));
  }

  async function load() {
    pending?.abort();
    const controller = pending = new AbortController();
    for (const btn of $("statsRange").children) btn.setAttribute("aria-pressed", Number(btn.dataset.days) === days);
    $("statsRefresh").disabled = true;
    $("statsDates").textContent = "";
    message("Loading usage…", "");
    try {
      const result = await api("stats?days=" + days, undefined, "GET", { signal: controller.signal });
      if (controller.signal.aborted) return;
      if (!Array.isArray(result?.history)) throw Error("Stats unavailable");
      data = result;
      providers = byProvider(data.history);
      selected = providers.find(p => p.key === selected?.key);
      $("statsDates").textContent = period(stamp(data.from), stamp(data.through));
      if (!providers.length) {
        message("No activity in this period", days ? "Choose a longer range or start a chat." : "Your first run on this host will appear here.");
        return;
      }
      overview(data);
      history();
      status.hidden = true;
      $("statsContent").hidden = false;
    } catch {
      if (!controller.signal.aborted) {
        message("Usage unavailable", "Check your connection and refresh. The host needs a version of ACE that supports stats.");
      }
    } finally {
      if (controller === pending) $("statsRefresh").disabled = false;
    }
  }

  $("statsButton").onclick = () => {
    dialog.showModal();
    dialog.scrollTop = 0;
    load();
  };
  dialog.onclose = () => {
    if (dialog.open) return;
    pending?.abort();
    data = selected = pending = null;
    metric = "runs";
    providers = [];
    $("statsProviders").replaceChildren();
    $("statsPlot").replaceChildren();
  };
  $("statsRefresh").onclick = load;
  $("statsReset").onclick = () => {
    focusProvider(null);
    $("statsProviders").querySelector("button:enabled")?.focus();
  };
  $("statsRange").onclick = e => {
    if (!e.target.dataset.days) return;
    days = Number(e.target.dataset.days);
    load();
  };
  $("statsMetric").onclick = e => {
    if (!e.target.dataset.metric) return;
    metric = e.target.dataset.metric;
    history();
  };
}
