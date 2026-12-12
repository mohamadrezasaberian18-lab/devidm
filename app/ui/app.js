"use strict";
/* Devidm UI. No framework; every value coming from servers or the browser is escaped. */

const T = window.__TAURI__;
const invoke = T ? T.core.invoke : async () => { throw new Error("Devidm backend unavailable"); };
const listen = T ? T.event.listen : async () => {};
const appWindow = T ? T.window.getCurrentWindow() : null;

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];

/* ---------- brand: logos, start-up screen, loaders ---------- */
DEVIDM_BRAND.mount(); // fills every [data-logo] placeholder (title bar, splash, empty state)
const BOOT_AT = performance.now();
const reducedMotion = () => DEVIDM_BRAND.motion.effective() === "reduced";
const introEnabled = () => localStorage.getItem("devidm.intro") !== "off";
const INTRO_MS = 1800; // the logo animation takes about 1.7 s

/** Fade the start-up screen out once the app is ready (and the intro has had its moment). */
function dismissSplash() {
  const s = $("#splash");
  if (!s || s.classList.contains("out")) return;
  const hold = !introEnabled() ? 0 : reducedMotion() ? 250 : Math.max(0, INTRO_MS - (performance.now() - BOOT_AT));
  setTimeout(() => {
    s.classList.add("out");
    setTimeout(() => s.classList.add("gone"), 600);
  }, hold);
}
$("#splash").addEventListener("click", () => { $("#splash").classList.add("out"); setTimeout(() => $("#splash").classList.add("gone"), 600); });
if (!introEnabled()) $("#splash").classList.add("gone");

/* ---------- updates ---------- */
const autoUpdate = () => localStorage.getItem("devidm.autoupdate") !== "off";
let updFound = null;
async function checkUpdate(manual) {
  const state = $("#upd-state"), note = $("#upd-note"), install = $("#upd-install"), btn = $("#upd-check");
  btn.disabled = true; if (manual) { state.textContent = "Checking…"; note.textContent = ""; }
  try {
    const r = await invoke("check_update");
    updFound = r.available ? r : null;
    install.classList.toggle("hidden", !r.available);
    if (r.available) {
      state.textContent = `Version ${r.current}: update ${r.version} is available`;
      note.textContent = (r.notes || "").slice(0, 600);
      if (!manual) toast(`Devidm ${r.version} is available (Settings › Updates)`);
    } else state.textContent = `Version ${r.current}: you are up to date`;
  } catch (e) {
    if (manual) { state.textContent = "Could not check for updates"; note.textContent = String(e); }
  }
  btn.disabled = false;
}
async function installUpdate() {
  const bar = $("#upd-bar"), btn = $("#upd-install");
  const active = [...state.tasks.values()].filter((t) => t.status === "downloading").length;
  if (active && !(await T.dialog.ask(`${active} download(s) are running. They will be paused and resume after the update. Continue?`, { title: "Update Devidm", kind: "warning", okLabel: "Update", cancelLabel: "Not now" }))) return;
  btn.disabled = true; busy(btn, "Downloading…"); bar.classList.remove("hidden");
  await listen("devidm://update", ({ payload: p }) => { if (p.total) $("i", bar).style.width = Math.min(100, (p.downloaded / p.total) * 100) + "%"; });
  try { await invoke("install_update"); $("#upd-note").textContent = "Installing… Devidm will restart."; }
  catch (e) { btn.disabled = false; btn.textContent = "Install and restart"; bar.classList.add("hidden"); $("#upd-note").textContent = String(e); }
}
function initUpdates() {
  $("#upd-check").onclick = () => checkUpdate(true);
  $("#upd-install").onclick = installUpdate;
  $("#s-autoupd").checked = autoUpdate();
  $("#s-autoupd").onchange = (e) => localStorage.setItem("devidm.autoupdate", e.target.checked ? "on" : "off");
  if (T?.app?.getVersion) T.app.getVersion().then((v) => { if (!updFound) $("#upd-state").textContent = "Version " + v; }).catch(() => {});
  if (autoUpdate()) setTimeout(() => checkUpdate(false), 4000); // after start-up has settled
}

/** Puts the logo loader and a label in a button while something is being looked up. */
function busy(btn, label) {
  btn.replaceChildren();
  const l = document.createElement("span");
  l.className = "btn-loader";
  l.appendChild(DEVIDM_BRAND.mark("is-loader"));
  btn.append(l, label);
}
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));

