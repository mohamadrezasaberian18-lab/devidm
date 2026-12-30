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

function nativeMessage(msg) {
  if (globalThis.browser) return api.runtime.sendNativeMessage(HOST, msg).catch(() => null);
  return new Promise(resolve => {
    api.runtime.sendNativeMessage(HOST, msg, response => resolve(api.runtime.lastError ? null : response));
  });
}

async function send(msg) {
  let response;
  try { response = await nativeMessage(msg); } catch { /* Native messaging is unavailable. */ }
  const offline = !response || (!response.ok && (msg.cmd === "ping" ||
    /not running|not been started|could not reach|no response|invalid response|unauthorized/i.test(response.error)));
  // A stale connection must not keep cancelling downloads. A successful manual
  // request also restores capture, even if the last startup ping failed.
  if (offline || response.ok) {
    try {
      await api.storage.local.set({ connected: !offline, lastCheck: Date.now() });
      await api.action.setBadgeText({ text: offline ? "!" : "" });
      await api.action.setBadgeBackgroundColor?.({ color: "#b64342" });
      await api.action.setTitle({ title: offline ? "Devidm is disconnected" : "Devidm" });
    } catch { /* The browser may be closing. Keep the actual handoff result. */ }
  }
  if (offline) return {
    ok: false, disconnected: true,
    error: "Open Devidm, choose Browser → Connect browsers, then reconnect here.",
  };
  return response;
}

function ping() {
  return send({ cmd: "ping" });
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

// Coalesce simultaneous browser events. Remember only successful handoffs.
// A failed request can be retried immediately, even for the same address.
const recentHandOffs = new Map();
function handOff({ url, filename, referrer }) {
  const now = Date.now();
  for (const [key, entry] of recentHandOffs) if (entry.expires <= now) recentHandOffs.delete(key);
  const existing = recentHandOffs.get(url);
  if (existing) return existing.result;
  const entry = { expires: Infinity };
  entry.result = cookieHeader(url).then(cookies => send({
    cmd: "add",
    url,
    filename: filename || null,
    referrer: referrer || null,
    cookies,
    user_agent: navigator.userAgent,
    browser: browserName(),
  })).then(result => {
    if (result.ok) entry.expires = Date.now() + 5000;
    else recentHandOffs.delete(url);
    return result;
  });
  recentHandOffs.set(url, entry);
  return entry.result;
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

api.downloads.onCreated.addListener(async item => {
  const url = item.finalUrl || item.url;
  const s = await settings();
  if (!s.intercept || !s.connected || item.paused || item.state !== "in_progress" || !wanted(item, s)) return;
  // Hold the original transfer until Devidm confirms. Replaying a URL after a
  // failure would lose the browser's request context and one-use download links.
  try { await api.downloads.pause(item.id); } catch { return; }
  let accepted = false;
  try {
    const reply = await handOff({
      url,
      filename: item.filename ? item.filename.split(/[\\/]/).pop() : null,
      referrer: item.referrer,
    });
    accepted = reply.ok;
  } finally {
    if (accepted) {
      try {
        await api.downloads.cancel(item.id);
        await api.downloads.erase({ id: item.id });
      } catch { /* The user may already have removed this entry. */ }
    } else {
      try { await api.downloads.resume(item.id); }
      catch { notify("Check the original transfer in your browser’s downloads."); }
    }
  }
});

// Manual lists are reviewed in the app. Send only the addresses, without cookies
// or the surrounding text the user selected on a page.
async function reviewLinks(text) {
  const urls = [];
  for (const line of String(text || "").split(/\r?\n/)) {
    if (line.trim().startsWith("#")) continue;
    const words = line.replace(/[,;](?=\s*https?:\/\/)/gi, " ");
    for (const hit of words.matchAll(/(?:^|[\s<("'\[])(https?:\/\/[^\s<>"]+)/gi)) {
      let url = hit[1];
      if (hit[0][0] === "(" && url.endsWith(")")) url = url.slice(0, -1);
      if (hit[0][0] === "'" && url.endsWith("'")) url = url.slice(0, -1);
      if (hit[0][0] === "[" && url.endsWith("]") && !/^https?:\/\/\[[^\]]+\]$/i.test(url)) url = url.slice(0, -1);
      if (/^https?:\/\/[^/\s?#\\]/i.test(url) && !/[\u0000-\u0020\\]/.test(url) && hostOf(url)) urls.push(url);
    }
  }
  if (!urls.length) return { ok: false, error: "Select one or more HTTP or HTTPS links." };
  const msg = { cmd: "review", urls };
  if (new TextEncoder().encode(JSON.stringify(msg)).length > 250 * 1024) {
    return { ok: false, error: "This list is too large for the browser helper. Paste it directly into Devidm." };
  }
  return send(msg);
}

function setupMenus() {
  function createMenus() {
    api.contextMenus.create({ id: "devidm-link", title: "Download with Devidm", contexts: ["link"] });
    api.contextMenus.create({ id: "devidm-media", title: "Download media with Devidm", contexts: ["video", "audio", "image"] });
    api.contextMenus.create({ id: "devidm-selection", title: "Review selected links in Devidm", contexts: ["selection"] });
  }
  if (globalThis.browser) api.contextMenus.removeAll().then(createMenus);
  else api.contextMenus.removeAll(createMenus);
}

api.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId === "devidm-selection") {
    const result = await reviewLinks(info.selectionText);
    if (!result.ok) notify(result.error);
    return;
  }
  const url = info.menuItemId === "devidm-link" ? info.linkUrl : info.srcUrl;
  if (!url || !/^https?:/i.test(url)) {
    // blob:/MediaSource streams have no downloadable address.
    return notify("This media is streamed and has no direct download address.");
  }
  const r = await handOff({ url, referrer: info.pageUrl || tab?.url });
  if (!r.ok) notify(r.error);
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
  if (msg?.type === "review") { reviewLinks(msg.text).then(reply); return true; }
  return false;
});
