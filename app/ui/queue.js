"use strict";

/* Download list and grouped selection. A tick updates only active rows and their parents. */
const rowNodes = new Map();
const EXPANDED_GROUP_LIMIT = 40;
let visibleTasks = [];
let groups = new Map();
let lastChecked = null;
const running = t => t.status === "downloading" || t.status === "queued";
const resumableTask = t => t.status === "paused" || t.status === "failed";
const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
const titles = { all: "All downloads", active: "Downloading", waiting: "Paused & queued", completed: "Completed", failed: "Failed", groups: "Groups" };

function matches(t) {
  const f = state.filter;
  if (f === "active" && t.status !== "downloading") return false;
  if (f === "waiting" && !["paused", "queued"].includes(t.status)) return false;
  if (f === "completed" && t.status !== "completed") return false;
  if (f === "failed" && t.status !== "failed") return false;
  if (f === "groups" && !t.group) return false;
  if (state.category && t.category !== state.category) return false;
  if (!state.query) return true;
  const q = state.query.toLowerCase();
  return [t.name, t.host, t.url, t.group?.name].some(s => s?.toLowerCase().includes(q));
}

function statusText(t) {
  switch (t.status) {
    case "downloading":
      if (t.phase === "probing") return "Connecting";
      if (t.phase === "verifying") return "Verifying";
      if (t.phase === "finalizing") return "Finishing";
      return "Downloading";
    case "queued": return "Queued";
    case "paused": return "Paused";
    case "completed": return t.checksum_verified ? "Verified" : "Completed";
    case "failed": return t.error_code === "link_expired" ? "Link expired" : "Failed";
    default: return t.status;
  }
}

function collectGroups(tasks) {
  const result = new Map();
  for (const t of tasks) {
    if (!t.group) continue;
    if (!result.has(t.group.id)) result.set(t.group.id, { ...t.group, ids: [] });
    result.get(t.group.id).ids.push(t.id);
  }
  return result;
}

function summarize(group) {
  let total = 0, downloaded = 0, speed = 0, done = 0, failed = 0, queued = 0;
  let active = false, paused = false, unknown = false;
  let fileProgress = 0;
  for (const id of group.ids) {
    const t = state.tasks.get(id);
    unknown ||= t.total == null;
    total += t.total ?? t.downloaded;
    fileProgress += pct(t);
    downloaded += t.downloaded;
    speed += t.speed;
    active ||= t.status === "downloading";
    paused ||= t.status === "paused";
    if (t.status === "queued") queued++;
    if (t.status === "completed") done++;
    if (t.status === "failed") failed++;
  }
  const status = active ? "downloading" : queued ? "queued" : failed ? "failed" : paused ? "paused" : "completed";
  return {
    ...group, category: "group", status, total: unknown ? null : total, downloaded, speed, done, failed, queued,
    knownBytes: total, fileProgress: fileProgress / group.ids.length,
    eta_secs: !unknown && !paused && !failed && speed ? (total - downloaded) / speed : null,
  };
}

function compareRows(a, b) {
  const newest = row => row.ids ? row.ids[0] : row.id;
  const fallback = newest(a) - newest(b);
  let result;
  switch (state.sort) {
    case "name": result = byName.compare(a.name, b.name); break;
    case "size": result = (a.total ?? -1) - (b.total ?? -1); break;
    case "progress": result = pct(a) - pct(b); break;
    case "speed": result = a.speed - b.speed; break;
    default: result = fallback;
  }
  return (result || fallback) * state.direction;
}

function actionButton(action, icon, title) {
  return `<button data-act="${action}" title="${title}" aria-label="${title}">${ICON[icon]}</button>`;
}

function primaryAction(t) {
  if (running(t)) return ["pause", "pause", t.ids ? "Pause group" : "Pause"];
  if (t.status === "paused") return ["resume", "play", t.ids ? "Resume group" : "Resume"];
  if (t.status === "failed") return ["resume", "retry", t.ids ? "Resume group and retry failures" : "Retry"];
  return t.ids ? ["copy", "copy", "Copy group links"] : ["open", "open", "Open file"];
}

