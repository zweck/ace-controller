import { scope, storage as localStorage } from "./web-link.js";
import { cacheSet } from "./cache.js";
import { icon } from "./icons.js";
import { enableWorkspaceReorder } from "./workspace-reorder.js";

const $ = (id) => document.getElementById(id);
let data, api, select, current, editing, blocked;
let movingId, moveChat;
const spaceListeners = new Set();
let selected = Number(localStorage.getItem("ace.workspace")) || 0;
const collapseKey = (id) => "ace.workspaceCollapsed." + id;
const hiddenPrefix = "ace.workspaceHidden.";
const orderPrefix = "ace.workspaceOrder.";
let lastActiveSig = "";
let lastHiddenSig = "";
let lastArchivedSig = "";

export function onSpaceChange(cb) {
  spaceListeners.add(cb);
}

export function* workspaceGroups() {
  for (const space of data?.items || []) {
    const group = $("contexts-" + space.id);
    if (group && !group.hidden) yield [space, group];
  }
}

function notifySpaces() {
  for (const callback of spaceListeners) callback(activeSpace());
}
let chosenPath = "";
let chosenGit = false;
let searchSeq = 0;
let searchTimer;
let activeItems = [];
let activeIdx = -1;
let browseParent = null;

export const chatPath = (c) => c?.worktree_path || c?.workspace_path;
export const defaultWorkspacePath = () => data?.default;
const visibleSpace = (w) => !w.archived && (!w.archived_runs_only || w.pinned || w.id === selected);
export const activeWorkspaces = () => data?.items.filter(visibleSpace) || [];
export const spaceFor = (c) => data?.items.find((w) => w.path === chatPath(c));
export const isScratchChat = (c) => !!c && !!data && spaceFor(c)?.id === data.scratch_id;
export const activeSpace = () =>
  data?.items.find((w) => !w.archived && (selected ? w.id === selected : w.path === data.default)) ||
  data?.items.find((w) => !w.archived);
export const inView = (c) => !!c && chatPath(c) === activeSpace()?.path;
export const chatsQuery = (offset = 0, id = activeSpace().id) =>
  "chats?offset=" + offset + "&workspace_id=" + id;
export const archivedChatsQuery = (offset = 0) => "chats?archived=true&offset=" + offset;
export const totalArchivedChats = () =>
  data?.items.filter((w) => !w.archived).reduce((sum, w) => sum + (w.archived_chats || 0), 0) || 0;

export function sidebarRow(link, label, title, manage) {
  const row = document.createElement("div");
  row.className = "context-row";
  const more = button("", "icon-button");
  more.innerHTML = icon("more");
  more.title = title;
  more.setAttribute("aria-label", label);
  more.setAttribute("aria-haspopup", "dialog");
  more.onclick = manage;
  row.append(link, more);
  return row;
}

export function activateSpace(id, items) {
  if (items) data = { ...data, items };
  if (!data?.items?.some((w) => w.id === id && !w.archived)) return false;
  selected = id;
  localStorage.setItem("ace.workspace", selected);
  localStorage.setItem(collapseKey(selected), "false");
  render();
  return true;
}

export function setSpaces(value, restored) {
  data = value;
  if (restored && !selected) selected = spaceFor(restored)?.id || 0;
  if (!data.items.some((w) => w.id === selected && !w.archived)) selected = 0;
  selected = activeSpace()?.id || 0;
  localStorage.setItem("ace.workspace", selected);
  if (selected && localStorage.getItem(collapseKey(selected)) === null)
    localStorage.setItem(collapseKey(selected), "false");
  render();
}

function button(label, cls = "") {
  const b = document.createElement("button");
  b.type = "button";
  b.className = cls;
  b.textContent = label;
  return b;
}

function unreadBadge(link, count) {
  const glyph = link.querySelector(".space-icon");
  let badge = glyph.querySelector(".space-unread");
  if (!count) {
    if (!badge) return;
    badge.remove();
    link.removeAttribute("aria-description");
    return;
  }
  if (badge?.textContent === String(count)) return;
  if (!badge) {
    badge = document.createElement("b");
    badge.className = "space-unread";
    glyph.append(badge);
  }
  badge.textContent = String(count);
  badge.title = count === 1 ? "1 unread chat" : count + " unread chats";
  link.setAttribute("aria-description", badge.title);
}