/* ---------- formatting ---------- */
const UNITS = ["B", "KB", "MB", "GB", "TB"];
function bytes(n) {
  if (n == null) return "—";
  let i = 0, v = n;
  while (v >= 1024 && i < UNITS.length - 1) { v /= 1024; i++; }
  return `${v >= 100 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${UNITS[i]}`;
}
const speed = (n) => `${bytes(n)}/s`;
function duration(s) {
  if (s == null || !isFinite(s)) return "—";
  if (s < 60) return `${Math.max(1, Math.round(s))}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${Math.round(s % 60)}s`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.round((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.round((s % 86400) / 3600)}h`;
}
function when(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000), now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  return sameDay ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : d.toLocaleDateString([], { month: "short", day: "numeric" });
}
const pct = (t) => (t.total ? Math.min(100, (t.downloaded / t.total) * 100) : t.status === "completed" ? 100 : 0);

/* ---------- icons ---------- */
const ICON = {
  Video: '<svg viewBox="0 0 24 24"><rect x="3.5" y="6" width="12" height="12" rx="2.5"/><path d="m15.5 10.5 5-3v9l-5-3"/></svg>',
  Music: '<svg viewBox="0 0 24 24"><path d="M9 17.5V6l10-2v11.5"/><circle cx="6.5" cy="17.5" r="2.5"/><circle cx="16.5" cy="15.5" r="2.5"/></svg>',
  Archives: '<svg viewBox="0 0 24 24"><rect x="4" y="4" width="16" height="16" rx="3"/><path d="M12 4v3m0 2v2m0 2v2"/></svg>',
  Documents: '<svg viewBox="0 0 24 24"><path d="M7 3.5h7l4 4V20a.5.5 0 0 1-.5.5h-10A.5.5 0 0 1 7 20z"/><path d="M14 3.5V8h4M9.5 12.5h5M9.5 16h5"/></svg>',
  Programs: '<svg viewBox="0 0 24 24"><rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><path d="M3.5 9h17M7.5 13.5l2 1.5-2 1.5M12 16.5h4"/></svg>',
  Images: '<svg viewBox="0 0 24 24"><rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><circle cx="9" cy="10" r="1.6"/><path d="m4 17 5-4.5 4 3.5 3-2.5 4 3.5"/></svg>',
  Models: '<svg viewBox="0 0 24 24"><path d="M12 3.5 19.5 8v8L12 20.5 4.5 16V8z"/><path d="M4.8 8.2 12 12.5l7.2-4.3M12 12.5v8"/></svg>',
  Other: '<svg viewBox="0 0 24 24"><path d="M7 3.5h7l4 4V20a.5.5 0 0 1-.5.5h-10A.5.5 0 0 1 7 20z"/><path d="M14 3.5V8h4"/></svg>',
  pause: '<svg viewBox="0 0 24 24"><path d="M9 6v12M15 6v12"/></svg>',
  play: '<svg viewBox="0 0 24 24"><path d="M8 5.5v13l10-6.5z"/></svg>',
  retry: '<svg viewBox="0 0 24 24"><path d="M4.5 12a7.5 7.5 0 1 0 2.2-5.3M4.5 4.5v4h4"/></svg>',
  open: '<svg viewBox="0 0 24 24"><path d="M14 4.5h5.5V10M19.5 4.5 11 13M17 14v4.5a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-10a1 1 0 0 1 1-1h4.5"/></svg>',
  folder: '<svg viewBox="0 0 24 24"><path d="M3.5 7.5a2 2 0 0 1 2-2h4l2 2h7a2 2 0 0 1 2 2v7.5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z"/></svg>',
  trash: '<svg viewBox="0 0 24 24"><path d="M5 7h14M9 7V5h6v2M7 7l1 12h8l1-12"/></svg>',
  copy: '<svg viewBox="0 0 24 24"><rect x="8.5" y="8.5" width="11" height="11" rx="2"/><path d="M15.5 8.5V6a1.5 1.5 0 0 0-1.5-1.5H6A1.5 1.5 0 0 0 4.5 6v8A1.5 1.5 0 0 0 6 15.5h2.5"/></svg>',
};
const CATEGORIES = ["Video", "Music", "Archives", "Documents", "Programs", "Images", "Models", "Other"];

/* ---------- state ---------- */
const state = {
  tasks: new Map(),
  filter: "all",
  category: null,
  query: "",
  selected: null,
  history: new Array(120).fill(0),
  totalSpeed: 0,
  settings: null,
};

/* ---------- toasts ---------- */
function toast(msg) {
  const el = document.createElement("div");
  el.className = "toast";
  el.textContent = msg;
  $("#toasts").appendChild(el);
  setTimeout(() => { el.classList.add("out"); setTimeout(() => el.remove(), 300); }, 3200);
}
async function call(cmd, args) {
  try { return await invoke(cmd, args); } catch (e) { toast(String(e)); throw e; }
}

/* ---------- list ---------- */
function matches(t) {
  const f = state.filter;
  if (f === "active" && t.status !== "downloading") return false;
  if (f === "waiting" && !["paused", "queued"].includes(t.status)) return false;
  if (f === "completed" && t.status !== "completed") return false;
  if (f === "failed" && t.status !== "failed") return false;
  if (state.category && t.category !== state.category) return false;
  if (state.query) {
    const q = state.query.toLowerCase();
    if (!(t.name.toLowerCase().includes(q) || t.host.toLowerCase().includes(q) || t.url.toLowerCase().includes(q))) return false;
  }
  return true;
}

function statusText(t) {
  switch (t.status) {
    case "downloading":
      if (t.phase === "probing") return "Connecting";
      if (t.phase === "verifying") return "Verifying";
      if (t.phase === "finalizing") return "Finishing";
      return `${t.connections} connection${t.connections === 1 ? "" : "s"}`;
    case "queued": return "Queued";
    case "paused": return "Paused";
    case "completed": return t.checksum_verified ? "Verified" : `Completed ${when(t.completed_at)}`;
    case "failed": return t.error_code === "link_expired" ? "Link expired" : "Failed";
  }
  return t.status;
}

function rowHTML(t) {
  const primary =
    t.status === "downloading" || t.status === "queued" ? `<button data-act="pause" title="Pause">${ICON.pause}</button>`
    : t.status === "paused" ? `<button data-act="resume" title="Resume">${ICON.play}</button>`
    : t.status === "failed" ? `<button data-act="resume" title="Retry">${ICON.retry}</button>`
    : `<button data-act="open" title="Open">${ICON.open}</button>`;
  return `
    <div class="cat-icon">${ICON[t.category] || ICON.Other}</div>
    <div class="item-main">
      <div class="item-name"></div>
      <div class="item-meta"></div>
      <div class="bar"><i></i></div>
    </div>
    <div class="item-rate"><div class="speed"></div><div class="eta"></div></div>
    <div class="item-actions">${primary}<button data-act="folder" title="Show in folder">${ICON.folder}</button><button data-act="remove" title="Remove">${ICON.trash}</button></div>`;
}

function updateRow(el, t) {
  const sig = `${t.status}|${t.category}`;
  if (el.dataset.sig !== sig) {
    const finishedNow = el.dataset.sig?.startsWith("downloading") && t.status === "completed";
    el.innerHTML = rowHTML(t); el.dataset.sig = sig;
    if (finishedNow) { el.classList.add("just-done"); setTimeout(() => el.classList.remove("just-done"), 1500); }
  }
  $(".item-name", el).textContent = t.name;
  const sizeTxt = t.status === "completed" ? bytes(t.total) : `${bytes(t.downloaded)} of ${t.total != null ? bytes(t.total) : "unknown"}`;
  const badges = [];
  if (t.status === "failed") badges.push(`<span class="badge warn">${esc(statusText(t))}</span>`);
  else if (t.checksum_verified) badges.push(`<span class="badge solid">SHA-256 ✓</span>`);
  if (t.media && t.status !== "failed") badges.push(`<span class="badge">Video</span>`);
  if (t.resumable === false && t.status !== "completed") badges.push(`<span class="badge" title="The server does not allow resuming">No resume</span>`);
  $(".item-meta", el).innerHTML = `${badges.join("")}<span>${esc(t.host)}</span><span class="sep">·</span><span>${esc(sizeTxt)}</span>${t.status !== "failed" ? `<span class="sep">·</span><span>${esc(statusText(t))}</span>` : ""}`;
  const bar = $(".bar", el);
  bar.classList.toggle("paused", t.status !== "downloading");
  bar.classList.toggle("indeterminate", t.status === "downloading" && t.total == null);
  bar.classList.toggle("hidden", t.status === "completed");
  $(".bar i", el).style.width = `${pct(t)}%`;
  const sp = $(".speed", el), eta = $(".eta", el);
  if (t.status === "downloading") { sp.textContent = t.phase === "downloading" ? speed(t.speed) : "…"; eta.textContent = t.eta_secs != null ? `${duration(t.eta_secs)} left` : `${Math.floor(pct(t))}%`; }
  else if (t.status === "completed") { sp.textContent = ""; eta.textContent = when(t.completed_at); }
  else { sp.textContent = t.total ? `${Math.floor(pct(t))}%` : ""; eta.textContent = ""; }
  el.classList.toggle("selected", state.selected === t.id);
}

function render() {
  const list = $("#list");
  const visible = [...state.tasks.values()].filter(matches).sort((a, b) => b.id - a.id);
  const keep = new Set(visible.map((t) => String(t.id)));
  $$(".item", list).forEach((el) => { if (!keep.has(el.dataset.id)) el.remove(); });
  let prev = null;
  for (const t of visible) {
    let el = list.querySelector(`.item[data-id="${t.id}"]`);
    if (!el) { el = document.createElement("div"); el.className = "item"; el.dataset.id = t.id; }
    updateRow(el, t);
    const want = prev ? prev.nextSibling : list.firstChild;
    if (want !== el) list.insertBefore(el, want);
    prev = el;
  }
  $("#empty").classList.toggle("hidden", visible.length > 0);
  renderCounts();
  const titles = { all: "All downloads", active: "Downloading", waiting: "Paused & queued", completed: "Completed", failed: "Needs attention" };
  $("#list-title").textContent = state.category ? state.category : titles[state.filter];
  const total = visible.reduce((s, t) => s + (t.total || 0), 0);
  $("#list-sub").textContent = `${visible.length} item${visible.length === 1 ? "" : "s"}${total ? " · " + bytes(total) : ""}`;
}

function renderCounts() {
  const all = [...state.tasks.values()];
  const c = {
    all: all.length,
    active: all.filter((t) => t.status === "downloading").length,
    waiting: all.filter((t) => t.status === "paused" || t.status === "queued").length,
    completed: all.filter((t) => t.status === "completed").length,
    failed: all.filter((t) => t.status === "failed").length,
  };
  for (const [k, v] of Object.entries(c)) { const el = $(`[data-count="${k}"]`); if (el) el.textContent = v || ""; }
  const cats = $("#categories");
  if (!cats.childElementCount) {
    cats.innerHTML = CATEGORIES.map((n) => `<a class="nav" data-category="${n}">${ICON[n]}${n}<span class="count" data-cat-count="${n}"></span></a>`).join("");
  }
  for (const n of CATEGORIES) $(`[data-cat-count="${n}"]`).textContent = all.filter((t) => t.category === n).length || "";
  const active = all.filter((t) => t.status === "downloading");
  document.body.classList.toggle("busy", active.length > 0); // the title-bar logo's arrow keeps falling while downloads run
  const remaining = active.reduce((s, t) => s + (t.total ? t.total - t.downloaded : 0), 0);
  $("#stat-active").textContent = active.length;
  $("#stat-remaining").textContent = remaining ? `${bytes(remaining)} · ${state.totalSpeed ? duration(remaining / state.totalSpeed) : "—"}` : "—";
  $("#foot-speed").textContent = active.length ? speed(state.totalSpeed) : "Idle";
  $("#foot-sub").textContent = active.length ? `${active.length} downloading` : `${c.completed} completed`;
}

/* ---------- speed chart ---------- */
function drawChart() {
  const cv = $("#chart");
  const dpr = window.devicePixelRatio || 1;
  const w = cv.clientWidth, h = cv.clientHeight;
  if (!w) return;
  if (cv.width !== w * dpr) { cv.width = w * dpr; cv.height = h * dpr; }
  const ctx = cv.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  const css = getComputedStyle(document.documentElement);
  const fg = css.getPropertyValue("--text").trim(), line = css.getPropertyValue("--line").trim();
  const data = state.history;
  const max = Math.max(1024 * 64, ...data) * 1.15;
  ctx.strokeStyle = line; ctx.lineWidth = 1;
  for (let i = 1; i < 4; i++) { const y = Math.round((h * i) / 4) + 0.5; ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke(); }
  const step = w / (data.length - 1);
  ctx.beginPath();
  data.forEach((v, i) => { const x = i * step, y = h - (v / max) * (h - 6) - 1; i ? ctx.lineTo(x, y) : ctx.moveTo(x, y); });
  ctx.strokeStyle = fg; ctx.lineWidth = 1.6; ctx.lineJoin = "round"; ctx.stroke();
  ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath();
  const g = ctx.createLinearGradient(0, 0, 0, h);
  g.addColorStop(0, fg + "22"); g.addColorStop(1, fg + "00");
  ctx.fillStyle = g; ctx.fill();
  $("#stat-speed").textContent = speed(state.totalSpeed);
  const peak = Math.max(...data);
  $("#stat-peak").textContent = peak ? speed(peak) : "—";
}

/* ---------- details drawer ---------- */
const DIAG = {
  link_expired: ["The download address is no longer valid", ["Many sites issue links that expire after minutes or hours.", "Get a fresh link from the page (start the download again in the browser) and paste it below — finished segments are kept if the file is unchanged."]],
  timeout: ["The server stopped responding", ["Check your connection, VPN or proxy.", "Try fewer connections in this download's limits — some servers throttle parallel requests."]],
  connect: ["Couldn't connect to the server", ["The host may be down, blocked by a firewall, or require a proxy.", "If IPv6 is unreliable on your network, enable “IPv4 only” in Settings."]],
  network: ["The connection was interrupted", ["Devidm retried automatically with back-off. Press Retry to continue from where it stopped."]],
  throttled: ["The server is limiting connections", ["Devidm already reduces connections automatically when a server pushes back.", "Set this download to 1-2 connections below and press Retry, or try again later."]],
  stalled: ["No data arrived for too long", ["The server may be rate-limiting this connection. Reduce connections or retry later."]],
  disk_full: ["The disk is full", ["Free up space or choose another download folder, then press Retry. Downloaded data is kept."]],
  disk: ["The file couldn't be written", ["Check that the folder exists and you have permission to write there."]],
  remote_changed: ["The file on the server changed", ["Devidm will restart the download from the beginning so old and new data are never mixed."]],
  bad_range: ["The server stopped supporting resume", ["Retrying will download the file again from the start."]],
  checksum: ["The file didn't match its expected SHA-256", ["The file may be corrupted or tampered with. It was not marked complete. Retry, or verify the checksum you entered."]],
  size_mismatch: ["The server sent the wrong amount of data", ["Retry the download. If it repeats, the server is misreporting the file size."]],
  http: ["The server returned an error", ["Server-side (5xx) errors are usually temporary — retry later."]],
  media: ["The video site refused or changed", ["Sites change often. Updating the video tools (Settings › Video tools › Install or update) fixes most extraction errors.", "A bot check (“confirm you’re not a bot”), members-only or age-restricted video needs a signed-in account: turn on Settings › Video sign-in, then press Retry. Private and region-locked videos can't be downloaded."]],
  media_tools_missing: ["Video tools are not installed", ["Open Settings › Video tools and press “Install or update”. Your download stays in the list and will retry."]],
  drm: ["This video is DRM-protected", ["DRM-protected streams (for example Netflix or Disney+) are encrypted on purpose. Devidm does not bypass DRM, so this can't be downloaded."]],
};

async function openDrawer(id) {
  state.selected = id;
  $("#drawer").classList.remove("hidden");
  render();
  await refreshDrawer(true);
}
function closeDrawer() { state.selected = null; $("#drawer").classList.add("hidden"); render(); }

function kv(el, rows) {
  el.innerHTML = rows.filter(([, v]) => v !== undefined && v !== null && v !== "").map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join("");
}

async function refreshDrawer(full = false) {
  if (state.selected == null) return;
  let d;
  try { d = await invoke("task_detail", { id: state.selected }); } catch { return; }
  if (!d) return closeDrawer();
  const t = d.task;
  $("#d-icon").innerHTML = ICON[t.category] || ICON.Other;
  $("#d-name").textContent = t.name;
  $("#d-status").textContent = `${statusText(t)}${t.status === "downloading" && t.phase === "downloading" ? " · " + speed(t.speed) : ""}`;
  $("#d-bar").style.width = `${pct(t)}%`;
  $("#d-pct").textContent = `${t.total ? Math.floor(pct(t)) : t.status === "completed" ? 100 : 0}%`;
  $("#d-bytes").textContent = `${bytes(t.downloaded)} / ${t.total != null ? bytes(t.total) : "?"}`;

  const acts = [];
  if (["downloading", "queued"].includes(t.status)) acts.push(["pause", ICON.pause, "Pause"]);
  if (t.status === "paused") acts.push(["resume", ICON.play, "Resume"]);
  if (t.status === "failed") acts.push(["resume", ICON.retry, "Retry"]);
  if (t.status === "completed") acts.push(["open", ICON.open, "Open"]);
  acts.push(["folder", ICON.folder, "Folder"], ["copy", ICON.copy, "Copy link"], ["remove", ICON.trash, "Remove"]);
  $("#d-actions").innerHTML = acts.map(([a, i, l]) => `<button class="ghost small" data-act="${a}" data-id="${t.id}">${i}${l}</button>`).join("");

  drawSegments(d.segments, t.total);
  const active = d.segments.filter((s) => s.active).length;
  $("#d-seg-caption").textContent = d.segments.length ? `${d.segments.length} segment${d.segments.length === 1 ? "" : "s"}${active ? ` · ${active} active` : ""}` : t.status === "completed" ? "Assembled and verified on disk" : "Starts when the download begins";

  const p = d.probe || {};
  kv($("#d-kv"), [
    ["Status", statusText(t)],
    ["Speed", t.status === "downloading" ? speed(t.speed) : null],
    ["Time left", t.status === "downloading" ? duration(t.eta_secs) : null],
    ["Size", t.total != null ? `${bytes(t.total)} (${t.total.toLocaleString()} bytes)` : "Unknown"],
    ["Connections", t.status === "downloading" ? `${t.connections} of ${d.connection_limit} max (auto)` : `${d.connection_limit} max`],
    ["Peak connections", d.peak_connections ? String(d.peak_connections) : "—"],
    ["Retries", t.retries || null],
    ["Resumable", t.resumable == null ? null : t.resumable ? "Yes — server supports ranges" : "No — restarts if interrupted"],
    ["Protocol", p.http_version],
    ["Server", p.server],
    ["Host", t.host],
    ["Saved to", t.path || t.dir],
    ["Address", t.url],
    ["SHA-256", t.sha256 ? `${t.sha256}${t.checksum_verified ? "  ✓ matches" : ""}` : null],
    ["Added", t.created_at ? new Date(t.created_at * 1000).toLocaleString() : null],
    ["Notes", (d.notices || []).join(" ")],
  ]);
  kv($("#d-headers"), (p.headers || []).map(([k, v]) => [k, v]));

  const diag = t.status === "failed" ? DIAG[t.error_code] || ["Download failed", []] : null;
  $("#d-diag").classList.toggle("hidden", !diag);
  if (diag) $("#d-diag-body").innerHTML = `<b>${esc(diag[0])}</b>${esc(t.error || "")}<ul>${diag[1].map((x) => `<li>${esc(x)}</li>`).join("")}</ul>`;
  $("#d-refresh").classList.toggle("hidden", !(t.status === "failed" || t.status === "paused"));
  if (full) {
    $("#d-limit").value = d.speed_limit_kbps || 0;
    $("#d-conns").value = d.connection_limit;
    $("#d-refresh-url").value = "";
  }
}

function drawSegments(segs, total) {
  const cv = $("#d-segments");
  const dpr = window.devicePixelRatio || 1;
  const w = cv.clientWidth, h = cv.clientHeight;
  if (!w) return;
  cv.width = w * dpr; cv.height = h * dpr;
  const ctx = cv.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  const css = getComputedStyle(document.documentElement);
  ctx.fillStyle = css.getPropertyValue("--track").trim();
  ctx.fillRect(0, 0, w, h);
  if (!total) return;
  const fg = css.getPropertyValue("--fill").trim(), dim = css.getPropertyValue("--fill-dim").trim();
  for (const s of segs) {
    const x = (s.start / total) * w, done = ((s.pos - s.start) / total) * w;
    ctx.fillStyle = s.active ? fg : dim;
    ctx.fillRect(x, 0, Math.max(done, s.pos > s.start ? 1 : 0), h);
    ctx.fillStyle = css.getPropertyValue("--bg").trim();
    ctx.fillRect(x, 0, 1, h); // boundary tick
  }
}

/* ---------- actions ---------- */
async function act(action, id) {
  const t = state.tasks.get(id);
  switch (action) {
    case "pause": return call("pause_task", { id });
    case "resume": return call("resume_task", { id });
    case "folder": return call("show_in_folder", { id });
    case "copy":
      if (t?.url) await invoke("clip_suppress", { url: t.url }).catch(() => {}); // don't offer our own link back
      await navigator.clipboard.writeText(t?.url || "");
      return toast("Link copied");
    case "open": {
      let confirmed = false;
      if (t?.executable) {
        confirmed = await T.dialog.ask(`“${t.name}” is a program. Programs from the internet can harm your computer. Only open it if you trust where it came from.`, { title: "Open program?", kind: "warning", okLabel: "Open", cancelLabel: "Cancel" });
        if (!confirmed) return;
      }
      return call("open_file", { id, confirmed });
    }
    case "remove": {
      let deleteFile = false;
      if (t?.status === "completed") {
        deleteFile = await T.dialog.ask(`Also delete “${t.name}” from disk?\n\nChoose “Keep file” to only remove it from the list.`, { title: "Remove download", kind: "warning", okLabel: "Delete file", cancelLabel: "Keep file" });
      }
      if (state.selected === id) closeDrawer();
      return call("remove_task", { id, deleteFile });
    }
  }
}

/* ---------- add dialog ---------- */
let pendingHeaders = [], pendingSource = "manual";
function openAdd(prefill = {}) {
  $("#m-url").value = prefill.url || "";
  $("#m-name").value = prefill.file_name || "";
  $("#m-dir").value = ""; $("#m-sha").value = ""; $("#m-conns").value = "";
  $("#m-paused").checked = false;
  mErrClear();
  pendingHeaders = prefill.headers || [];
  pendingSource = prefill.source || "manual";
  resetMedia();
  $("#modal").classList.remove("hidden");
  setTimeout(() => (prefill.url ? $("#m-ok") : $("#m-url")).focus(), 30);
  if (prefill.media_hint) fetchMedia(); // a video link from the clipboard prompt: go straight to quality choices
}
function closeAdd() { $("#modal").classList.add("hidden"); }

/* ---------- video & audio options ---------- */
let media = null; // { info, url } once a link has been inspected
const mErr = (msg) => {
  const e = $("#m-error"); e.textContent = msg; e.classList.remove("hidden");
  $("#m-signin-row").classList.toggle("hidden", !String(msg).includes("Video sign-in"));
};
const mErrClear = () => { $("#m-error").classList.add("hidden"); $("#m-signin-row").classList.add("hidden"); };

function resetMedia() {
  media = null; hf = null;
  for (const id of ["#m-media", "#m-tools", "#m-hf", "#mh-choose"]) $(id).classList.add("hidden");
  $("#m-file-opts").classList.remove("hidden");
  $("#m-sha-field").classList.remove("hidden");
  $("#m-ok").textContent = "Download";
  $("#m-media-fetch").disabled = false;
  $("#m-media-fetch").textContent = "Video & audio options";
}

async function fetchMedia() {
  const urls = $("#m-url").value.split(/\s+/).filter(Boolean);
  mErrClear();
  if (urls.length !== 1 || !/^https?:\/\//i.test(urls[0])) return mErr("Paste one video address first.");
  const st = await invoke("media_tools_status").catch(() => null);
  if (!st?.yt_dlp) {
    $("#m-tools").classList.remove("hidden");
    $("#mt-install").classList.toggle("hidden", !st?.can_install);
    if (st && !st.can_install) $("#mt-text").textContent = "Install yt-dlp, FFmpeg and Deno and make sure they are on your PATH.";
    return;
  }
  const btn = $("#m-media-fetch");
  btn.disabled = true; busy(btn, "Looking…");
  try {
    const info = await invoke("media_inspect", { url: urls[0], playlist: false });
    if (!info.presets.length) throw new Error("No downloadable video or audio was found at this address.");
    media = { info, url: urls[0] };
    showMedia(info, st);
  } catch (e) { mErr(String(e)); }
  btn.disabled = false; btn.textContent = "Video & audio options";
}

function showMedia(info, st) {
  hf = null; $("#m-hf").classList.add("hidden");
  $("#m-media").classList.remove("hidden");
  $("#m-tools").classList.add("hidden");
  $("#m-file-opts").classList.add("hidden");
  $("#m-sha-field").classList.add("hidden");
  $("#mm-title").textContent = info.title;
  $("#mm-sub").textContent = [info.uploader, info.duration_secs ? duration(info.duration_secs) : null, info.extractor].filter(Boolean).join(" · ")
    + (st.ffmpeg ? "" : " — FFmpeg is missing, so separate video and audio can't be merged")
    + (/^youtube/i.test(info.extractor) && !st.js_runtime ? " — Deno is missing, so YouTube may offer fewer qualities (Settings › Video tools)" : "");
  const q = $("#mm-quality");
  q.innerHTML = "";
  for (const p of info.presets) {
    const o = document.createElement("option");
    o.value = p.id;
    o.textContent = p.label + (p.estimated_bytes ? `  (~${bytes(p.estimated_bytes)})` : "");
    q.appendChild(o);
  }
  const subs = $("#mm-subs");
  subs.innerHTML = '<option value="">None</option>';
  for (const l of info.subtitles) { const o = document.createElement("option"); o.value = l; o.textContent = l; subs.appendChild(o); }
  $("#mm-subs-field").classList.toggle("hidden", !info.subtitles.length);
  $("#mm-chap-row").classList.toggle("hidden", !info.has_chapters);
  $("#mm-list-row").classList.toggle("hidden", !info.is_playlist);
  $("#mm-list-n").textContent = info.playlist_count ?? "?";
  $("#m-ok").textContent = info.drm ? "Can't download (DRM)" : "Download";
  if (info.drm) mErr("This video is DRM-protected. Devidm does not bypass DRM.");
}

function mediaSpec() {
  const p = media.info.presets.find((x) => x.id === $("#mm-quality").value) || media.info.presets[0];
  const lang = $("#mm-subs").value;
  return {
    format: p.audio_only ? "" : p.format,
    audio_only: p.audio_only || null,
    container: p.audio_only ? null : $("#mm-container").value || null,
    subtitles: lang ? [lang] : [],
    embed_subtitles: !!lang,
    embed_metadata: $("#mm-meta").checked,
    embed_thumbnail: $("#mm-thumb").checked,
    embed_chapters: media.info.has_chapters && $("#mm-chap").checked,
    playlist: media.info.is_playlist && $("#mm-list").checked,
    sponsorblock: $("#mm-sb").checked,
    estimated_bytes: p.estimated_bytes || null,
  };
}

async function installMediaTools() {
  const btn = $("#mt-install");
  btn.disabled = true; busy(btn, "Installing…");
  $("#mt-bar").classList.remove("hidden");
  try {
    await invoke("media_install_tools");
    toast("Video tools installed");
    $("#m-tools").classList.add("hidden");
    await fetchMedia();
  } catch (e) { mErr(String(e)); }
  btn.disabled = false; btn.textContent = "Install video tools";
  $("#mt-bar").classList.add("hidden");
  $("#mt-step").textContent = "";
}

/* ---------- Hugging Face models ---------- */
let hf = null; // { ins, repo } once a repository has been listed
const HF_PAGE = /^https?:\/\/(www\.)?(huggingface\.co|hf\.co)\/(datasets\/)?[\w.-]+\/[\w.-]+(\/(tree|blob)\/[^\s?#]*)?\/?([?#]\S*)?$/i;
const HF_BARE = /^[\w.-]+\/[\w.-]+$/;

function openHf() {
  media = null;
  for (const id of ["#m-media", "#m-tools"]) $(id).classList.add("hidden");
  $("#m-hf").classList.remove("hidden");
  $("#m-file-opts").classList.add("hidden");
  $("#m-sha-field").classList.add("hidden");
  const v = $("#m-url").value.trim();
  if (HF_PAGE.test(v) || HF_BARE.test(v)) fetchHf(); else $("#mh-sub").textContent = "Paste a model page (huggingface.co/owner/name) or owner/name above, then list its files.";
}

async function fetchHf() {
  const v = $("#m-url").value.trim();
  mErrClear();
  if (!(HF_PAGE.test(v) || HF_BARE.test(v))) return mErr("Paste a Hugging Face model address first (huggingface.co/owner/name).");
  const btn = $("#mh-list");
  btn.disabled = true; busy(btn, "Listing…");
  try {
    const token = $("#mh-token").value.trim() || null;
    const ins = await invoke("hf_inspect", { repo: v, token });
    hf = { ins, repo: v };
    showHf(ins);
  } catch (e) { hf = null; $("#mh-choose").classList.add("hidden"); mErr(String(e)); }
  btn.disabled = false; btn.textContent = "List files";
}

function hfSelectedPaths() { return [...document.querySelectorAll("#mh-files input:checked")].map((i) => i.dataset.path); }
function hfUpdateTotal() {
  const sel = new Set(hfSelectedPaths());
  const total = hf.ins.files.filter((f) => sel.has(f.path)).reduce((n, f) => n + f.size, 0);
  $("#mh-total").textContent = `${sel.size} of ${hf.ins.files.length} files selected · ${bytes(total)}`;
  $("#m-ok").textContent = sel.size ? `Download ${sel.size} file${sel.size > 1 ? "s" : ""}` : "Choose files";
}

function showHf(ins) {
  $("#mh-title").textContent = ins.repo.id + (ins.repo.revision !== "main" ? ` @ ${ins.repo.revision}` : "");
  $("#mh-sub").textContent = `${ins.files.length} files · ${bytes(ins.total_bytes)} in total`;
  const sel = $("#mh-preset");
  sel.innerHTML = "";
  ins.presets.forEach((p, i) => {
    const o = document.createElement("option");
    o.value = i; o.textContent = `${p.label}  (${bytes(p.bytes)})`;
    sel.appendChild(o);
  });
  const list = $("#mh-files");
  list.innerHTML = "";
  for (const f of ins.files) {
    const row = document.createElement("label");
    row.className = "check";
    const cb = document.createElement("input");
    cb.type = "checkbox"; cb.dataset.path = f.path;
    cb.onchange = hfUpdateTotal;
    const name = document.createElement("span");
    name.className = "hf-name"; name.textContent = f.path;
    const size = document.createElement("span");
    size.className = "hf-size"; size.textContent = bytes(f.size) + (f.sha256 ? " ✓" : "");
    size.title = f.sha256 ? "Verified against the published SHA-256 after download" : "No published SHA-256 for this file";
    row.append(cb, name, size);
    list.appendChild(row);
  }
  const apply = () => {
    const paths = new Set(ins.presets[Number(sel.value)].paths);
    for (const cb of document.querySelectorAll("#mh-files input")) cb.checked = paths.has(cb.dataset.path);
    hfUpdateTotal();
  };
  sel.onchange = apply;
  apply();
  $("#mh-choose").classList.remove("hidden");
}

async function submitHf() {
  const paths = hfSelectedPaths();
  if (!paths.length) return mErr("Choose at least one file.");
  try {
    const r = await invoke("hf_add", { repo: hf.repo, paths, token: $("#mh-token").value.trim() || null, dir: $("#m-dir").value.trim() || null });
    closeAdd();
    toast(r.ids.length ? `${r.ids.length} model file${r.ids.length > 1 ? "s" : ""} added` + (r.skipped.length ? `, ${r.skipped.length} skipped` : "") : `Nothing to download: ${r.skipped[0] || "no files"}`);
  } catch (e) { mErr(String(e)); }
}

async function submitAdd() {
  if (hf) return submitHf();
  if (!media && HF_PAGE.test($("#m-url").value.trim()) && $("#m-hf").classList.contains("hidden")) {
    // A model page is not a file: offer its files instead of saving a web page.
    openHf();
    return;
  }
  if (media) {
    if (media.info.drm) return;
    try {
      await invoke("add_download", { req: {
        url: media.url,
        dir: $("#m-dir").value.trim() || null,
        start_paused: $("#m-paused").checked,
        media: mediaSpec(),
        headers: pendingHeaders,
        source: pendingSource,
      } });
      closeAdd();
      toast("Video added");
    } catch (e) { mErr(String(e)); }
    return;
  }
  const urls = $("#m-url").value.split(/\s+/).map((s) => s.trim()).filter(Boolean);
  const err = $("#m-error");
  if (!urls.length) { err.textContent = "Enter an address."; err.classList.remove("hidden"); return; }
  const bad = urls.find((u) => !/^https?:\/\//i.test(u));
  if (bad) { err.textContent = `Only http:// and https:// addresses are supported: ${bad}`; err.classList.remove("hidden"); return; }
  const conns = parseInt($("#m-conns").value, 10);
  try {
    for (const url of urls) {
      await invoke("add_download", { req: {
        url,
        dir: $("#m-dir").value.trim() || null,
        file_name: urls.length === 1 ? $("#m-name").value.trim() || null : null,
        expected_sha256: urls.length === 1 ? $("#m-sha").value.trim() || null : null,
        connections: conns > 0 ? conns : null,
        start_paused: $("#m-paused").checked,
        headers: pendingHeaders,
        source: pendingSource,
      } });
    }
    closeAdd();
    toast(urls.length > 1 ? `${urls.length} downloads added` : "Download added");
  } catch (e) { err.textContent = String(e); err.classList.remove("hidden"); }
}

/* ---------- settings ---------- */
function applyTheme(theme) {
  const t = theme === "system" ? (matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark") : theme;
  document.documentElement.dataset.theme = t;
  drawChart();
}
async function loadSettings() {
  const s = await invoke("get_settings");
  state.settings = s;
  const e = s.engine, a = s.app;
  $("#s-dir").value = e.download_dir;
  $("#s-organize").checked = e.organize_by_category;
  $("#s-concurrent").value = e.max_concurrent;
  $("#s-conns").value = e.connections_per_download;
  $("#s-limit").value = e.speed_limit_kbps;
  $("#s-retries").value = e.max_retries;
  $("#s-sha").checked = e.compute_sha256;
  $("#s-autoresume").checked = e.auto_resume;
  $("#s-proxy").value = e.proxy || "";
  $("#s-ua").value = e.user_agent;
  $("#s-stall").value = e.stall_timeout_secs;
  $("#s-ipv4").checked = e.ipv4_only;
  const si = e.media_sign_in || { kind: "off" };
  const choice = si.kind === "browser" ? si.browser : si.kind === "cookies_file" ? "file" : si.kind === "extension" ? "extension" : "off";
  const sel = $("#s-signin");
  // A browser set outside this screen (settings.json) is kept rather than silently dropped.
  if (![...sel.options].some((o) => o.value === choice)) sel.add(new Option(choice, choice));
  sel.value = choice;
  $("#s-cookies").value = si.kind === "cookies_file" ? si.path : "";
  signInUI();
  $("#s-sched").checked = a.schedule.enabled;
  $("#s-sched-start").value = a.schedule.start;
  $("#s-sched-stop").value = a.schedule.stop;
  $("#s-tray").checked = a.close_to_tray;
  $("#s-notify").checked = a.notify_on_complete;
  $("#s-confirm").checked = a.confirm_browser_downloads;
  $("#s-clip").checked = a.clipboard_monitor;
  $$("#s-theme button").forEach((b) => b.classList.toggle("on", b.dataset.v === a.theme));
  $("#after-completion").value = a.after_completion;
  applyTheme(a.theme);
}
async function saveSettings() {
  const s = state.settings;
  const num = (sel, d) => { const v = parseInt($(sel).value, 10); return isNaN(v) ? d : v; };
  const engine = { ...s.engine,
    download_dir: $("#s-dir").value.trim() || s.engine.download_dir,
    organize_by_category: $("#s-organize").checked,
    max_concurrent: num("#s-concurrent", 3),
    connections_per_download: num("#s-conns", 16),
    speed_limit_kbps: Math.max(0, num("#s-limit", 0)),
    max_retries: num("#s-retries", 10),
    compute_sha256: $("#s-sha").checked,
    auto_resume: $("#s-autoresume").checked,
    proxy: $("#s-proxy").value.trim() || null,
    user_agent: $("#s-ua").value.trim() || s.engine.user_agent,
    stall_timeout_secs: num("#s-stall", 30),
    ipv4_only: $("#s-ipv4").checked,
    media_sign_in: signInChoice(),
  };
  const app = { ...s.app,
    theme: $("#s-theme button.on")?.dataset.v || "dark",
    close_to_tray: $("#s-tray").checked,
    notify_on_complete: $("#s-notify").checked,
    confirm_browser_downloads: $("#s-confirm").checked,
    clipboard_monitor: $("#s-clip").checked,
    after_completion: $("#after-completion").value,
    schedule: { enabled: $("#s-sched").checked, start: $("#s-sched-start").value || "02:00", stop: $("#s-sched-stop").value || "" },
  };
  try { await call("save_settings", { engine, app }); } catch { return; } // `call` showed why
  await loadSettings();
  toast("Settings saved");
}

const SIGNIN_NOTES = {
  off: "Without a sign-in, a bot check usually clears by itself later, or from another network. VPNs and shared connections are asked most often.",
  extension: "Save this, then in the browser you watch YouTube in, open the Devidm extension and turn on “Share my YouTube sign-in”. The extension sends Devidm that browser’s youtube.com cookies and nothing else, and keeps them up to date while the browser is open. Turn it off there, or choose something else here, and Devidm deletes its copy. Only YouTube is shared this way.",
  firefox: "Sign in to the site in Firefox, then close Firefox once so the sign-in is saved. Devidm reads it each time it looks up or downloads a video. Chrome, Edge, Brave and Opera encrypt their sign-ins so other programs can't read them; for those, choose them above (it works through the Devidm extension).",
  file: "Export the site's cookies with a cookies.txt browser extension and choose the file. Sites expire exported sign-ins, so export again if the bot check comes back. Keep the file private: whoever has it is signed in as you.",
};
function signInUI() {
  const v = $("#s-signin").value;
  $("#s-cookies-field").classList.toggle("hidden", v !== "file");
  $("#s-signin-note").textContent = SIGNIN_NOTES[v] || SIGNIN_NOTES.firefox;
  showSharedSignIn();
}
function signInChoice() {
  const v = $("#s-signin").value;
  if (v === "off") return { kind: "off" };
  if (v === "extension") return { kind: "extension" };
  if (v === "file") return { kind: "cookies_file", path: $("#s-cookies").value.trim() };
  return { kind: "browser", browser: v };
}
const BROWSER_NAMES = { chrome: "Chrome", edge: "Edge", brave: "Brave", opera: "Opera", firefox: "Firefox" };
// What the extension has shared, under the choice. `info` comes with the devidm://sign-in event;
// otherwise it is asked for.
async function showSharedSignIn(info) {
  const el = $("#s-signin-status");
  const saved = state.settings?.engine.media_sign_in?.kind === "extension";
  const on = $("#s-signin").value === "extension" && saved;
  el.classList.toggle("hidden", !on);
  if (!on) return;
  if (info === undefined) info = await invoke("shared_sign_in").catch(() => null);
  if (info) {
    const mins = Math.max(0, Math.round((Date.now() / 1000 - info.updated_at) / 60));
    const when = mins < 1 ? "just now" : mins < 60 ? `${mins} min ago` : mins < 2880 ? `${Math.round(mins / 60)} h ago` : `${Math.round(mins / 1440)} days ago`;
    el.textContent = `Signed in through ${BROWSER_NAMES[info.browser] || "your browser"} · updated ${when} (${info.cookies} cookies).`;
  } else {
    el.textContent = "Nothing shared yet. Open the Devidm extension in your browser and turn on “Share my YouTube sign-in”. The Browser page connects the extension if it isn’t yet.";
  }
}
function openSignInSettings() {
  closeAdd();
  showView("settings");
  requestAnimationFrame(() => { $("#signin-card").scrollIntoView({ block: "center" }); $("#s-signin").focus(); });
}

/* ---------- video tools (settings) ---------- */
async function loadTools() {
  const st = await invoke("media_tools_status").catch(() => null);
  if (!st) return;
  const deno = st.js_runtime === "deno" ? "Installed" : st.js_runtime ? `Using ${st.js_runtime === "node" ? "Node.js" : st.js_runtime}` : "Missing";
  const rows = [["yt-dlp", st.yt_dlp ? "Installed" : "Missing", st.yt_dlp], ["FFmpeg", st.ffmpeg ? "Installed" : "Missing", st.ffmpeg], ["Deno", deno, !!st.js_runtime]];
  $("#tools-status").innerHTML = rows.map(([k, v, ok]) => `<div class="${ok ? "ok" : ""}"><span>${esc(k)}</span><span>${esc(v)}</span></div>`).join("");
  $("#tools-install").classList.toggle("hidden", !st.can_install);
  if (!st.can_install) $("#tools-note").textContent = "Install yt-dlp, FFmpeg and Deno and make sure they are on your PATH.";
}
async function installToolsFromSettings() {
  const btn = $("#tools-install");
  btn.disabled = true; busy(btn, "Installing…");
  $("#tools-error").classList.add("hidden");
  $("#tools-bar i").style.width = "0%";
  $("#tools-bar").classList.remove("hidden");
  try {
    await invoke("media_install_tools");
    toast("Video tools are up to date");
  } catch (e) {
    $("#tools-error").textContent = String(e);
    $("#tools-error").classList.remove("hidden");
  }
  btn.disabled = false; btn.textContent = "Install or update";
  $("#tools-bar").classList.add("hidden");
  $("#tools-step").textContent = "";
  loadTools();
}

/* ---------- browser view ---------- */
async function loadBrowser() {
  let st;
  try { st = await invoke("browser_status"); } catch { return; }
  const recent = st.last_contact && Date.now() / 1000 - st.last_contact < 3600;
  $("#browser-dot").classList.toggle("on", !!recent);
  const rows = [
    ["Helper", st.host_found ? "Installed" : "Missing", st.host_found],
    ["Extension", recent ? "Connected" : "Not seen yet", recent],
    ...st.registered.map(([n, ok]) => [n, ok ? "Registered" : "Not registered", ok]),
  ];
  $("#browser-status").innerHTML = rows.map(([k, v, ok]) => `<div class="${ok ? "ok" : ""}"><span>${esc(k)}</span><span>${esc(v)}</span></div>`).join("");
}

/* ---------- navigation ---------- */
function showView(name) {
  $$(".view").forEach((v) => v.classList.add("hidden"));
  $(`#view-${name}`).classList.remove("hidden");
  $$(".nav").forEach((n) => n.classList.remove("active"));
  if (name === "downloads") {
    const sel = state.category ? `[data-category="${state.category}"]` : `[data-filter="${state.filter}"]`;
    $(sel)?.classList.add("active");
  } else {
    $(`[data-view="${name}"]`).classList.add("active");
    closeDrawer();
  }
  if (name === "browser") loadBrowser();
  if (name === "settings") { loadSettings(); loadTools(); }
  if (name === "downloads") requestAnimationFrame(drawChart);
}

/* ---------- events ---------- */
function bind() {
  $("#win-min").onclick = () => appWindow?.minimize();
  $("#win-max").onclick = () => appWindow?.toggleMaximize();
  $("#win-close").onclick = () => appWindow?.close();

  $(".sidebar").addEventListener("click", (e) => {
    const n = e.target.closest(".nav");
    if (!n) return;
    if (n.dataset.view) return showView(n.dataset.view);
    state.filter = n.dataset.filter || "all";
    state.category = n.dataset.category || null;
    showView("downloads");
    render();
  });

  $("#list").addEventListener("click", (e) => {
    const item = e.target.closest(".item");
    if (!item) return;
    const id = Number(item.dataset.id);
    const btn = e.target.closest("button[data-act]");
    if (btn) { e.stopPropagation(); return act(btn.dataset.act, id); }
    state.selected === id ? closeDrawer() : openDrawer(id);
  });
  $("#list").addEventListener("dblclick", (e) => {
    const item = e.target.closest(".item");
    if (!item || e.target.closest("button")) return;
    const t = state.tasks.get(Number(item.dataset.id));
    if (t?.status === "completed") act("open", t.id);
  });
  $("#d-actions").addEventListener("click", (e) => {
    const b = e.target.closest("button[data-act]");
    if (b) act(b.dataset.act, Number(b.dataset.id)).then(() => refreshDrawer());
  });
  $("#d-close").onclick = closeDrawer;
  $("#d-refresh-go").onclick = async () => {
    const url = $("#d-refresh-url").value.trim();
    if (url) { await call("refresh_url", { id: state.selected, url }); toast("Address updated — resuming"); }
  };
  $("#d-limits-save").onclick = async () => {
    const lim = parseInt($("#d-limit").value, 10) || 0, conns = parseInt($("#d-conns").value, 10) || null;
    await call("set_task_limits", { id: state.selected, speedLimitKbps: lim, connections: conns });
    toast("Limits applied");
  };

  $("#m-media-fetch").onclick = fetchMedia;
  $("#m-hf-fetch").onclick = openHf;
  $("#mh-list").onclick = fetchHf;
  $("#mt-install").onclick = installMediaTools;
  $("#tools-install").onclick = installToolsFromSettings;
  const motionUI = () => {
    const m = DEVIDM_BRAND.motion;
    $$("#s-motion button").forEach((b) => b.classList.toggle("on", b.dataset.v === m.setting()));
    $("#s-motion-note").textContent = m.setting() === "system" && m.systemReduced()
      ? "Windows has “Animation effects” turned off, so Devidm is not animating. Choose “Always animate” to see the logo animations here, or turn them on in Windows Settings › Accessibility › Visual effects."
      : m.effective() === "reduced" ? "Movement is reduced; loaders only fade." : "";
  };
  $$("#s-motion button").forEach((b) => (b.onclick = () => { DEVIDM_BRAND.motion.set(b.dataset.v); motionUI(); }));
  motionUI();
  initUpdates();
  $("#s-intro").checked = introEnabled();
  $("#s-intro").onchange = (e) => localStorage.setItem("devidm.intro", e.target.checked ? "on" : "off");
  $("#m-url").addEventListener("input", () => { if (media) resetMedia(); }); // a different link needs fresh options
  $("#btn-add").onclick = () => openAdd();
  $("#m-cancel").onclick = closeAdd;
  $("#m-ok").onclick = submitAdd;
  $("#modal").addEventListener("mousedown", (e) => { if (e.target.id === "modal") closeAdd(); });
  $("#m-dir-pick").onclick = async () => { const d = await T.dialog.open({ directory: true }); if (d) $("#m-dir").value = d; };
  $("#s-dir-pick").onclick = async () => { const d = await T.dialog.open({ directory: true }); if (d) $("#s-dir").value = d; };
  $("#s-cookies-pick").onclick = async () => {
    const f = await T.dialog.open({ title: "Choose a cookies.txt file", filters: [{ name: "Cookies file", extensions: ["txt"] }, { name: "All files", extensions: ["*"] }] });
    if (f) $("#s-cookies").value = f;
  };
  $("#s-signin").onchange = signInUI;
  $("#m-signin").onclick = openSignInSettings;
  $("#btn-save-settings").onclick = saveSettings;
  $("#s-theme").addEventListener("click", (e) => {
    const b = e.target.closest("button"); if (!b) return;
    $$("#s-theme button").forEach((x) => x.classList.toggle("on", x === b));
    applyTheme(b.dataset.v);
  });
  $("#btn-pause-all").onclick = () => call("pause_all");
  $("#btn-resume-all").onclick = () => call("resume_all");
  $("#btn-clear").onclick = () => call("clear_completed");
  $("#after-completion").onchange = (e) => call("set_after_completion", { action: e.target.value }).then(() => toast(e.target.value === "none" ? "No action after downloads" : `Will ${e.target.selectedOptions[0].text.toLowerCase()} when all downloads finish`));
  $("#btn-register").onclick = async () => { await call("register_browser"); await loadBrowser(); toast("Browsers connected"); };
  $("#btn-ext-folder").onclick = () => call("open_extension_folder");
  $("#search").addEventListener("input", (e) => { state.query = e.target.value.trim(); render(); });

  document.addEventListener("keydown", (e) => {
    const typing = /INPUT|TEXTAREA|SELECT/.test(document.activeElement?.tagName);
    if (e.key === "Escape") { if (!$("#modal").classList.contains("hidden")) closeAdd(); else closeDrawer(); }
    if (e.ctrlKey && e.key.toLowerCase() === "n") { e.preventDefault(); openAdd(); }
    if (e.ctrlKey && e.key.toLowerCase() === "k") { e.preventDefault(); $("#search").focus(); }
    if (e.key === "Enter" && e.ctrlKey && !$("#modal").classList.contains("hidden")) submitAdd();
    if (!typing && e.key === "Delete" && state.selected != null) act("remove", state.selected);
    if (!typing && e.key === " " && state.selected != null) {
      e.preventDefault();
      const t = state.tasks.get(state.selected);
      act(t?.status === "downloading" || t?.status === "queued" ? "pause" : "resume", state.selected);
    }
  });
  // Paste a link anywhere → add dialog
  document.addEventListener("paste", (e) => {
    if (/INPUT|TEXTAREA/.test(document.activeElement?.tagName)) return;
    const text = e.clipboardData.getData("text").trim();
    if (/^https?:\/\//i.test(text)) openAdd({ url: text });
  });
  // Drag a link from the browser onto the window
  document.addEventListener("dragover", (e) => { e.preventDefault(); document.body.classList.add("dragging"); });
  document.addEventListener("dragleave", (e) => { if (!e.relatedTarget) document.body.classList.remove("dragging"); });
  document.addEventListener("drop", (e) => {
    e.preventDefault(); document.body.classList.remove("dragging");
    const text = (e.dataTransfer.getData("text/uri-list") || e.dataTransfer.getData("text/plain") || "").split("\n").filter((l) => /^https?:\/\//i.test(l.trim())).join("\n");
    if (text) openAdd({ url: text });
  });
  addEventListener("resize", () => drawChart());
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => { if (state.settings?.app.theme === "system") applyTheme("system"); });
}

async function init() {
  bind();
  try {
    $("#about").textContent = `Devidm ${await invoke("app_version")} · Rust engine · Tauri`;
    await loadSettings();
    for (const t of await invoke("list_tasks")) state.tasks.set(t.id, t);
  } catch (e) { toast(String(e)); }
  render();
  drawChart();
  loadBrowser();
  dismissSplash(); // the interface is ready; let the logo finish its moment, then reveal it

  await listen("devidm://event", ({ payload: ev }) => {
    switch (ev.type) {
      case "tick":
        for (const t of ev.tasks) state.tasks.set(t.id, t);
        state.totalSpeed = ev.total_speed;
        break;
      case "changed": case "completed": case "failed":
        state.tasks.set(ev.task.id, ev.task);
        if (ev.type === "failed") toast(`${ev.task.name}: ${ev.task.error}`);
        break;
      case "removed": state.tasks.delete(ev.id); break;
      case "queue_idle":
        state.totalSpeed = 0;
        $("#after-completion").value = "none";
        break;
    }
    render();
    if (state.selected != null && ev.type !== "tick") refreshDrawer();
  });
  await listen("devidm://prompt-add", ({ payload }) => openAdd(payload));
  await listen("devidm://sign-in", ({ payload }) => showSharedSignIn(payload ?? null));
  await listen("devidm://media-tools", ({ payload: p }) => {
    // The dialog and Settings › Video tools both show install progress; only one is on screen.
    for (const k of ["mt", "tools"]) {
      $(`#${k}-step`).textContent = p.total ? `${p.step} · ${bytes(p.done)} of ${bytes(p.total)}` : p.step;
      if (p.total) $(`#${k}-bar i`).style.width = `${Math.min(100, (p.done / p.total) * 100)}%`;
    }
  });

  // Speed history + chart at a steady 2 Hz; drawer refresh while open.
  setInterval(() => {
    const anyActive = [...state.tasks.values()].some((t) => t.status === "downloading");
    if (!anyActive) state.totalSpeed = 0;
    state.history.push(state.totalSpeed);
    state.history.shift();
    if (!$("#view-downloads").classList.contains("hidden")) drawChart();
    if (state.selected != null) refreshDrawer();
  }, 500);
}

// Debug/inspection handle (read-only use from devtools and UI tests).
window.__devidm = { state, render, drawChart, openDrawer, showView };
init();