function createRow(key, t) {
  const el = document.createElement("div");
  el.className = "item file-grid";
  if (t.ids) {
    el.dataset.group = t.id;
    el.classList.add("group");
  } else el.dataset.id = t.id;
  el.innerHTML = `
    <input type="checkbox" class="pick" />
    <button class="file-name" data-act="${t.ids ? "toggle" : "details"}">
      ${t.ids ? `<span class="disclosure">${ICON.chevron}</span>` : ""}
      <span class="cat-icon"></span>
      <span><span class="item-name"></span><span class="item-meta"></span></span>
    </button>
    <div class="file-size size-col"><span class="size"></span><span class="downloaded"></span></div>
    <div class="progress"><div class="progress-line"><span class="status"></span><span class="percent"></span></div>
      <div class="bar" role="progressbar"><i></i></div></div>
    <div class="rate-col"><span class="rate"></span><span class="eta"></span></div>
    <div class="item-actions"></div>`;
  rowNodes.set(key, el);
  return el;
}

function updateRow(el, t) {
  const isGroup = !!t.ids, complete = t.status === "completed", active = t.status === "downloading";
  if (el.dataset.status === "downloading" && complete) {
    el.classList.add("just-done");
    setTimeout(() => el.classList.remove("just-done"), 1250);
  }
  if (el.dataset.status !== t.status) {
    el.dataset.status = t.status;
    $(".item-actions", el).innerHTML = actionButton(...primaryAction(t))
      + (isGroup ? actionButton("add", "plus", "Add links to group") : actionButton("folder", "folder", "Show in folder"))
      + actionButton("menu", "more", isGroup ? "Group actions" : "More actions");
  }
  const icon = $(".cat-icon", el);
  if (icon.dataset.category !== t.category) {
    icon.dataset.category = t.category;
    icon.innerHTML = isGroup ? ICON.layers : (ICON[t.category] || ICON.Other);
  }
  const label = $(".file-name", el);
  label.title = isGroup ? t.name : [t.name, t.created_at && `Added ${when(t.created_at)}`].filter(Boolean).join(" · ");
  $(".item-name", el).textContent = t.name;
  $(".pick", el).setAttribute("aria-label", `Select ${t.name}`);
  const metadata = isGroup
    ? [`${t.done} of ${t.ids.length.toLocaleString()} complete`, t.failed && `${t.failed} failed`, t.queued && `${t.queued} queued`].filter(Boolean).join(" · ")
    : [t.host, !el.classList.contains("child") && t.group?.name, t.resumable === false && !complete && "No resume"].filter(Boolean).join(" · ");
  const meta = $(".item-meta", el);
  const known = t.knownBytes ?? t.downloaded;
  const size = t.total != null ? bytes(t.total) : known ? `${bytes(known)}+` : "Unknown";
  meta.innerHTML = `${esc(metadata)}<span class="compact-size"> · ${esc(size)}</span>`;
  meta.title = metadata;
  $(".size", el).textContent = size;
  $(".downloaded", el).textContent = !complete && (isGroup || t.total != null) && t.downloaded ? `${bytes(t.downloaded)} done` : "";
  const progress = $(".progress", el), bar = $(".bar", progress);
  const byFile = isGroup && t.total == null;
  const percent = Math.floor(pct(t));
  const status = statusText(t);
  const glyph = { completed: "complete", failed: "alert", paused: "pause", queued: "clock" }[t.status];
  $(".status", progress).innerHTML = `${glyph ? ICON[glyph] : ""}<span>${esc(status)}</span>`;
  progress.title = byFile ? "Progress by file until all sizes are known"
    : t.error || `${status} · ${bytes(t.downloaded)} of ${t.total == null ? "unknown size" : bytes(t.total)}`;
  $(".percent", progress).textContent = complete ? "" : byFile ? `${t.done}/${t.ids.length}` : t.total ? `${percent}%` : "";
  bar.classList.toggle("paused", !active);
  bar.classList.toggle("hidden", complete);
  bar.classList.toggle("indeterminate", active && t.total == null && !isGroup);
  bar.setAttribute("aria-label", `${t.name} progress${byFile ? " by file" : ""}`);
  if (t.total != null || byFile) bar.setAttribute("aria-valuenow", percent);
  else bar.removeAttribute("aria-valuenow");
  $("i", bar).style.width = `${pct(t)}%`;
  $(".rate", el).textContent = active && t.speed ? speed(t.speed) : "—";
  $(".eta", el).textContent = active && t.eta_secs != null ? `${duration(t.eta_secs)} left` : "";
  if (isGroup) {
    const collapsed = state.collapsed.has(t.id);
    el.classList.toggle("collapsed", collapsed);
    label.setAttribute("aria-expanded", !collapsed);
  }
}