// Update in place so a read on another device preserves focus and dragging.
function renderWorkspaceUnread(space) {
  const link = $("space-link-" + space.id);
  if (link) unreadBadge(link, space.unread_chats);
  if (space.id === selected) unreadBadge($("workspace"), space.unread_chats);
}

export function setWorkspaceUnread(id, count) {
  const space = data?.items.find((w) => w.id === id);
  if (!space || space.archived || space.unread_chats === count) return;
  space.unread_chats = count;
  renderWorkspaceUnread(space);
  cacheSet("meta:workspaces", data);
}

function row(w, { hidden = false, orderGroup } = {}) {
  const scratch = w.id === data.scratch_id;
  const line = document.createElement("div");
  line.className = "space-row";
  line.dataset.spaceId = String(w.id);
  const name = button("", "space-link");
  name.id = "space-link-" + w.id;
  const glyph = document.createElement("i");
  glyph.className = "space-icon";
  glyph.setAttribute("aria-hidden", "true");
  glyph.innerHTML = icon(scratch ? "prism" : w.root === w.path ? "folder" : "branch");
  const label = document.createElement("span");
  label.textContent = (w.pinned && !scratch ? "★ " : "") + w.name;
  name.title = w.path;
  const count = document.createElement("small");
  count.textContent = hidden ? "Show" : w.chats;
  name.append(glyph, label, count);
  line.append(name);
  if (hidden) {
    name.setAttribute("aria-label", "Show " + w.name + " in sidebar");
    name.onclick = () => {
      localStorage.removeItem(hiddenPrefix + w.id);
      render();
      $("spaces").querySelector(`[data-space-id="${w.id}"] .space-link`)?.focus();
    };
    return line;
  }
  const latestSpace = () => data?.items?.find((item) => item.id === w.id) || w;
  if (w.archived) {
    name.onclick = () => editSpace(latestSpace());
  } else {
    name.setAttribute("aria-controls", "contexts-" + w.id);
    if (orderGroup) {
      line.dataset.orderGroup = orderGroup;
      name.title += "\nHold and drag to reorder, or use Alt + ↑ / ↓";
      name.setAttribute("aria-keyshortcuts", "Alt+ArrowUp Alt+ArrowDown");
    }
    name.onclick = () => {
      // Browsing the sidebar must never change the destination of a draft or terminal.
      const group = $("contexts-" + w.id);
      group.hidden = !group.hidden;
      localStorage.setItem(collapseKey(w.id), String(group.hidden));
      name.setAttribute("aria-expanded", String(!group.hidden));
      notifySpaces();
    };
  }
  if (scratch) {
    const create = button("", "icon-button");
    create.innerHTML = icon("plus");
    create.setAttribute("aria-label", "New Scratch context");
    create.onclick = () => chooseWorkspace(w.id);
    line.append(create);
  }
  const action = button("", "icon-button");
  action.innerHTML = icon("more");
  action.setAttribute("aria-label", "Manage " + w.name);
  action.setAttribute("aria-haspopup", "dialog");
  action.onclick = () => editSpace(latestSpace());
  line.append(action);
  return line;
}

function contextGroup(w) {
  const id = "contexts-" + w.id;
  const group = $(id) || $("contextGroupTemplate").content.firstElementChild.cloneNode(true);
  group.id = id;
  group.setAttribute("aria-label", w.name);
  const create = group.querySelector(".side-new");
  create.innerHTML = icon("plus") + "<span>New context</span>";
  create.onclick = () => chooseWorkspace(w.id);
  group.querySelector(".side-term-new").innerHTML = icon("terminal");
  return group;
}

function rowSignature(items) {
  return items.map((w) => `${w.id}:${w.name}:${w.chats}:${w.pinned}:${w.root === w.path}:${w.id === data.scratch_id}`).join("|");
}

function savedOrder(group) {
  try {
    const ids = JSON.parse(localStorage.getItem(orderPrefix + group));
    if (Array.isArray(ids)) return ids.filter(Number.isSafeInteger);
  } catch {}
  return [];
}

function sortSection(items, group) {
  if (items.length < 2) return;
  const order = savedOrder(group);
  const ranks = new Map(order.map((id, i) => [id, i]));
  items.sort((a, b) => (ranks.get(a.id) ?? order.length) - (ranks.get(b.id) ?? order.length));
}

