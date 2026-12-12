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
  if (ua.includes("OPR/")) return "opera";
  if (navigator.brave) return "brave";
  return "chrome";
}

// ---- Sharing the YouTube sign-in (off unless the user turns it on in the popup) ----
//
// Chrome, Edge, Brave and Opera encrypt their cookies so that other programs, Devidm's video
// tools included, can't read them. When the user turns this on, the extension hands Devidm the
// browser's youtube.com cookies, and nothing else, so a video download can answer YouTube's
// "confirm you're not a bot" with the user's own account. YouTube replaces some of these cookies
// every few minutes while it is open, so the copy is refreshed when they change. Turning it off
// asks Devidm to delete its copy.

const SIGN_IN_SITE = "youtube.com";
const SIGN_IN_ALARM = "devidm-sign-in";
const SIGN_IN_CHECK_MIN = 5;                  // how often to look for changed cookies
const SIGN_IN_RESEND_MS = 6 * 3600 * 1000;    // send unchanged cookies again after this long
const SIGN_IN_RETRY_MS = 10 * 60 * 1000;      // after a refusal, wait this long unless asked

const SIGN_IN_DEFAULTS = { shareSignIn: false, signInSent: "", signInAt: 0, signInTry: 0, signInError: "", forgetPending: false };

async function siteCookies() {
  let list;
  try {
    list = await api.cookies.getAll({ domain: SIGN_IN_SITE });
  } catch {
    list = await api.cookies.getAll({ domain: SIGN_IN_SITE, firstPartyDomain: null }); // Firefox, first-party isolation
  }
  return list
    .filter((c) => !c.partitionKey)
    .map((c) => ({
      domain: c.domain, host_only: !!c.hostOnly, path: c.path || "/", secure: !!c.secure, http_only: !!c.httpOnly,
      expires: c.session || c.expirationDate == null ? null : c.expirationDate, name: c.name, value: c.value,
    }));
}

async function fingerprint(cookies) {
  const text = cookies.map((c) => `${c.domain}\t${c.path}\t${c.name}\t${c.value}`).sort().join("\n");
  const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(hash)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

// Sends the sign-in when it changed, or is old, or `force` (the user opened the popup).
// Devidm is never started for this: if it isn't running, the next check tries again.
async function syncSignIn({ force = false } = {}) {
  const s = await api.storage.local.get(SIGN_IN_DEFAULTS);
  if (!s.shareSignIn) {
    if (s.forgetPending) {
      const r = await send({ cmd: "forget_sign_in" });
      if (r.ok) await api.storage.local.set({ forgetPending: false });
    }
    return { ...s, ok: false, off: true };
  }
  const now = Date.now();
  if (!force && s.signInError && now - s.signInTry < SIGN_IN_RETRY_MS) return { ...s, ok: false };
  const cookies = await siteCookies();
  const print = await fingerprint(cookies);
  if (!force && print === s.signInSent && now - s.signInAt < SIGN_IN_RESEND_MS) return { ...s, ok: true };
  const r = await send({ cmd: "sign_in", browser: browserName(), site_cookies: cookies });
  const next = r.ok
    ? { signInSent: print, signInAt: now, signInTry: now, signInError: "" }
    : { signInSent: "", signInTry: now, signInError: r.error || "Devidm didn't answer" };
  await api.storage.local.set(next);
  return { ...s, ...next, ok: !!r.ok };
}

async function setSharing(on) {
  await api.storage.local.set(on
    ? { shareSignIn: true, forgetPending: false, signInSent: "", signInError: "" }
    : { shareSignIn: false, forgetPending: true, signInSent: "", signInAt: 0, signInError: "" });
  if (on) api.alarms.create(SIGN_IN_ALARM, { periodInMinutes: SIGN_IN_CHECK_MIN });
  else api.alarms.clear(SIGN_IN_ALARM);
  return syncSignIn({ force: true });
}

async function keepSignInAlarm() {
  const { shareSignIn } = await api.storage.local.get({ shareSignIn: false });
  if (shareSignIn) api.alarms.create(SIGN_IN_ALARM, { periodInMinutes: SIGN_IN_CHECK_MIN });
  return shareSignIn;
}

api.alarms.onAlarm.addListener((a) => { if (a.name === SIGN_IN_ALARM) syncSignIn(); });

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

api.runtime.onInstalled.addListener(() => { setupMenus(); ping(); keepSignInAlarm(); });
// A fresh copy of the sign-in, or the deletion still owed from turning sharing off.
api.runtime.onStartup.addListener(() => { setupMenus(); ping(); keepSignInAlarm(); syncSignIn({ force: true }); });

api.runtime.onMessage.addListener((msg, sender, reply) => {
  if (sender.id !== api.runtime.id) return false;
  if (msg?.type === "ping") { ping().then(reply); return true; }
  if (msg?.type === "show") { send({ cmd: "show" }).then(reply); return true; }
  if (msg?.type === "sign-in") {
    (msg.share === undefined ? syncSignIn({ force: true }) : setSharing(!!msg.share)).then(reply);
    return true;
  }
  return false;
});
