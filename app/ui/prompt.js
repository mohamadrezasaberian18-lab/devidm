"use strict";
/* Clipboard prompt window. Text from the clipboard is untrusted: it is only ever set via textContent. */

const T = window.__TAURI__;
const $ = (s) => document.querySelector(s);
DEVIDM_BRAND.mount(); // the small animated logo in the card's header
const SHOW_MS = 15000;
let timer = null;

function render(hit) {
  if (!hit) return;
  // A video page can't be saved as-is: it needs a quality choice (and is never queued blindly).
  const video = hit.kind === "media";
  $("#clip-title").textContent = video ? "Video link copied" : "Link copied";
  $("#clip-now").textContent = video ? "Choose quality" : "Download now";
  $("#clip-now").dataset.action = video ? "options" : "now";
  $("#clip-queue").classList.toggle("hidden", video);
  $("#clip-name").textContent = hit.name;
  $("#clip-name").title = hit.url;
  $("#clip-host").textContent = hit.host;
  // Restart the countdown bar and timeout for a new link.
  clearTimeout(timer);
  const bar = $("#clip-timer");
  bar.classList.remove("run");
  void bar.offsetWidth; // restart the CSS transition
  bar.classList.add("run");
  timer = setTimeout(() => answer("ignore"), SHOW_MS);
}

function answer(action) {
  clearTimeout(timer);
  return T.core.invoke("clip_action", { action }).catch(() => {});
}

async function init() {
  $("#clip-now").onclick = () => answer($("#clip-now").dataset.action || "now");
  $("#clip-queue").onclick = () => answer("queue");
  $("#clip-ignore").onclick = () => answer("ignore");
  $("#clip-x").onclick = () => answer("ignore");
  // Hovering keeps the prompt open so a slow mouse never loses the chance to click.
  document.body.addEventListener("pointerenter", () => { clearTimeout(timer); $("#clip-timer").classList.remove("run"); });
  document.body.addEventListener("pointerleave", () => render(current));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") answer("ignore");
    if (e.key === "Enter") answer($("#clip-now").dataset.action || "now");
  });
  try {
    const s = await T.core.invoke("get_settings");
    const t = s.app.theme === "system" ? (matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark") : s.app.theme;
    document.documentElement.dataset.theme = t;
  } catch { /* keep the dark default */ }
  await T.event.listen("devidm://clip", ({ payload }) => { current = payload; render(payload); });
  current = (await T.core.invoke("clip_pending")) || current;
  if (!current.url) return answer("ignore");
  render(current);
}
let current = {};
init();