function moveWorkspace(rows, from, to, { focus = false } = {}) {
  const group = rows[from].dataset.orderGroup;
  const visible = rows.map((row) => Number(row.dataset.spaceId));
  // Keep the positions of hidden workspaces. Newly added ones follow the saved list.
  const ids = [...new Set([...savedOrder(group), ...visible])];
  const [id] = ids.splice(ids.indexOf(visible[from]), 1);
  ids.splice(ids.indexOf(visible[to]) + Number(to > from), 0, id);
  const issue = $("spaceOrderIssue");
  try {
    localStorage.setItem(orderPrefix + group, JSON.stringify(ids));
    issue.textContent = "";
  } catch {
    issue.textContent = "Couldn’t save the workspace order. Check device storage and try again.";
    return;
  }
  render();
  const link = $("spaces").querySelector(`[data-space-id="${id}"] .space-link`);
  if (focus) link?.focus({ preventScroll: true });
  link?.scrollIntoView({ block: "nearest" });
}

const cancelReorder = enableWorkspaceReorder($("spaces"), moveWorkspace);

function render() {
  const spacesEl = $("spaces");
  // Hiding affects only the sidebar. Keep the current chat, terminal and workspace pickers intact.
  const scratch = [], pinned = [], regular = [], hidden = [];
  for (const w of activeWorkspaces()) {
    if (localStorage.getItem(hiddenPrefix + w.id) === "true") hidden.push(w);
    else if (w.id === data.scratch_id) scratch.push(w);
    else if (w.pinned) pinned.push(w);
    else regular.push(w);
  }
  sortSection(pinned, "pinned");
  sortSection(regular, "regular");
  const activeSig = rowSignature([...scratch, ...pinned, ...regular]);
  if (activeSig !== lastActiveSig) {
    cancelReorder();
    lastActiveSig = activeSig;
    const section = (items, group) => items.flatMap((w) => [
      row(w, { orderGroup: items.length > 1 && group }), contextGroup(w),
    ]);
    spacesEl.replaceChildren(...section(scratch), ...section(pinned, "pinned"), ...section(regular, "regular"));
  }
  for (const el of spacesEl.querySelectorAll(":scope > .space-row")) {
    const id = Number(el.dataset.spaceId);
    const group = el.nextElementSibling;
    group.hidden = localStorage.getItem(collapseKey(id)) !== "false";
    const link = el.querySelector(".space-link");
    el.classList.toggle("selected", id === selected);
    link.setAttribute("aria-expanded", String(!group.hidden));
  }
  const hiddenSig = rowSignature(hidden);
  if (hiddenSig !== lastHiddenSig) {
    lastHiddenSig = hiddenSig;
    $("hiddenWorkspaces").hidden = !hidden.length;
    if (!hidden.length) $("hiddenWorkspaces").open = false;
    $("hiddenSpaceCount").textContent = `(${hidden.length})`;
    $("hiddenSpaces").replaceChildren(...hidden.map((w) => row(w, { hidden: true })));
  }
  const archived = data.items.filter((w) => w.archived);
  $("archive").hidden = !archived.length;
  if (!archived.length) $("archive").open = false;
  if ($("archivedSpaceCount")) $("archivedSpaceCount").textContent = archived.length ? `(${archived.length})` : "";
  const archivedSig = rowSignature(archived);
  if (archivedSig !== lastArchivedSig) {
    lastArchivedSig = archivedSig;
    $("archivedSpaces").replaceChildren(...archived.map((w) => row(w)));
  }
  for (const w of activeWorkspaces()) renderWorkspaceUnread(w);
  notifySpaces();
}

export function chooseWorkspace(id) {
  return !blocked() && select(id);
}

function editSpace(w) {
  editing = w;
  const scratch = w.id === data.scratch_id;
  $("editSpaceTitle").textContent = scratch ? "Scratch settings" : "Workspace settings";
  $("spaceProperties").hidden = scratch;
  $("spaceVisibility").hidden = w.archived;
  $("spacePath").textContent = [w.branch, w.path].filter(Boolean).join(" · ");
  $("renameSpace").value = w.name;
  $("pinSpace").checked = w.pinned;
  $("archiveSpace").textContent = w.archived ? "Restore" : "Archive";
  $("editIssue").textContent = "";
  $("editSpaceDialog").showModal();
}

