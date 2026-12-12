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

function ago(ms) {
  const m = Math.round((Date.now() - ms) / 60000);
  return m < 1 ? "just now" : m < 60 ? `${m} min ago` : `${Math.round(m / 60)} h ago`;
}

// What the sign-in switch shows. `r` is the background's answer after it tried to send.
function showSignIn(r) {
  const el = $("signInState");
  $("shareSignIn").checked = !!r?.shareSignIn;
  el.classList.remove("bad");
  if (!r?.shareSignIn) {
    el.textContent = "Off. When on, only this browser’s youtube.com cookies go to Devidm on this computer, and turning it off has Devidm delete them.";
  } else if (r.ok) {
    el.textContent = `Shared with Devidm · updated ${ago(r.signInAt)}. It is kept up to date while the browser is open.`;
  } else {
    const e = r.signInError || "";
    el.textContent = /not running|not been started|could not reach|no response/i.test(e)
      ? "On. Devidm isn’t running; it gets your sign-in the next time it is open."
      : e;
    el.classList.add("bad");
  }
}

$("shareSignIn").addEventListener("change", async (ev) => {
  ev.target.disabled = true;
  showSignIn(await api.runtime.sendMessage({ type: "sign-in", share: ev.target.checked }));
  ev.target.disabled = false;
});

for (const id of ["intercept", "minSize", "types", "excluded"]) $(id).addEventListener("change", save);
$("open").onclick = () => api.runtime.sendMessage({ type: "show" }).then(() => window.close());
$("retry").onclick = refresh;
load();
refresh();
// Opening the popup sends a fresh copy of the sign-in (when sharing is on).
api.runtime.sendMessage({ type: "sign-in" }).then(showSignIn);