function render() {
  const list = $("#list"), tasks = [...state.tasks.values()].sort((a, b) => b.id - a.id);
  const previous = groups;
  groups = collectGroups(tasks);
  // Avoid creating thousands of offscreen rows when a large list is first added or restored.
  for (const g of groups.values()) {
    if (!previous.has(g.id) && g.ids.length > EXPANDED_GROUP_LIMIT) state.collapsed.add(g.id);
  }
  const visible = tasks.filter(matches);
  // A filtered subset must never present controls that also affect hidden group members.
  const showGroups = !state.category && ["all", "groups"].includes(state.filter);
  const grouped = new Set();
  const top = [];
  for (const t of visible) {
    const g = t.group && groups.get(t.group.id);
    if (!showGroups || !g || (state.query && !g.name.toLowerCase().includes(state.query.toLowerCase()))) {
      top.push(t);
    } else if (!grouped.has(g.id)) {
      grouped.add(g.id);
      top.push(summarize(g));
    }
  }
  const keep = new Set();
  let next = list.firstElementChild;
  visibleTasks = [];
  function place(t, child = false, last = false) {
    const key = (t.ids ? "g" : "t") + t.id;
    keep.add(key);
    const el = rowNodes.get(key) || createRow(key, t);
    if (el.task !== t || el.classList.contains("child") !== child) {
      el.classList.toggle("child", child);
      updateRow(el, t);
      el.task = t;
    }
    el.classList.toggle("last", last);
    if (next !== el) list.insertBefore(el, next);
    next = el.nextElementSibling;
  }
  for (const t of top.sort(compareRows)) {
    place(t);
    if (t.ids) {
      const members = t.ids.map(id => state.tasks.get(id));
      if (!state.collapsed.has(t.id)) {
        members.sort(compareRows).forEach((v, i) => place(v, true, i === members.length - 1));
      }
      for (const member of members) visibleTasks.push(member);
    } else visibleTasks.push(t);
  }
  for (const [key, el] of rowNodes) {
    if (!keep.has(key)) { el.remove(); rowNodes.delete(key); }
  }
  const shown = new Set(visibleTasks.map(t => t.id));
  for (const id of state.checked) if (!shown.has(id)) state.checked.delete(id);
  if (menuAnchor && !menuAnchor.isConnected) closeMenu();
  for (const id of state.collapsed) if (!groups.has(id)) state.collapsed.delete(id);
  renderSelection();
  renderCounts(tasks);
  $("#list-title").textContent = state.category || titles[state.filter];
  $("#list-sub").textContent = state.filter === "groups" && !state.query ? top.length : visible.length;
  for (const b of $$("[data-sort]")) {
    const current = b.dataset.sort === state.sort;
    b.classList.toggle("sorted", current);
    b.classList.toggle("ascending", state.direction > 0);
    b.setAttribute("aria-pressed", current);
    if (b.dataset.sort === "added") b.firstChild.textContent = current ? (state.direction > 0 ? "Oldest" : "Newest") : "Date";
    $("span", b).innerHTML = current ? ICON.down : "";
  }
  $("#empty").classList.toggle("hidden", !!visible.length);
  if (!visible.length) {
    const filtered = state.query || state.category || !["all", "groups"].includes(state.filter);
    const noGroups = !filtered && state.filter === "groups";
    $("#empty-title").textContent = state.query ? "No matches" : filtered ? "No downloads here" : noGroups ? "No groups yet" : "Drop links here";
    $("#empty-hint").textContent = state.query ? "Try a different file name, group or website."
      : filtered ? "Choose another filter to see more files."
      : noGroups ? "Add several links together or select files in All downloads and choose Group."
      : "Paste a link with Ctrl V or drop several links to create a download group.";
    $("#empty-add").textContent = filtered ? "Show all downloads" : noGroups ? "New group" : "New download";
    $("#empty-add").onclick = () => filtered ? navigateDownloads() : openAdd({ newGroup: noGroups });
  }
}

function updateProgressRows(tasks) {
  if (state.sort === "speed" || state.sort === "progress" || state.sort === "size") return render();
  const affected = new Set();
  for (const t of tasks) {
    const el = rowNodes.get("t" + t.id);
    if (el) {
      updateRow(el, t);
      el.task = t;
    }
    if (t.group) affected.add(t.group.id);
  }
  for (const id of affected) {
    const el = rowNodes.get("g" + id);
    if (el && groups.has(id)) updateRow(el, summarize(groups.get(id)));
  }
  renderCounts([...state.tasks.values()]);
}

