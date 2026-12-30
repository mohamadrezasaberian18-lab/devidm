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
const INTRO_MS = 750;

/** Fade the start-up screen out once the app is ready (and the intro has had its moment). */
function dismissSplash() {
  const s = $("#splash");
  if (!s || s.classList.contains("out")) return;
  const hold = !introEnabled() ? 0 : reducedMotion() ? 0 : Math.max(0, INTRO_MS - (performance.now() - BOOT_AT));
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
  s = Math.max(1, Math.round(s));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}
function when(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000), now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  return sameDay ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : d.toLocaleDateString([], { month: "short", day: "numeric" });
}
const pct = t => t.status === "completed" ? 100
  : t.total ? Math.min(100, t.downloaded / t.total * 100) : t.fileProgress || 0;

/* ---------- icons ---------- */
const ICON = {
  all: '<svg viewBox="0 0 24 24"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/></svg>',
  download: '<svg viewBox="0 0 24 24"><path d="M12 3v12m-5-5 5 5 5-5M4 16v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3"/></svg>',
  plus: '<svg viewBox="0 0 24 24"><path d="M12 4v16M4 12h16"/></svg>',
  waiting: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M10 9v6m4-6v6"/></svg>',
  complete: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="m8 12 3 3 5-6"/></svg>',
  alert: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5m0 3.5h.01"/></svg>',
  layers: '<svg viewBox="0 0 24 24"><path d="m12 3 10 5-10 5L2 8l10-5ZM2 12.5l10 5 10-5m-20 4.5 10 5 10-5"/></svg>',
  chevron: '<svg viewBox="0 0 24 24"><path d="m6 9 6 6 6-6"/></svg>',
  down: '<svg viewBox="0 0 24 24"><path d="M12 4v16m-6-6 6 6 6-6"/></svg>',
  link: '<svg viewBox="0 0 24 24"><path d="m10 14 4-4M7.5 10.5l-3 3a4.25 4.25 0 0 0 6 6l3-3m3-3 3-3a4.25 4.25 0 0 0-6-6l-3 3"/></svg>',
  menu: '<svg viewBox="0 0 24 24"><path d="M4 6h16M4 12h16M4 18h16"/></svg>',
  more: '<svg viewBox="0 0 24 24" class="dots"><circle cx="5" cy="12" r="1.4"/><circle cx="12" cy="12" r="1.4"/><circle cx="19" cy="12" r="1.4"/></svg>',
  clock: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>',
  gauge: '<svg viewBox="0 0 24 24"><path d="M3 18a10 10 0 1 1 18 0H3zm9-4 5-5"/></svg>',
  activity: '<svg viewBox="0 0 24 24"><path d="M2 12h5l3-8 4 16 3-8h5"/></svg>',
  search: '<svg viewBox="0 0 24 24"><circle cx="10.5" cy="10.5" r="7"/><path d="m16 16 5 5"/></svg>',
  close: '<svg viewBox="0 0 24 24"><path d="M6 6l12 12M6 18 18 6"/></svg>',
  globe: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c5 4 5 14 0 18M12 3c-5 4-5 14 0 18"/></svg>',
  settings: '<svg viewBox="0 0 24 24"><path d="m9.5 4 .5-2h4l.5 2 2.5 1.5 2-.5 2 3.5-1.5 1.7v3.6l1.5 1.7-2 3.5-2-.5-2.5 1.5-.5 2h-4l-.5-2L7 18.5l-2 .5-2-3.5 1.5-1.7v-3.6L3 8.5 5 5l2 .5L9.5 4Z"/><circle cx="12" cy="12" r="3.3"/></svg>',
  edit: '<svg viewBox="0 0 24 24"><path d="m4 16 12-12a2.8 2.8 0 0 1 4 4L8 20l-5 1 1-5ZM14 6l4 4"/></svg>',
  info: '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-9h.01"/></svg>',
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

for (const el of $$("[data-icon]")) el.innerHTML = ICON[el.dataset.icon];

/* ---------- state ---------- */
const state = {
  tasks: new Map(),
  filter: "all",
  category: null,
  query: "",
  selected: null,
  checked: new Set(),
  collapsed: new Set(),
  sort: "added",
  direction: -1,
  view: "downloads",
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
  if ($("#toasts").childElementCount > 3) $("#toasts").firstElementChild.remove();
  setTimeout(() => { el.classList.add("out"); setTimeout(() => el.remove(), 300); }, 3200);
}
async function call(cmd, args) {
  try {
    await invoke(cmd, args);
    return true;
  } catch (e) {
    toast(String(e));
    return false;
  }
}

/* ---------- speed chart ---------- */
let chartIndex = null;
function inspectChart(index) {
  chartIndex = index == null ? null : Math.max(0, Math.min(state.history.length - 1, index));
  drawChart();
}

function bindChart() {
  const cv = $("#chart");
  cv.onpointermove = e => {
    const at = Math.round((e.clientX - cv.getBoundingClientRect().left - 4) * (state.history.length - 1) / Math.max(1, cv.clientWidth - 8));
    if (at !== chartIndex) inspectChart(at);
  };
  cv.onpointerleave = cv.onblur = () => inspectChart(null);
  cv.onkeydown = e => {
    const end = state.history.length - 1;
    const i = chartIndex ?? end;
    const targets = { ArrowLeft: i - 1, ArrowRight: i + 1, Home: 0, End: end, Escape: null };
    if (!Object.hasOwn(targets, e.key)) return;
    e.preventDefault();
    e.stopPropagation();
    inspectChart(targets[e.key]);
  };
  new ResizeObserver(drawChart).observe(cv);
}

function drawChart() {
  const cv = $("#chart");
  const dpr = window.devicePixelRatio || 1;
  const w = cv.clientWidth, h = cv.clientHeight;
  if (!w) return;
  if (cv.width !== Math.round(w * dpr) || cv.height !== Math.round(h * dpr)) {
    cv.width = Math.round(w * dpr);
    cv.height = Math.round(h * dpr);
  }
  const ctx = cv.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  const css = getComputedStyle(document.documentElement);
  const color = css.getPropertyValue("--accent").trim();
  const data = state.history;
  const peak = Math.max(...data, state.totalSpeed);
  const max = Math.max(1024, peak) * 1.12;
  const step = (w - 8) / (data.length - 1);
  ctx.strokeStyle = css.getPropertyValue("--line-2").trim();
  ctx.lineWidth = 1;
  ctx.setLineDash([2, 4]);
  for (let i = 0; i < 4; i++) {
    const y = Math.round(4 + ((h - 8) * i) / 3) + .5;
    ctx.beginPath();
    ctx.moveTo(0, y);
    ctx.lineTo(w, y);
    ctx.stroke();
  }
  ctx.setLineDash([]);
  ctx.beginPath();
  const y = i => h - 4 - data[i] / max * (h - 7);
  ctx.moveTo(4, y(0));
  for (let i = 1; i < data.length; i++) {
    const mid = 4 + (i - .5) * step;
    ctx.bezierCurveTo(mid, y(i - 1), mid, y(i), 4 + i * step, y(i));
  }
  ctx.strokeStyle = color;
  ctx.lineWidth = 1.8;
  ctx.stroke();
  ctx.lineTo(w - 4, h);
  ctx.lineTo(4, h);
  ctx.closePath();
  const gradient = ctx.createLinearGradient(0, 0, 0, h);
  gradient.addColorStop(0, color + "50"); gradient.addColorStop(1, color + "02");
  ctx.fillStyle = gradient;
  ctx.fill();
  ctx.beginPath();
  ctx.arc(w - 4, y(data.length - 1), 3, 0, Math.PI * 2);
  ctx.fillStyle = color;
  ctx.fill();
  const tooltip = $("#chart-value");
  tooltip.classList.toggle("hidden", chartIndex == null);
  if (chartIndex != null) {
    const x = 4 + chartIndex * step;
    ctx.beginPath();
    ctx.lineWidth = 1;
    ctx.moveTo(x, 4);
    ctx.lineTo(x, h - 4);
    ctx.stroke();
    ctx.beginPath();
    ctx.arc(x, y(chartIndex), 3.5, 0, Math.PI * 2);
    ctx.fill();
    const ago = (data.length - chartIndex - 1) / 2;
    tooltip.textContent = `${ago ? ago + "s ago" : "Now"} · ${speed(data[chartIndex])}`;
    tooltip.style.left = `${x}px`;
  }
  const [value, unit] = speed(state.totalSpeed).split(" ");
  $("#stat-speed").innerHTML = `${value} <span>${unit}</span>`;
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
  renderSelection();
  await refreshDrawer(true);
}
function closeDrawer() { state.selected = null; $("#drawer").classList.add("hidden"); renderSelection(); }

function kv(el, rows) {
  el.innerHTML = rows.filter(([, v]) => v !== undefined && v !== null && v !== "").map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join("");
}

async function refreshDrawer(full = false) {
  if (state.selected == null) return;
  let d;
  try { d = await invoke("task_detail", { id: state.selected }); } catch { return; }
  if (!d) return closeDrawer();
  const t = d.task;
  if (state.selected !== t.id) return;
  $("#d-icon").dataset.category = t.category;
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
  if (full || $("#d-actions").dataset.status !== t.status) {
    $("#d-actions").dataset.status = t.status;
    $("#d-actions").innerHTML = acts.map(([a, i, l]) => `<button class="ghost small" data-act="${a}" data-id="${t.id}">${i}${l}</button>`).join("");

  }
  $("#d-segment-section").classList.toggle("hidden", !d.segments.length);
  $("#d-server-section").classList.toggle("hidden", !d.probe?.headers?.length);
  $("#d-limit-section").classList.toggle("hidden", t.status === "completed" || t.media);
  drawSegments(d.segments, t.total);
  const active = d.segments.filter((s) => s.active).length;
  $("#d-seg-caption").textContent = d.segments.length ? `${d.segments.length} segment${d.segments.length === 1 ? "" : "s"}${active ? ` · ${active} active` : ""}` : t.status === "completed" ? "Assembled and verified on disk" : "Starts when the download begins";

  const p = d.probe || {};
  kv($("#d-kv"), [
    ["Status", statusText(t)],
    ["Group", t.group?.name],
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
async function copyLinks(ids) {
  const links = ids.map(id => state.tasks.get(id)?.url).filter(Boolean);
  if (!links.length) return;
  try {
    const text = links.join("\n");
    if (links.length === 1) await invoke("clip_suppress", { url: text }).catch(() => {});
    await navigator.clipboard.writeText(text);
    toast(links.length === 1 ? "Link copied" : `${links.length} links copied`);
  } catch { toast("Couldn't access the clipboard. Copy the address from Details."); }
}

async function act(action, id) {
  const t = state.tasks.get(id);
  if (!t) return;
  switch (action) {
    case "pause": return call("pause_task", { id });
    case "resume": return call("resume_task", { id });
    case "folder": return call("show_in_folder", { id });
    case "copy": return copyLinks([id]);
    case "open": {
      let confirmed = false;
      if (t?.executable) {
        confirmed = await T.dialog.ask(`“${t.name}” is a program. Programs from the internet can harm your computer. Only open it if you trust where it came from.`, { title: "Open program?", kind: "warning", okLabel: "Open", cancelLabel: "Cancel" });
        if (!confirmed) return;
      }
      return call("open_file", { id, confirmed });
    }
    case "remove": {
      const answer = await ask({
        title: "Remove download?",
        message: t.status === "completed" ? `Remove “${t.name}” from the list? The file will stay on disk unless you choose to delete it.` : `Removing “${t.name}” will discard its unfinished data.`,
        ok: "Remove", danger: true, file: t.status === "completed",
      });
      if (!answer) return;
      if (state.selected === id) closeDrawer();
      return call("remove_task", { id, deleteFile: answer.deleteFile });
    }
  }
}

/* ---------- video & audio options ---------- */
let media = null; // { info, url } once a link has been inspected
const mErr = (msg) => {
  const e = $("#m-error");
  e.textContent = msg;
  e.classList.remove("hidden");
  const signIn = String(msg).includes("Video sign-in");
  $("#m-signin-row").classList.toggle("hidden", !signIn);
  (signIn ? $("#m-signin-row") : e).scrollIntoView({ block: "nearest" });
};
function mErrClear() {
  $("#m-error").classList.add("hidden");
  $("#m-signin-row").classList.add("hidden");
}

function resetMedia() {
  media = null; hf = null;
  $("#mh-list").disabled = false;
  $("#mh-list").textContent = "List files";
  for (const id of ["#m-media", "#m-tools", "#m-hf", "#mh-choose"]) $(id).classList.add("hidden");
  $("#m-file-opts").classList.remove("hidden");
  $("#m-sha-field").classList.remove("hidden");
  $("#m-ok").textContent = "Download";
  $("#m-media-fetch").disabled = false;
  $("#m-media-fetch").innerHTML = ICON.Video + "Video &amp; audio options";
}

async function fetchMedia() {
  const urls = reviewed.map(row => row.url);
  const session = ++addSession;
  mErrClear();
  if (urls.length !== 1 || !/^https?:\/\//i.test(urls[0])) return mErr("Paste one video address first.");
  $("#m-ok").disabled = true;
  const st = await invoke("media_tools_status").catch(() => null);
  if (session !== addSession) return;
  if (!st?.yt_dlp) {
    $("#m-ok").disabled = !chosenLinks().length;
    $("#m-tools").classList.remove("hidden");
    $("#mt-install").classList.toggle("hidden", !st?.can_install);
    if (st && !st.can_install) $("#mt-text").textContent = "Install yt-dlp, FFmpeg and Deno and make sure they are on your PATH.";
    return;
  }
  const btn = $("#m-media-fetch");
  btn.disabled = true; busy(btn, "Looking…");
  try {
    const info = await invoke("media_inspect", { url: urls[0], playlist: false });
    if (session !== addSession) return;
    if (!info.presets.length) throw new Error("No downloadable video or audio was found at this address.");
    media = { info, url: urls[0] };
    showMedia(info, st);
  } catch (e) { if (session === addSession) mErr(String(e)); }
  if (session !== addSession) return;
  btn.disabled = false;
  btn.innerHTML = ICON.Video + "Video &amp; audio options";
  $("#m-ok").disabled = !!media?.info.drm || !chosenLinks().length;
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
  updateAddLabel();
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
  const session = addSession;
  const btn = $("#mt-install");
  btn.disabled = true; busy(btn, "Installing…");
  $("#mt-bar").classList.remove("hidden");
  try {
    await invoke("media_install_tools");
    toast("Video tools installed");
    if (session === addSession) {
      $("#m-tools").classList.add("hidden");
      await fetchMedia();
    }
  } catch (e) { if (session === addSession) mErr(String(e)); }
  btn.disabled = false; btn.textContent = "Install video tools";
  $("#mt-bar").classList.add("hidden");
  $("#mt-step").textContent = "";
}

/* ---------- Hugging Face models ---------- */
let hf = null; // { ins, repo } once a repository has been listed
const HF_PAGE = /^https?:\/\/(www\.)?(huggingface\.co|hf\.co)\/(datasets\/)?[\w.-]+\/[\w.-]+(\/(tree|blob)\/[^\s?#]*)?\/?([?#]\S*)?$/i;
const HF_BARE = /^[\w.-]+\/[\w.-]+$/;

function openHf() {
  addSession++;
  media = null;
  $("#m-media-fetch").disabled = false;
  $("#m-media-fetch").innerHTML = ICON.Video + "Video &amp; audio options";
  $("#m-ok").disabled = false;
  for (const id of ["#m-media", "#m-tools"]) $(id).classList.add("hidden");
  $("#m-hf").classList.remove("hidden");
  $("#m-group-options").classList.add("hidden");
  $("#m-file-opts").classList.add("hidden");
  $("#m-sha-field").classList.add("hidden");
  const v = $("#m-url").value.trim();
  if (HF_PAGE.test(v) || HF_BARE.test(v)) fetchHf(); else $("#mh-sub").textContent = "Paste a model page (huggingface.co/owner/name) or owner/name above, then list its files.";
}

async function fetchHf() {
  const v = $("#m-url").value.trim();
  mErrClear();
  if (!(HF_PAGE.test(v) || HF_BARE.test(v))) return mErr("Paste a Hugging Face model address first (huggingface.co/owner/name).");
  const session = ++addSession;
  const btn = $("#mh-list");
  $("#m-ok").disabled = true;
  $("#m-ok").textContent = "Listing…";
  btn.disabled = true; busy(btn, "Listing…");
  try {
    const token = $("#mh-token").value.trim() || null;
    const ins = await invoke("hf_inspect", { repo: v, token });
    if (session !== addSession) return;
    hf = { ins, repo: v };
    showHf(ins);
  } catch (e) { if (session !== addSession) return; hf = null; $("#mh-choose").classList.add("hidden"); mErr(String(e)); }
  btn.disabled = false; btn.textContent = "List files";
  if (!hf) {
    $("#m-ok").disabled = false;
    $("#m-ok").textContent = "List files";
  }
}

function hfSelectedPaths() { return [...document.querySelectorAll("#mh-files input:checked")].map((i) => i.dataset.path); }
function hfUpdateTotal() {
  const sel = new Set(hfSelectedPaths());
  const total = hf.ins.files.filter((f) => sel.has(f.path)).reduce((n, f) => n + f.size, 0);
  $("#mh-total").textContent = `${sel.size} of ${hf.ins.files.length} files selected · ${bytes(total)}`;
  $("#m-ok").disabled = submitting || !sel.size;
  const verb = $("#m-paused").checked ? "Add paused" : "Download";
  $("#m-ok").textContent = sel.size ? `${verb} (${sel.size})` : "Choose files";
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

/* ---------- settings ---------- */
function applyTheme(theme) {
  const t = theme === "system" ? (matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark") : theme;
  document.documentElement.dataset.theme = t;
  drawChart();
}
const speedPreferences = {
  "#s-concurrent": "max_concurrent",
  "#s-conns": "connections_per_download",
  "#s-limit": "speed_limit_kbps",
};
function updateSpeedRecommendation() {
  const defaults = state.settings?.defaults;
  if (!defaults) return;
  const matches = Object.entries(speedPreferences).every(([id, key]) => $(id).valueAsNumber === defaults[key]);
  $("#s-recommended").hidden = !matches;
  $("#s-use-recommended").hidden = matches;
  $("#s-speed-note").textContent = matches
    ? "Devidm starts with a few connections and adds more when speed improves. Files on the same host share the available connections."
    : `Recommended settings allow ${defaults.max_concurrent} files at once, up to ${defaults.connections_per_download} adaptive connections per file and no speed limit.`;
}
function useRecommendedSpeed() {
  const defaults = state.settings?.defaults;
  if (!defaults) return;
  for (const [id, key] of Object.entries(speedPreferences)) $(id).value = defaults[key];
  updateSpeedRecommendation();
  $("#btn-save-settings").focus({ preventScroll: true });
  toast("Select Save changes to apply the recommended speeds.");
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
  updateSpeedRecommendation();
  $("#foot-speed").textContent = e.speed_limit_kbps ? speed(e.speed_limit_kbps * 1024) + " limit" : "Unlimited";
  $("#speed-settings").classList.toggle("limited", !!e.speed_limit_kbps);
  $("#s-retries").value = e.max_retries;
  $("#s-sha").checked = e.compute_sha256;
  $("#s-autoresume").checked = e.auto_resume;
  $("#s-proxy").value = e.proxy || "";
  $("#s-ua").value = e.user_agent;
  $("#s-stall").value = e.stall_timeout_secs;
  $("#s-ipv4").checked = e.ipv4_only;
  const si = e.media_sign_in || { kind: "off" };
  const choice = si.kind === "browser" ? si.browser : si.kind === "cookies_file" ? "file" : "off";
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
  const invalid = $("#view-settings input:invalid");
  if (invalid) return invalid.reportValidity();
  const s = state.settings;
  if (!s) return toast("Could not load preferences. Reopen Settings and try again.");
  const num = (sel, d) => { const v = parseInt($(sel).value, 10); return isNaN(v) ? d : v; };
  const engine = { ...s.engine,
    download_dir: $("#s-dir").value.trim() || s.engine.download_dir,
    organize_by_category: $("#s-organize").checked,
    max_concurrent: num("#s-concurrent", s.defaults.max_concurrent),
    connections_per_download: num("#s-conns", s.defaults.connections_per_download),
    speed_limit_kbps: Math.max(0, num("#s-limit", 0)),
    max_retries: num("#s-retries", s.defaults.max_retries),
    compute_sha256: $("#s-sha").checked,
    auto_resume: $("#s-autoresume").checked,
    proxy: $("#s-proxy").value.trim() || null,
    user_agent: $("#s-ua").value.trim() || s.engine.user_agent,
    stall_timeout_secs: num("#s-stall", s.defaults.stall_timeout_secs),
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
  if (!await call("save_settings", { engine, app })) return;
  await loadSettings();
  toast("Settings saved");
}

const SIGNIN_NOTES = {
  off: "Video requests use no saved sign-in.",
  firefox: "Use your own Firefox sign-in when looking up or downloading a video.",
  file: "Choose your own cookies.txt file. Keep it private and replace it when your session expires.",
};
function signInUI() {
  const v = $("#s-signin").value;
  $("#s-cookies-field").classList.toggle("hidden", v !== "file");
  $("#s-signin-note").textContent = SIGNIN_NOTES[v] || SIGNIN_NOTES.firefox;
}
function signInChoice() {
  const v = $("#s-signin").value;
  if (v === "off") return { kind: "off" };
  if (v === "file") return { kind: "cookies_file", path: $("#s-cookies").value.trim() };
  return { kind: "browser", browser: v };
}
async function openSignInSettings() {
  closeAdd();
  await showView("settings");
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
function toggleNavigation(open) {
  document.body.classList.toggle("nav-open", open);
  $("#nav-toggle").setAttribute("aria-expanded", open);
}

function navigateDownloads(filter = "all", category = null) {
  state.filter = filter;
  state.category = category;
  $("#search").value = "";
  state.query = "";
  showView("downloads");
  render();
}

async function showView(name) {
  toggleNavigation(false);
  closeMenu();
  clearSelection();
  if (state.selected != null) closeDrawer();
  state.view = name;
  $$(".view").forEach(v => v.classList.toggle("hidden", v.id !== `view-${name}`));
  $(".main").scrollTop = 0;
  for (const n of $$(".nav")) {
    const active = name === "downloads"
      ? state.category ? n.dataset.category === state.category : n.dataset.filter === state.filter
      : n.dataset.view === name;
    n.classList.toggle("active", active);
    if (active) n.setAttribute("aria-current", "page");
    else n.removeAttribute("aria-current");
  }
  if (name === "browser") loadBrowser();
  if (name === "settings") await Promise.all([loadSettings(), loadTools()]).catch(e => toast(String(e)));
  if (name === "downloads") requestAnimationFrame(drawChart);
}

/* ---------- events ---------- */
function bind() {
  $("#nav-toggle").onclick = () => toggleNavigation(!document.body.classList.contains("nav-open"));
  $("#nav-scrim").onclick = () => toggleNavigation(false);
  $("#open-dir").onclick = () => call("open_download_folder");
  $("#speed-settings").onclick = async () => {
    if (state.view !== "settings") await showView("settings");
    $("#s-limit").focus();
    $("#s-limit").select();
  };
  $("#win-min").onclick = () => appWindow?.minimize();
  $("#win-max").onclick = () => appWindow?.toggleMaximize();
  $("#win-close").onclick = () => appWindow?.close();

  $(".sidebar").addEventListener("click", (e) => {
    const n = e.target.closest(".nav");
    if (!n) return;
    if (n.dataset.view) return showView(n.dataset.view);
    navigateDownloads(n.dataset.filter || "all", n.dataset.category || null);
  });

  bindQueue();
  bindLinks();
  $("#d-actions").addEventListener("click", (e) => {
    const b = e.target.closest("button[data-act]");
    if (b) act(b.dataset.act, Number(b.dataset.id)).then(() => refreshDrawer());
  });
  $("#d-close").onclick = closeDrawer;
  $("#d-refresh-go").onclick = async () => {
    const url = $("#d-refresh-url").value.trim();
    if (!linkKey(url)) return toast("Enter a new HTTP or HTTPS address.");
    if (await call("refresh_url", { id: state.selected, url })) toast("Address updated. Resuming download.");
  };
  $("#d-limits-save").onclick = async () => {
    const invalid = $("#d-limit-section input:invalid");
    if (invalid) return invalid.reportValidity();
    const speedLimitKbps = Number($("#d-limit").value), connections = Number($("#d-conns").value) || null;
    if (await call("set_task_limits", { id: state.selected, speedLimitKbps, connections })) toast("Limits applied");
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
  $("#m-dir-pick").onclick = async () => { const d = await T.dialog.open({ directory: true }); if (d) $("#m-dir").value = d; };
  $("#s-dir-pick").onclick = async () => { const d = await T.dialog.open({ directory: true }); if (d) $("#s-dir").value = d; };
  $("#s-cookies-pick").onclick = async () => {
    const f = await T.dialog.open({ title: "Choose a cookies.txt file", filters: [{ name: "Cookies file", extensions: ["txt"] }, { name: "All files", extensions: ["*"] }] });
    if (f) $("#s-cookies").value = f;
  };
  $("#s-signin").onchange = signInUI;
  $("#m-signin").onclick = openSignInSettings;
  for (const id of Object.keys(speedPreferences)) $(id).addEventListener("input", updateSpeedRecommendation);
  $("#s-use-recommended").onclick = useRecommendedSpeed;
  $("#btn-save-settings").onclick = saveSettings;
  $("#s-theme").addEventListener("click", (e) => {
    const b = e.target.closest("button"); if (!b) return;
    $$("#s-theme button").forEach((x) => x.classList.toggle("on", x === b));
    applyTheme(b.dataset.v);
  });
  $("#btn-pause-all").onclick = () => call("pause_all");
  $("#btn-resume-all").onclick = () => call("resume_all");
  $("#after-completion").onchange = async ({ target }) => {
    const action = target.value;
    if (await call("set_after_completion", { action })) {
      state.settings.app.after_completion = action;
      toast(action === "none" ? "No action after downloads" : `Will ${target.selectedOptions[0].text.toLowerCase()} when all downloads finish`);
    } else target.value = state.settings.app.after_completion;
  };
  $("#btn-register").onclick = async () => {
    if (!await call("register_browser")) return;
    await loadBrowser();
    toast("Browsers connected");
  };
  $("#btn-ext-folder").onclick = () => call("open_extension_folder");
  $("#search").addEventListener("input", e => {
    if (state.view !== "downloads") showView("downloads");
    state.query = e.target.value.trim();
    render();
  });
  document.addEventListener("keydown", e => {
    if ($("#confirm").open) return;
    if ($("#modal").open) {
      if (e.key === "Enter" && e.ctrlKey) { e.preventDefault(); submitAdd(); }
      return;
    }
    const typing = e.target.closest("input:not([type=checkbox]), textarea, select, [contenteditable]");
    if (e.key === "Escape") {
      if (menuAnchor) closeMenu(true);
      else if (document.body.classList.contains("nav-open")) toggleNavigation(false);
      else if (state.checked.size) clearSelection();
      else if (state.selected != null) closeDrawer();
      return;
    }
    if (e.ctrlKey && e.key.toLowerCase() === "n") { e.preventDefault(); $("#btn-add").click(); }
    if (e.ctrlKey && e.key.toLowerCase() === "k") { e.preventDefault(); $("#search").focus(); $("#search").select(); }
    if (typing || state.view !== "downloads") return;
    if (e.ctrlKey && e.key.toLowerCase() === "a") {
      e.preventDefault();
      setChecked(visibleTasks.map(t => t.id), true);
    }
    if (e.key === "Delete") {
      if (state.checked.size) manage("remove", [...state.checked]);
      else if (state.selected != null) act("remove", state.selected);
    }
    if (e.key === " " && state.selected != null && !e.target.closest("button,summary")) {
      e.preventDefault();
      const t = state.tasks.get(state.selected);
      if (t && t.status !== "completed") act(running(t) ? "pause" : "resume", state.selected);
    }
  });
  bindChart();
  addEventListener("resize", () => drawChart());
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => { if (state.settings?.app.theme === "system") applyTheme("system"); });
}

function handleEvent(ev) {
  switch (ev.type) {
    case "tick":
      for (const t of ev.tasks) state.tasks.set(t.id, t);
      state.totalSpeed = ev.total_speed;
      updateProgressRows(ev.tasks);
      return;
    case "batch":
      for (const t of ev.tasks) state.tasks.set(t.id, t);
      for (const id of ev.removed) state.tasks.delete(id);
      break;
    case "snapshot":
      state.tasks = new Map(ev.tasks.map(t => [t.id, t]));
      break;
    case "changed": case "completed": case "failed":
      state.tasks.set(ev.task.id, ev.task);
      if (ev.type === "failed") toast(`${ev.task.name} — ${ev.task.error}`);
      break;
    case "removed": state.tasks.delete(ev.id); break;
    case "queue_idle":
      state.totalSpeed = 0;
      $("#after-completion").value = "none";
      if (state.settings) state.settings.app.after_completion = "none";
      break;
    default: return;
  }
  state.totalSpeed = [...state.tasks.values()].reduce((sum, t) => sum + (t.status === "downloading" ? t.speed : 0), 0);
  render();
  drawChart();
  if (state.selected != null) state.tasks.has(state.selected) ? refreshDrawer() : closeDrawer();
}

async function init() {
  bind();
  // Listen before requesting the snapshot. A fast transfer can finish while it is in flight.
  const backlog = [];
  let ready = false;
  try {
    await listen("devidm://event", ({ payload }) => ready ? handleEvent(payload) : backlog.push(payload));
    const readPrompts = async () => {
      try {
        for (const payload of await invoke("take_add_prompts")) {
          if (ready) openAdd(payload);
          else pendingPrompts.push(payload);
        }
      } catch (e) { toast(String(e)); }
    };
    await listen("devidm://prompt-add", readPrompts);
    await readPrompts();
    const [version, , tasks] = await Promise.all([invoke("app_version"), loadSettings(), invoke("list_tasks")]);
    $("#about").textContent = `Devidm ${version} · Rust engine · Tauri`;
    $("#upd-state").textContent = "Version " + version;
    handleEvent({ type: "snapshot", tasks });
  } catch (e) {
    toast(String(e));
    render();
  }
  ready = true;
  for (const ev of backlog) handleEvent(ev);
  backlog.length = 0;
  nextPrompt();
  loadBrowser();
  dismissSplash();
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
