"use strict";
const api = globalThis.browser ?? globalThis.chrome;
const $ = (id) => document.getElementById(id);

let connectionCheck = 0;
function renderConnection(r) {
  $("retry").hidden = !!r?.ok;
  const st = $("status");
  st.textContent = r?.ok ? `Connected${r.version ? " · v" + r.version : ""}` : "Not connected";
  st.className = r?.ok ? "ok" : "";
  $("hint").textContent = r?.ok ? "" : "Open Devidm, choose Browser → Connect browsers, then reconnect here. Downloads stay in your browser until connected.";
}

async function refresh() {
  const id = ++connectionCheck;
  $("retry").disabled = true;
  $("retry").textContent = "Checking…";
  const r = await api.runtime.sendMessage({ type: "ping" }).catch(() => null);
  if (id === connectionCheck) renderConnection(r);
  $("retry").disabled = false;
  $("retry").textContent = "Reconnect";
}

async function load() {
  const s = await api.storage.local.get({ intercept: true, minSizeKB: 0, types: "", excludedHosts: [] });
  $("intercept").checked = s.intercept;
  $("minSize").value = s.minSizeKB;
  $("types").value = s.types;
  $("excluded").value = s.excludedHosts.join("\n");
}

function save() {
  api.storage.local.set({
    intercept: $("intercept").checked,
    minSizeKB: Math.max(0, parseInt($("minSize").value, 10) || 0),
    types: $("types").value,
    excludedHosts: $("excluded").value.split(/\s+/).map((h) => h.trim().toLowerCase()).filter(Boolean),
  });
}

for (const id of ["intercept", "minSize", "types", "excluded"]) $(id).addEventListener("change", save);
async function submit(type) {
  const btn = $(type === "review" ? "review" : "open");
  if (btn.disabled) return;
  btn.disabled = true;
  try {
    const r = await api.runtime.sendMessage({ type, text: type === "review" ? $("links").value : undefined });
    if (r?.ok) return window.close();
    connectionCheck++;
    if (!r || r.disconnected) renderConnection(null);
    else $("hint").textContent = r.error || "Try sending the links again.";
  } catch {
    connectionCheck++;
    renderConnection(null);
  } finally { btn.disabled = false; }
}

const links = $("links");
links.oninput = () => { $("review").disabled = !links.value.trim(); };
links.onkeydown = event => {
  if (event.ctrlKey && event.key === "Enter") {
    event.preventDefault();
    submit("review");
  }
};
document.addEventListener("dragover", event => {
  event.preventDefault();
  document.body.classList.add("drag");
  event.dataTransfer.dropEffect = "copy";
});
document.addEventListener("dragleave", event => {
  if (!event.relatedTarget) document.body.classList.remove("drag");
});
document.addEventListener("drop", event => {
  event.preventDefault();
  document.body.classList.remove("drag");
  const data = event.dataTransfer;
  const moz = data.getData("text/x-moz-url");
  const text = data.getData("text/uri-list") ||
    (moz && moz.split(/\r?\n/).filter((_, i) => i % 2 === 0).join("\n")) ||
    data.getData("text/plain");
  if (!text.trim()) { $("hint").textContent = "Drop web links here. Open the app to import files."; return; }
  links.value = [links.value.trim(), text.trim()].filter(Boolean).join("\n");
  links.oninput();
  links.focus();
});

$("review").onclick = () => submit("review");
$("open").onclick = () => submit("show");
$("retry").onclick = refresh;
load();
refresh();