function renderCounts(tasks) {
  const counts = { all: tasks.length, active: 0, waiting: 0, queued: 0, completed: 0, failed: 0, groups: groups.size };
  const categories = new Map();
  let remaining = 0, unknown = false;
  for (const t of tasks) {
    if (t.status === "downloading") {
      counts.active++;
      if (t.total == null) unknown = true;
      else remaining += Math.max(0, t.total - t.downloaded);
    } else if (t.status === "queued") { counts.queued++; counts.waiting++; }
    else if (t.status === "paused") counts.waiting++;
    else counts[t.status]++;
    categories.set(t.category, (categories.get(t.category) || 0) + 1);
  }
  for (const el of $$("[data-count]")) el.textContent = counts[el.dataset.count] || "";
  const cats = $("#categories");
  if (!cats.childElementCount) {
    cats.innerHTML = CATEGORIES.map(n => `<button class="nav" data-category="${n}">${ICON[n]}${n}<span class="count"></span></button>`).join("");
  }
  for (const el of $$("[data-category]", cats)) $(".count", el).textContent = categories.get(el.dataset.category) || "";
  const active = counts.active;
  document.body.classList.toggle("busy", active > 0);
  $("#stat-active").textContent = active;
  $("#stat-queued").textContent = `${counts.queued} queued`;
  $("#stat-time").textContent = !unknown && remaining && state.totalSpeed ? duration(remaining / state.totalSpeed) : "—";
  $("#stat-remaining").textContent = !active ? "No transfers" : unknown ? "Size unknown" : remaining ? `${bytes(remaining)} left` : "Finishing";
  $("#foot-sub").textContent = active ? `${active} downloading · ${counts.completed} completed` : counts.queued ? `${counts.queued} queued` : "Ready";
  $("#btn-pause-all").disabled = !active && !counts.queued;
  $("#btn-resume-all").disabled = counts.waiting === counts.queued && !counts.failed;
  $("#btn-clear").disabled = !counts.completed;
}

function renderSelection() {
  const count = state.checked.size;
  const toggle = $("#select-all");
  toggle.checked = count > 0 && count === visibleTasks.length;
  toggle.indeterminate = count > 0 && count < visibleTasks.length;
  toggle.disabled = !visibleTasks.length;
  $(".table-head").classList.toggle("selecting", count > 0);
  $("#selection-actions").classList.toggle("hidden", count === 0);
  $("#selected-count").textContent = `${count} selected`;
  const selected = [...state.checked].map(id => state.tasks.get(id)).filter(Boolean);
  $('[data-multi="pause"]').disabled = !selected.some(running);
  $('[data-multi="resume"]').disabled = !selected.some(resumableTask);
  for (const el of rowNodes.values()) {
    const ids = rowIds(el);
    const box = $(".pick", el);
    box.checked = ids.every(id => state.checked.has(id));
    box.indeterminate = !box.checked && ids.some(id => state.checked.has(id));
    el.classList.toggle("checked", box.checked);
    el.classList.toggle("selected", el.dataset.id === String(state.selected));
  }
}

function rowIds(el) {
  return el.dataset.group ? groups.get(+el.dataset.group).ids : [+el.dataset.id];
}

function setChecked(ids, checked) {
  for (const id of ids) {
    if (checked) state.checked.add(id);
    else state.checked.delete(id);
  }
  renderSelection();
}

function clearSelection() {
  lastChecked = null;
  state.checked.clear();
  renderSelection();
}

let menuAnchor = null;
function closeMenu(restore = false) {
  if (!menuAnchor) return;
  for (const el of $$(".popover")) el.classList.add("hidden");
  menuAnchor.setAttribute("aria-expanded", "false");
  if (restore) menuAnchor.focus({ preventScroll: true });
  menuAnchor = null;
}