async function update(patch) {
  try {
    const w = await api("workspaces/" + editing.id, patch, "PATCH");
    $("editSpaceDialog").close();
    const archivedSelection = w.archived && selected === w.id;
    setSpaces(await api("workspaces"));
    if (archivedSelection) chooseWorkspace(selected);
  } catch (e) {
    $("editIssue").textContent = e.message;
  }
}
$("editSpace").onsubmit = (e) => {
  e.preventDefault();
  if (editing.id === data.scratch_id) return;
  update({ name: $("renameSpace").value.trim(), pinned: $("pinSpace").checked });
};
$("archiveSpace").onclick = () => update({ archived: !editing.archived });
$("hideSpace").onclick = () => {
  try {
    localStorage.setItem(hiddenPrefix + editing.id, "true");
  } catch {
    $("editIssue").textContent = "Couldn’t hide this workspace. Check device storage and try again.";
    return;
  }
  $("editSpaceDialog").close();
  render();
  $("hiddenWorkspaces").querySelector("summary").focus();
};
window.addEventListener("storage", (event) => {
  if (data && (event.key?.startsWith(scope + hiddenPrefix) || event.key?.startsWith(scope + orderPrefix))) render();
});

// --- Fast Workspace Folder Search & Browser ---
const scratchPath = () => data?.items.find((w) => w.id === data.scratch_id)?.path;

function shortenPath(path) {
  if (!path) return "";
  const home = data?.default?.match(/^(\/(?:home|Users)\/[^/]+)/)?.[1];
  if (home && (path === home || path.startsWith(home + "/"))) return "~" + path.slice(home.length);
  return path;
}

function baseName(path) {
  if (!path || path === "/") return "/";
  const clean = path.endsWith("/") ? path.slice(0, -1) : path;
  return clean.split("/").pop() || clean;
}

function showFolderPath() {
  const child = movingId && $("createFolder").checked;
  const name = $("spaceName").value.trim();
  const path = child && chosenPath && name ? chosenPath.replace(/\/$/, "") + "/" + name : chosenPath;
  $("spaceName").placeholder = child ? "New folder name" : "Use folder or branch name";
  $("selectedFolderText").textContent = path === scratchPath() ? "Scratch" : shortenPath(path) || "Select a folder…";
  $("selectedFolderText").title = path;
  $("selectedFolderBadge").hidden = !chosenGit || child;
}
$("createFolder").onchange = $("spaceName").oninput = showFolderPath;

function setChosen(path, { git = false } = {}) {
  chosenPath = path || "";
  chosenGit = !!git;
  const isScratch = !!chosenPath && chosenPath === scratchPath();
  showFolderPath();
  $("selectedFolderBar").classList.toggle("is-empty", !chosenPath);
  $("isolated").disabled = $("spaceName").disabled = isScratch;
  if (isScratch) {
    $("isolated").checked = false;
    $("spaceName").value = "";
  }
  $("directories")
    .querySelectorAll(".ws-row")
    .forEach((el) => {
      const on = el.dataset.path === chosenPath;
      el.classList.toggle("selected", on);
      el.setAttribute("aria-selected", String(on));
    });
}

function highlightMatch(name, query) {
  const frag = document.createDocumentFragment();
  const q = query.trim().toLowerCase();
  if (!q) {
    frag.append(document.createTextNode(name));
    return frag;
  }
  const token = q.split(/[\s/]+/).filter(Boolean).pop() || q;
  const lower = name.toLowerCase();
  const idx = lower.indexOf(token);
  if (idx >= 0) {
    if (idx > 0) frag.append(document.createTextNode(name.slice(0, idx)));
    const mark = document.createElement("mark");
    mark.textContent = name.slice(idx, idx + token.length);
    frag.append(mark);
    if (idx + token.length < name.length) frag.append(document.createTextNode(name.slice(idx + token.length)));
    return frag;
  }
  frag.append(document.createTextNode(name));
  return frag;
}

