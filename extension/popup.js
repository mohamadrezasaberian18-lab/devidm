"use strict";
const api = globalThis.browser ?? globalThis.chrome;
const $ = (id) => document.getElementById(id);

async function refresh() {
  const r = await api.runtime.sendMessage({ type: "ping" });
  const st = $("status");
  st.textContent = r?.ok ? `Connected · v${r.version}` : "Not connected";
  st.className = r?.ok ? "ok" : "";
  $("hint").textContent = r?.ok ? "" : "Start Devidm and click “Connect browsers” on its Browser page. Until then downloads stay in the browser.";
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
$("open").onclick = () => api.runtime.sendMessage({ type: "show" }).then(() => window.close());
$("retry").onclick = refresh;
load();
refresh();
