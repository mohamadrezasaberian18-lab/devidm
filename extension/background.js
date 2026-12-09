// Devidm browser extension — background (service worker in Chromium, event page in Firefox).
// Hands downloads to the Devidm app through native messaging (host: com.devidm.host).
"use strict";

const api = globalThis.browser ?? globalThis.chrome;
const HOST = "com.devidm.host";

const DEFAULTS = {
  intercept: true,
  minSizeKB: 0,             // 0 = intercept everything; otherwise only files at least this big (when size is known)
  excludedHosts: [],        // e.g. ["drive.google.com"]
  types: "",                // comma list of extensions to intercept; blank = all
  connected: false,
  lastCheck: 0,
};

async function settings() {
  return { ...DEFAULTS, ...(await api.storage.local.get(Object.keys(DEFAULTS))) };
}

function send(msg) {
  return new Promise((resolve) => {
    try {
      api.runtime.sendNativeMessage(HOST, msg, (resp) => {
        const err = api.runtime.lastError;
        resolve(err || !resp ? { ok: false, error: err?.message || "no response" } : resp);
      });
    } catch (e) {
      resolve({ ok: false, error: String(e) });
    }
  });
}

async function ping() {
  const r = await send({ cmd: "ping" });
  await api.storage.local.set({ connected: !!r.ok, lastCheck: Date.now() });
  await api.action.setBadgeText({ text: r.ok ? "" : "!" });
  await api.action.setBadgeBackgroundColor?.({ color: "#000000" });
  return r;
}

async function cookieHeader(url) {
  try {
    const list = await api.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return "";
  }
}

function browserName() {
  const ua = navigator.userAgent;
  if (ua.includes("Firefox/")) return "firefox";
  if (ua.includes("Edg/")) return "edge";
  if (navigator.brave) return "brave";
  return "chrome";
}

// Browsers sometimes fire several events for one click (redirects, re-created downloads).
// A link handed over in the last few seconds is not sent again.
const recentHandOffs = new Map();
function seenRecently(url) {
  const now = Date.now();
  for (const [u, t] of recentHandOffs) if (now - t > 5000) recentHandOffs.delete(u);
  if (recentHandOffs.has(url)) return true;
  recentHandOffs.set(url, now);
  return false;
}

async function handOff({ url, filename, referrer }) {
  if (seenRecently(url)) return { ok: true, duplicate: true };
  const r = await send({
    cmd: "add",
    url,
    filename: filename || null,
    referrer: referrer || null,
    cookies: await cookieHeader(url),
    user_agent: navigator.userAgent,
    browser: browserName(),
  });
  await api.storage.local.set({ connected: !!r.ok, lastCheck: Date.now() });
  return r;
}

function hostOf(u) {
  try { return new URL(u).hostname; } catch { return ""; }
}

function wanted(item, s) {
  const url = item.finalUrl || item.url;
  if (!/^https?:/i.test(url)) return false;                  // blob:, data:, file: stay in the browser
  const host = hostOf(url);
  if (s.excludedHosts.some((h) => h && (host === h || host.endsWith("." + h)))) return false;
  if (s.minSizeKB > 0 && item.fileSize > 0 && item.fileSize < s.minSizeKB * 1024) return false;
  if (s.types.trim()) {
    const exts = s.types.split(",").map((x) => x.trim().toLowerCase().replace(/^\./, "")).filter(Boolean);
    const name = (item.filename || new URL(url).pathname).toLowerCase();
    if (!exts.some((e) => name.endsWith("." + e))) return false;
  }
  return true;
}

// URLs we gave back to the browser after a failed hand-off; never intercept those again.
const passThrough = new Set();

api.downloads.onCreated.addListener(async (item) => {
  const url = item.finalUrl || item.url;
  if (passThrough.delete(url)) return;
  const s = await settings();
  if (!s.intercept || !s.connected || !wanted(item, s)) return;
  // Cancel the browser's copy first so the file isn't downloaded twice.
  try { await api.downloads.cancel(item.id); await api.downloads.erase({ id: item.id }); } catch {}
  const r = await handOff({ url, filename: item.filename ? item.filename.split(/[\\/]/).pop() : null, referrer: item.referrer });
  if (!r.ok) {
    // Devidm unreachable: let the browser download it after all.
    passThrough.add(url);
    api.downloads.download({ url });
  }
});

function setupMenus() {
  api.contextMenus.removeAll(() => {
    api.contextMenus.create({ id: "devidm-link", title: "Download with Devidm", contexts: ["link"] });
    api.contextMenus.create({ id: "devidm-media", title: "Download media with Devidm", contexts: ["video", "audio", "image"] });
  });
}

api.contextMenus.onClicked.addListener(async (info, tab) => {
  const url = info.menuItemId === "devidm-link" ? info.linkUrl : info.srcUrl;
  if (!url || !/^https?:/i.test(url)) {
    // blob:/MediaSource streams have no downloadable address.
    return notify("This media is streamed and has no direct download address.");
  }
  const r = await handOff({ url, referrer: info.pageUrl || tab?.url });
  if (!r.ok) notify(`Couldn't reach Devidm: ${r.error}`);
});

function notify(message) {
  // Badge is the least intrusive cross-browser signal without the notifications permission.
  api.action.setBadgeText({ text: "!" });
  api.action.setTitle({ title: `Devidm — ${message}` });
}

api.runtime.onInstalled.addListener(() => { setupMenus(); ping(); });
api.runtime.onStartup.addListener(() => { setupMenus(); ping(); });

api.runtime.onMessage.addListener((msg, _sender, reply) => {
  if (msg?.type === "ping") { ping().then(reply); return true; }
  if (msg?.type === "show") { send({ cmd: "show" }).then(reply); return true; }
  return false;
});