function localCandidates(query = "") {
  if (!data) return [];
  const seen = new Set();
  const list = [];
  const addItem = (path, opts = {}) => {
    if (!path || seen.has(path)) return;
    seen.add(path);
    const ws = data.items.find((w) => !w.archived && (w.path === path || w.root === path));
    const isScratch = path === scratchPath();
    list.push({
      path,
      name: isScratch ? "Scratch" : ws?.name || baseName(path),
      display: isScratch ? "Scratch workspace" : shortenPath(path),
      git: !!opts.git || (!!ws && ws.root !== ws.path),
      workspace_id: ws?.id || null,
      isScratch,
    });
  };
  const prev = spaceFor(current()) || activeSpace();
  if (prev?.root) addItem(prev.root);
  if (data.default) addItem(data.default);
  for (const w of data.items.filter((w) => !w.archived)) addItem(w.root);
  for (const p of data.paths || []) addItem(p);

  const q = query.trim().toLowerCase();
  if (!q) return list;
  const tokens = q.split(/[\s/]+/).filter(Boolean);
  return list.filter((item) => {
    const hay = (item.name + " " + item.path + " " + item.display).toLowerCase();
    return tokens.every((t) => hay.includes(t));
  });
}

function setHighlightIndex(idx) {
  const rows = $("directories").querySelectorAll(".ws-row");
  if (!rows.length) {
    activeIdx = -1;
    return;
  }
  activeIdx = ((idx % rows.length) + rows.length) % rows.length;
  rows.forEach((el, i) => el.classList.toggle("focused", i === activeIdx));
  rows[activeIdx]?.scrollIntoView({ block: "nearest" });
}

function renderResults(items, { query = "", parent = null, emptyMessage = "No matching folders found." } = {}) {
  if (movingId) items = items.filter((item) => !item.isScratch);
  activeItems = items;
  browseParent = parent;
  activeIdx = -1;
  const host = $("directories");
  const nodes = [];

  if (parent) {
    const up = document.createElement("button");
    up.type = "button";
    up.className = "ws-row ws-parent";
    up.innerHTML = icon("folder") + '<span class="ws-row-copy"><strong>↑ Parent folder</strong><small></small></span>';
    up.querySelector("small").textContent = shortenPath(parent);
    up.onclick = () => browse(parent);
    nodes.push(up);
  }

  for (const item of items) {
    const wrap = document.createElement("div");
    wrap.className = "ws-row-wrap";
    const rowBtn = document.createElement("button");
    rowBtn.type = "button";
    rowBtn.className = "ws-row" + (item.path === chosenPath ? " selected" : "");
    rowBtn.role = "option";
    rowBtn.dataset.path = item.path;
    rowBtn.setAttribute("aria-selected", String(item.path === chosenPath));
    rowBtn.title = item.path;

    const lead = document.createElement("span");
    lead.className = "ws-row-icon";
    lead.innerHTML = icon(item.isScratch ? "prism" : item.git ? "branch" : "folder");

    const copy = document.createElement("span");
    copy.className = "ws-row-copy";
    const title = document.createElement("strong");
    title.append(highlightMatch(item.name, query));
    const sub = document.createElement("small");
    sub.textContent = item.display || shortenPath(item.path);
    copy.append(title, sub);
    rowBtn.append(lead, copy);

    if (item.git) {
      const badge = document.createElement("span");
      badge.className = "ws-git-badge";
      badge.textContent = "Git";
      rowBtn.append(badge);
    } else if (item.workspace_id) {
      const badge = document.createElement("span");
      badge.className = "ws-saved-badge";
      badge.textContent = "Saved";
      rowBtn.append(badge);
    }

    rowBtn.onclick = () => {
      clearTimeout(searchTimer);
      searchSeq++;
      $("wsSearchWrap").classList.remove("loading");
      setChosen(item.path, { git: item.git });
      $("spaceIssue").textContent = "";
    };
    rowBtn.ondblclick = () => {
      if (movingId) return;
      setChosen(item.path, { git: item.git });
      $("chooseWorkspace").requestSubmit();
    };
    wrap.append(rowBtn);

    if (!item.isScratch) {
      const drill = document.createElement("button");
      drill.type = "button";
      drill.className = "ws-drill";
      drill.innerHTML = icon("chevronRight");
      drill.title = "Open subfolders of " + item.name;
      drill.setAttribute("aria-label", "Browse inside " + item.name);
      drill.onclick = (e) => {
        e.stopPropagation();
        browse(item.path);
      };
      wrap.append(drill);
    }

    nodes.push(wrap);
  }

  if (!nodes.length) {
    const empty = document.createElement("div");
    empty.className = "ws-empty";
    empty.textContent = emptyMessage;
    nodes.push(empty);
  }

  host.replaceChildren(...nodes);
  host.scrollTop = 0;
}