function popover(anchor, menu) {
  const same = menuAnchor === anchor;
  closeMenu();
  if (same) return;
  menuAnchor = anchor;
  anchor.setAttribute("aria-expanded", "true");
  menu.classList.remove("hidden");
  const rect = anchor.getBoundingClientRect();
  const top = rect.bottom + menu.offsetHeight + 10 < innerHeight ? rect.bottom + 5 : rect.top - menu.offsetHeight - 5;
  menu.style.left = `${Math.max(8, Math.min(innerWidth - menu.offsetWidth - 8, rect.right - menu.offsetWidth))}px`;
  menu.style.top = `${Math.max(8, top)}px`;
  $("button:not(:disabled), select", menu)?.focus({ preventScroll: true });
}

function rowMenu(el, anchor) {
  const g = groups.get(+el.dataset.group), id = +el.dataset.id;
  const menu = $("#row-menu");
  const items = g ? [
    ["add", "plus", "Add links"],
    ["rename", "edit", "Rename group"],
    ["copy", "copy", "Copy group links"],
    ["pause", "pause", "Pause group", g.ids.some(i => running(state.tasks.get(i)))],
    ["unpause", "play", "Resume paused files", g.ids.some(i => state.tasks.get(i).status === "paused")],
    ["retry", "retry", "Retry failed files", g.ids.some(i => state.tasks.get(i).status === "failed")],
    ["ungroup", "layers", "Ungroup files"],
    ["remove", "trash", "Remove group from list"],
  ] : [
    ["details", "info", "Details"],
    ["folder", "folder", "Show in folder"],
    ["copy", "copy", "Copy link"],
    ["group", "layers", state.tasks.get(id).group ? "Move to group" : "Add to group"],
    ["ungroup", "layers", "Remove from group", !!state.tasks.get(id).group],
    ["remove", "trash", "Remove"],
  ];
  menu.innerHTML = items.filter(item => item[3] !== false)
    .map(([a, icon, label]) => `<button data-action="${a}" class="${a === "remove" ? "danger" : ""}">${ICON[icon]}${label}</button>`).join("");
  menu.onclick = e => {
    const btn = e.target.closest("button");
    if (!btn) return;
    closeMenu(true);
    rowAction(el, btn.dataset.action);
  };
  popover(anchor, menu);
}

function fillGroups(select, includeNone = true) {
  select.replaceChildren();
  if (includeNone) select.add(new Option("No group", "none"));
  select.add(new Option("New group", "new"));
  for (const g of groups.values()) select.add(new Option(g.name, String(g.id)));
}

function ask({ title, message = "", ok, danger = false, file = false, name, chooseGroup = false }) {
  const dialog = $("#confirm");
  if (dialog.open) return Promise.resolve(null);
  $("#confirm-title").textContent = title;
  $("#confirm-copy").textContent = message;
  $("#also-delete").classList.toggle("hidden", !file);
  $("#delete-file").checked = false;
  const btn = $("#confirm-ok");
  btn.textContent = ok;
  btn.classList.toggle("danger", danger);
  const input = $("#confirm-input"), select = $("#target-group");
  $("#target-field").classList.toggle("hidden", !chooseGroup);
  fillGroups(select, false);
  input.value = name || "";
  const sync = () => {
    const needsName = name !== undefined && (!chooseGroup || select.value === "new");
    $("#confirm-field").classList.toggle("hidden", !needsName);
    btn.disabled = needsName && !input.value.trim();
  };
  input.oninput = select.onchange = sync;
  sync();
  const accept = () => { if (!btn.disabled) dialog.close("accept"); };
  btn.onclick = accept;
  input.onkeydown = e => { if (e.key === "Enter") accept(); };
  $("#confirm-cancel").onclick = () => dialog.close("cancel");
  dialog.returnValue = "";
  dialog.showModal();
  if (name !== undefined) { input.focus(); input.select(); }
  else $("#confirm-cancel").focus();
  return new Promise(resolve => dialog.addEventListener("close", () => {
    resolve(dialog.returnValue === "accept" ? {
      name: input.value.trim(), deleteFile: file && $("#delete-file").checked,
      target: select.value === "new" ? { name: input.value.trim() } : { id: Number(select.value) },
    } : null);
  }, { once: true }));
}