async function browse(path) {
  const seq = ++searchSeq;
  clearTimeout(searchTimer);
  const target = path || chosenPath || activeSpace()?.root || data?.default || "";
  $("wsSearchWrap")?.classList.add("loading");
  try {
    const dir = await api("folders?path=" + encodeURIComponent(target));
    if (seq !== searchSeq) return;
    $("spaceIssue").textContent = "";
    setChosen(dir.path);
    $("folderPath").value = dir.path;
    const items = (dir.paths || []).map((p) => ({
      path: p,
      name: baseName(p),
      display: shortenPath(p),
      git: false,
      isScratch: p === scratchPath(),
    }));
    renderResults(items, {
      parent: dir.parent || null,
      emptyMessage: "No subfolders in " + shortenPath(dir.path),
    });
  } catch (e) {
    if (seq === searchSeq) $("spaceIssue").textContent = e.message;
  } finally {
    if (seq === searchSeq) $("wsSearchWrap")?.classList.remove("loading");
  }
}

async function runSearch(query) {
  const seq = ++searchSeq;
  const trimmed = query.trim();
  if (!trimmed) {
    $("wsSearchWrap")?.classList.remove("loading");
    renderResults(localCandidates(""), { query: "" });
    return;
  }

  // Instant 0ms local filter before host response arrives
  const local = localCandidates(trimmed);
  if (local.length) renderResults(local, { query: trimmed });

  $("wsSearchWrap")?.classList.add("loading");
  try {
    const res = await api("folders?q=" + encodeURIComponent(trimmed));
    if (seq !== searchSeq) return;
    $("spaceIssue").textContent = "";
    const matches = (res.matches || []).map((m) => ({
      path: m.path,
      name: m.path === scratchPath() ? "Scratch" : m.name || baseName(m.path),
      display: m.display || shortenPath(m.path),
      git: !!m.git,
      workspace_id: m.workspace_id || null,
      isScratch: m.path === scratchPath(),
    }));
    if (!movingId && matches.length && (trimmed.startsWith("/") || trimmed.startsWith("~") || !chosenPath)) {
      setChosen(matches[0].path, { git: matches[0].git });
    }
    renderResults(matches, {
      query: trimmed,
      emptyMessage: `No folders matching "${trimmed}"`,
    });
  } catch (e) {
    if (seq === searchSeq) $("spaceIssue").textContent = e.message;
  } finally {
    if (seq === searchSeq) $("wsSearchWrap")?.classList.remove("loading");
  }
}

$("browse").onclick = () => {
  const typed = $("folderPath").value.trim();
  const target = typed.startsWith("/") || typed.startsWith("~") ? typed : chosenPath || (movingId ? data.default : activeSpace()?.root);
  browse(target);
};

$("folderPath").addEventListener("input", () => {
  searchSeq++;
  const val = $("folderPath").value;
  const trimmed = val.trim();
  if (trimmed.startsWith("/") || trimmed.startsWith("~")) {
    setChosen(trimmed);
  } else if (movingId) setChosen("");
  clearTimeout(searchTimer);
  if (!trimmed) {
    runSearch("");
    return;
  }
  const local = localCandidates(trimmed);
  if (local.length) renderResults(local, { query: trimmed });
  searchTimer = setTimeout(() => runSearch(trimmed), 85);
});

$("folderPath").addEventListener("keydown", (e) => {
  if (e.key === "ArrowDown") {
    e.preventDefault();
    setHighlightIndex(activeIdx + 1);
  } else if (e.key === "ArrowUp") {
    e.preventDefault();
    setHighlightIndex(activeIdx - 1);
  } else if (e.key === "Enter" && activeIdx >= 0) {
    const rows = $("directories").querySelectorAll(".ws-row");
    const rowEl = rows[activeIdx];
    if (rowEl && rowEl.dataset.path) {
      e.preventDefault();
      const item = activeItems.find((x) => x.path === rowEl.dataset.path);
      setChosen(rowEl.dataset.path, { git: !!item?.git });
      $("spaceName").focus();
    } else if (rowEl && rowEl.classList.contains("ws-parent") && browseParent) {
      e.preventDefault();
      browse(browseParent);
    }
  }
});

function syncDestination() {
  const choice = $("moveDestination").value;
  const saved = data.items.find((w) => w.id === Number(choice));
  $("folderFields").hidden = !!movingId && choice !== "new";
  $("movePath").hidden = !saved;
  $("movePath").textContent = saved ? shortenPath(saved.path) : "";
  $("workspaceSubmit").disabled = !!movingId && !choice;
  $("workspaceSubmit").textContent = !movingId ? "Use workspace"
    : choice === "new" ? "Create workspace and move" : "Move chat";
  $("spaceIssue").textContent = "";
}
$("moveDestination").onchange = syncDestination;

function add(chatId = null) {
  if (!data || blocked()) return;
  const prev = spaceFor(current()) || activeSpace();
  movingId = chatId;
  const moving = !!movingId;
  clearTimeout(searchTimer);
  searchSeq++;
  $("wsSearchWrap").classList.remove("loading");
  $("workspaceTitle").textContent = moving ? "Move chat from Scratch" : "Open workspace";
  $("workspaceDialog").classList.toggle("moving-chat", moving);
  $("moveFields").hidden = $("createFolderLine").hidden = !moving;
  $("isolateLine").hidden = $("isolateHelp").hidden = moving;
  $("createFolder").checked = false;
  const destinations = data.items.filter((w) => visibleSpace(w) && w.id !== data.scratch_id);
  $("moveDestination").replaceChildren(
    new Option("Choose a workspace…", ""),
    new Option("+ New workspace…", "new"),
    ...destinations.map((w) => new Option(w.name + " · " + shortenPath(w.path), w.id)),
  );
  if (!destinations.length) $("moveDestination").value = "new";
  syncDestination();
  $("folderPath").value = "";
  $("spaceName").value = "";
  $("isolated").checked = false;
  setChosen(moving ? "" : prev?.root || data.default);
  renderResults(localCandidates(""), { query: "" });
  $("workspaceDialog").showModal();
  if (!moving && !matchMedia("(pointer: coarse)").matches) {
    requestAnimationFrame(() => $("folderPath").focus());
  }
}

$("chooseWorkspace").onsubmit = async (e) => {
  e.preventDefault();
  const typed = $("folderPath").value.trim();
  const workspace_path =
    chosenPath || (typed.startsWith("/") || typed.startsWith("~") ? typed : "");
  const submit = $("workspaceSubmit");
  if (submit.disabled || blocked()) return;
  const choice = $("moveDestination").value;
  const name = $("spaceName").value.trim();
  const create_folder = $("createFolder").checked;
  if ((!movingId || choice === "new") && !workspace_path) {
    $("spaceIssue").textContent = "Search and choose a folder, or enter its path.";
    return;
  }
  submit.disabled = true;
  try {
    if (movingId) {
      if (current()?.id !== movingId || !isScratchChat(current())) throw Error("Reopen the Scratch chat to move it.");
      if (choice === "new" && create_folder && !name) throw Error("Enter a name for the new folder.");
      const destination = choice === "new"
        ? { new_workspace: { workspace_path, name, create_folder } }
        : { workspace_id: Number(choice) };
      await moveChat(movingId, destination);
      $("workspaceDialog").close();
      return;
    }
    const w = await api("workspaces", {
      workspace_path,
      isolate_worktree: $("isolated").checked,
      name,
    });
    setSpaces(await api("workspaces"));
    $("workspaceDialog").close();
    chooseWorkspace(w.id);
  } catch (e) {
    $("spaceIssue").textContent = e.message;
  } finally {
    submit.disabled = false;
  }
};

export function initSpaces(request, change, getCurrent, isBusy, move) {
  api = request;
  select = change;
  current = getCurrent;
  blocked = isBusy;
  moveChat = move;
  $("workspace").onclick = $("addSpace").onclick = () => add();
  $("moveHint").onclick = () => {
    if (isScratchChat(current())) add(current().id);
  };
}