async function manage(action, ids, group = null) {
  if (!ids.length) return;
  try {
    if (action === "group" || action === "rename") {
      const result = await ask({
        title: group ? "Rename group" : "Group downloads", name: group ? group.name : defaultGroupName(),
        ok: group ? "Save name" : "Group files", chooseGroup: !group,
        message: group ? "" : "Grouping keeps each file in its current folder.",
      });
      if (!result) return;
      if (group) await invoke("rename_group", { id: group.id, name: result.name });
      else await invoke("group_tasks", { ids, group: result.target });
    } else if (action === "ungroup") {
      await invoke("group_tasks", { ids, group: null });
    } else {
      if (action === "remove") {
        const unfinished = ids.filter(i => state.tasks.get(i)?.status !== "completed").length;
        if (!(await ask({
          title: `Remove ${ids.length} download${ids.length === 1 ? "" : "s"}?`,
          message: unfinished ? `This discards partial data for ${unfinished} unfinished download${unfinished === 1 ? "" : "s"}. Finished files stay on disk.` : "Finished files stay on disk.",
          ok: "Remove from list", danger: true,
        }))) return;
      }
      await invoke("manage_tasks", { ids, action });
    }
    clearSelection();
  } catch (e) { toast(String(e)); }
}

function rowAction(el, action, anchor) {
  if (!el.isConnected) return;
  if (action === "menu") return rowMenu(el, anchor);
  const g = groups.get(+el.dataset.group);
  if (g) {
    if (action === "toggle") {
      if (state.collapsed.has(g.id)) state.collapsed.delete(g.id);
      else state.collapsed.add(g.id);
      render();
    } else if (action === "add") openAdd({ groupId: g.id });
    else if (action === "copy") return copyLinks(g.ids);
    else if (action === "unpause") return manage("resume", g.ids.filter(id => state.tasks.get(id).status === "paused"), g);
    else return manage(action, g.ids, g);
    return;
  }
  const id = +el.dataset.id;
  if (action === "details") return state.selected === id ? closeDrawer() : openDrawer(id);
  if (action === "group" || action === "ungroup") return manage(action, [id]);
  return act(action, id);
}

function bindQueue() {
  $("#select-all").onchange = e => setChecked(visibleTasks.map(t => t.id), e.target.checked);
  for (const btn of $$("[data-sort]")) btn.onclick = () => {
    state.direction = state.sort === btn.dataset.sort ? -state.direction : btn.dataset.sort === "name" ? 1 : -1;
    state.sort = btn.dataset.sort;
    render();
  };
  $("#selection-actions").onclick = e => {
    const action = e.target.closest("button")?.dataset.multi;
    if (action === "cancel") clearSelection();
    else if (action) manage(action, [...state.checked]);
  };
  $("#list").addEventListener("click", e => {
    const el = e.target.closest(".item");
    if (!el) return;
    const box = $(".pick", el);
    if (e.target === box || e.ctrlKey || e.shiftKey) {
      let ids = rowIds(el);
      const checked = e.target === box ? box.checked : !box.checked;
      const anchor = ids[0];
      if (lastChecked != null && e.shiftKey) {
        const index = visibleTasks.map(t => t.id);
        const a = index.indexOf(lastChecked), b = index.indexOf(anchor);
        if (a !== -1 && b !== -1) ids = [...ids, ...index.slice(Math.min(a, b), Math.max(a, b) + 1)];
      }
      lastChecked = anchor;
      setChecked(ids, checked);
      return;
    }
    const btn = e.target.closest("button");
    rowAction(el, btn?.dataset.act || (el.dataset.group ? "toggle" : "details"), btn);
  });
  $("#list").addEventListener("contextmenu", e => {
    const el = e.target.closest(".item");
    if (el) { e.preventDefault(); rowMenu(el, $('[data-act="menu"]', el)); }
  });
  $("#list").addEventListener("dblclick", e => {
    const el = e.target.closest(".item");
    if (!el || e.target.closest("input, .item-actions")) return;
    const t = state.tasks.get(Number(el.dataset.id));
    if (t?.status === "completed") act("open", t.id);
  });
  $("#btn-options").onclick = e => popover(e.currentTarget, $("#queue-options"));
  document.addEventListener("pointerdown", e => {
    if (!e.target.closest(".popover") && !menuAnchor?.contains(e.target)) closeMenu();
  });
  document.addEventListener("focusin", e => {
    if (!e.target.closest(".popover") && !menuAnchor?.contains(e.target)) closeMenu();
  });
  $(".main").addEventListener("scroll", () => closeMenu());
  window.addEventListener("resize", () => closeMenu());
  $("#btn-clear").onclick = async () => {
    closeMenu(true);
    const ids = [...state.tasks.values()].filter(t => t.status === "completed").map(t => t.id);
    await manage("remove", ids);
  };
}
