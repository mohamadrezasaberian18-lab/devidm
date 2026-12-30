// Offline exercises of the browser UI. Real Rust downloads are covered by test-desktop.mjs.
import { after, before, test } from "node:test";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { runInNewContext } from "node:vm";
import { strict as assert } from "node:assert";
import { chromium } from "playwright";
import { createPreviewServer } from "./preview.mjs";

let server, browser, url;
before(async () => {
  server = createPreviewServer().listen(0, "127.0.0.1");
  await once(server, "listening");
  url = `http://127.0.0.1:${server.address().port}/`;
  browser = await chromium.launch();
});

after(async () => {
  await browser?.close();
  server?.close();
  server?.closeAllConnections();
});

async function preview(t, empty = false) {
  const page = await browser.newPage({ viewport: { width: 1180, height: 760 }, reducedMotion: "reduce" });
  page.setDefaultTimeout(4500);
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  page.on("request", r => {
    if (!r.url().startsWith(url)) errors.push("Unexpected request to " + r.url());
  });
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });
  await page.addInitScript(() => {
    localStorage.setItem("devidm.intro", "off");
    localStorage.setItem("devidm.autoupdate", "off");
  });
  await page.goto(url + (empty ? "?empty" : ""));
  await page.waitForFunction(() => window.__devidm?.state.settings && document.querySelector("#categories button"));
  return page;
}

async function drop(page, text, { type = "text/uri-list", target = "body", files = [] } = {}) {
  const dataTransfer = await page.evaluateHandle(({ text, type, files }) => {
    const data = new DataTransfer();
    if (text) data.setData(type, text);
    for (const [name, content] of files) data.items.add(new File([content], name));
    return data;
  }, { text, type, files });
  await page.dispatchEvent(target, "dragenter", { dataTransfer });
  await page.dispatchEvent(target, "dragover", { dataTransfer });
  assert(await page.isVisible("#drop-overlay"));
  await page.dispatchEvent(target, "drop", { dataTransfer });
  assert(await page.isHidden("#drop-overlay"));
  await dataTransfer.dispose();
}

async function paste(page, selector, text) {
  await page.evaluate(([selector, text]) => {
    const clipboardData = new DataTransfer();
    clipboardData.setData("text/plain", text);
    document.querySelector(selector).dispatchEvent(new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData }));
  }, [selector, text]);
}

test("drag review preserves signed queries, rejects non-HTTP and removes repetitions", async t => {
  const p = await preview(t, true);
  assert(await p.isVisible("#empty"));
  await drop(p, "file:///C:/test.zip\njavascript:alert(1)");
  assert(await p.isHidden("#modal"));
  const link = "https://example.test/one?a=%2F,b&X-Signature=ABC+1==";
  await drop(p, ["# ignore me", link, link + "#copy", "ftp://example.test/no", "https://example.test/two.zip"].join("\r\n"));
  assert.match(await p.innerText("#m-summary"), /2 of 2 selected · 1 repeated · 1 unsupported line/);
  assert.equal(await p.inputValue("#m-group"), "new");
  await p.click("#m-select-links");
  assert(await p.isDisabled("#m-ok"));
  await p.click("#m-select-links");
  await p.fill("#m-group-name", "");
  await p.click("#m-ok");
  assert.match(await p.innerText("#m-error"), /group a name/);
  await p.fill("#m-group-name", "Screens <img src=x>");
  await p.check("#m-paused");
  await p.keyboard.press("Control+Enter");
  await p.waitForSelector(".item.group[data-status=paused]");
  assert.equal(await p.locator(".item.child").count(), 2);
  assert.equal(await p.innerText(".item.group .item-name"), "Screens <img src=x>");
  assert.equal(await p.locator(".item img").count(), 0);
  assert.equal(await p.evaluate(() => window.__devidm.state.tasks.get(1).url), link);
  await drop(p, link);
  assert.match(await p.innerText("#m-summary"), /already in queue/);
  assert(await p.isDisabled("#m-ok"));
  await p.keyboard.press("Escape");
  assert(await p.isHidden("#modal"));
});

test("drop onto a group, append pasted links, select members and bulk manage them", async t => {
  const p = await preview(t);
  await p.click(".item.group .file-name");
  assert.equal(await p.locator(".item.child").count(), 0);
  await drop(p, "https://example.test/main.psd", { target: ".item.group" });
  assert.equal(await p.inputValue("#m-group"), "5");
  await paste(p, "#m-url", "https://example.test/b.zip\nhttps://example.test/c.zip");
  assert.equal(await p.locator("#m-review input").count(), 3);
  await p.locator("#m-review input").nth(1).uncheck();
  await p.check("#m-paused");
  await p.click("#m-ok");
  assert.equal(await p.locator(".child").count(), 4);
  await p.check(".item.group .pick");
  assert.match(await p.innerText("#selected-count"), /4 selected/);
  await p.click('[data-multi="pause"]');
  await p.waitForSelector(".item.group[data-status=paused]");
  await p.click(".group [data-act=menu]");
  await p.click('[data-action="rename"]');
  await p.fill("#confirm-input", "Sources");
  await p.keyboard.press("Enter");
  await p.waitForFunction(() => document.querySelector(".group .item-name").textContent === "Sources");
  await p.fill("#search", "Sources");
  assert.equal(await p.locator(".child").count(), 4);
  await p.fill("#search", "main.psd");
  assert.equal(await p.locator(".item").count(), 1);
  assert.equal(await p.locator(".group").count(), 0);
  await p.check("#select-all");
  await p.click('[data-multi="remove"]');
  await p.click("#confirm-cancel");
  assert.equal(await p.locator(".item").count(), 1);
  await p.click('[data-multi="remove"]');
  await p.click("#confirm-ok");
  await p.waitForSelector("#empty");
  await p.click("#empty-add");
  assert.equal(await p.locator(".item.child").count(), 3);
  await p.click(".group [data-act=resume]");
  await p.waitForSelector(".item.group[data-status=downloading]");
  await p.click(".group [data-act=menu]");
  await p.click('[data-action="ungroup"]');
  assert.equal(await p.locator(".item.group").count(), 0);
  assert.equal(await p.locator(".item").count(), 8);
});

test("browser drag formats, text list, Windows shortcuts, CSV and web bookmarks", async t => {
  const p = await preview(t, true);
  await drop(p, "https://example.test/firefox\r\nPage title", { type: "text/x-moz-url" });
  assert.equal(await p.inputValue("#m-url"), "https://example.test/firefox");
  await drop(p, '<a href="https://example.test/safe">safe</a><a href="javascript:void(0)">bad</a><img src="https://bad.invalid/x">', { type: "text/html", target: "#modal" });
  assert.match(await p.inputValue("#m-url"), /firefox\nhttps:\/\/example.test\/safe$/);
  await drop(p, "", { target: "#modal", files: [
    ["list.txt", "Example <https://example.test/new.txt>\r\n(https://example.test/2)"],
    ["page.url", "[InternetShortcut]\r\nURL=https://example.test/doc.pdf\r\n"],
    ["links.csv", 'Label,Link,ID\n"Film","https://example.test/clip.mp4?s=a,b",111\nBook,https://example.test/book.pdf,12'],
    ["mac.webloc", "<key>URL</key><string>https://example.test/mac?a=1&amp;b=2</string>"],
  ] });
  await p.waitForFunction(() => document.querySelectorAll("#m-review input:checked").length === 8);
  assert.match(await p.inputValue("#m-url"), /clip\.mp4\?s=a,b\nhttps:\/\/example\.test\/book\.pdf\nhttps:\/\/example\.test\/mac\?a=1&b=2/);
  await p.selectOption("#m-group", "none");
  await p.click("#m-ok");
  assert.equal(await p.locator(".item").count(), 8);
  assert.equal(await p.locator(".group").count(), 0);
  await p.click("#btn-add");
  await p.setInputFiles("#m-list-file", { name: "new.txt", mimeType: "text/plain", buffer: Buffer.from("https://example.test/from-file.txt") });
  await p.waitForFunction(() => document.querySelector("#m-url").value.endsWith("from-file.txt"));
});

test("bulk selection, group creation, keyboard navigation and filters", async t => {
  const p = await preview(t);
  await p.click('[data-filter="completed"]');
  assert.equal(await p.locator(".item").count(), 3);
  await p.locator(".pick").first().check();
  await p.locator(".pick").last().click({ modifiers: ["Shift"] });
  assert.equal(await p.locator(".item.checked").count(), 3);
  await p.keyboard.press("Escape");
  assert(await p.isHidden("#selection-actions"));
  await p.keyboard.press("Control+a");
  assert.equal(await p.locator(".item.checked").count(), 3);
  await p.click('[data-multi="group"]');
  await p.fill("#confirm-input", "Collected");
  await p.click("#confirm-ok");
  await p.waitForFunction(() => document.querySelector('[data-count="groups"]').textContent === "2");
  await p.click('[data-filter="groups"]');
  assert.equal(await p.locator(".item.group").count(), 2);
  await p.click('[data-sort="name"]');
  assert.equal(await p.locator(".item.group .item-name").first().innerText(), "Collected");
  await p.click('[data-sort="name"]');
  assert.equal(await p.locator(".item.group .item-name").first().innerText(), "Design resources");
  await p.click('[data-sort="added"]');
  await p.click('[data-sort="added"]');
  assert.equal(await p.innerText('[data-sort="added"]'), "Oldest");
  await p.click('#categories [data-category="Video"]');
  assert.equal(await p.locator(".item").count(), 1);
  await p.keyboard.press("Control+k");
  await p.keyboard.type("Rocky");
  await p.click(".file-name");
  await p.waitForSelector("#drawer");
  assert.match(await p.innerText("#d-name"), /Rocky/);
  await p.keyboard.press("Escape");
  assert(await p.isHidden("#drawer"));
  await p.click('[data-filter="all"]');
  await p.click("#btn-pause-all");
  assert.equal(await p.locator('.item[data-status="downloading"]').count(), 0);
  await p.click("#btn-resume-all");
  await p.waitForSelector(".item[data-status=downloading]");
  await p.click("#open-dir");
  assert.match(await p.innerText("#toasts"), /requires the desktop app/);
});

test("validation and browser-supplied headers are restricted to the original URL", async t => {
  const p = await preview(t, true);
  await p.keyboard.press("Control+n");
  await p.fill("#m-url", "not a URL");
  await p.click("#m-ok");
  assert.match(await p.innerText("#m-error"), /HTTP or HTTPS/);
  await p.fill("#m-url", "https://example.test/a.zip");
  await p.click("#m-file-opts summary");
  await p.fill("#m-sha", "1234");
  await p.click("#m-ok");
  assert.match(await p.innerText("#m-error"), /SHA-256/);
  await p.fill("#m-sha", "");
  await p.fill("#m-conns", "999");
  await p.click("#m-ok");
  assert.match(await p.innerText("#m-error"), /1 to 32/);
  await p.click("#m-cancel");
  await p.evaluate(() => openAdd({ url: "https://example.test/source", headers: [["Cookie", "sample"]], source: "browser" }));
  await drop(p, "https://different.test/no-auth", { target: "#modal" });
  assert.deepEqual(await p.evaluate(() => chosenLinks().map(entry => entry.key === headerLink)), [true, false]);
  await p.fill("#m-url", "https://different.test/no-auth");
  assert.equal(await p.evaluate(() => pendingHeaders.length), 0);
  await p.click("#m-cancel");
  await paste(p, "body", "https://example.test/one\nhttps://example.test/two");
  assert.equal(await p.inputValue("#m-group"), "new");
});

test("settings, per-file limits, theme, concurrency and pause/resume", async t => {
  const p = await preview(t, true);
  await p.click('[data-view="settings"]');
  await p.click('#s-theme button[data-v="light"]');
  await p.fill("#s-concurrent", "1");
  await p.fill("#s-limit", "300");
  await p.click("#btn-save-settings");
  assert.equal(await p.getAttribute("html", "data-theme"), "light");
  assert.match(await p.innerText("#foot-speed"), /300 KB\/s/);
  await p.click('[data-filter="all"]');
  await drop(p, "https://example.test/file1\nhttps://example.test/file2");
  await p.click("#m-ok");
  await p.waitForSelector(".child[data-status=downloading]");
  assert.equal(await p.locator(".child[data-status=queued]").count(), 1);
  await p.click(".child[data-status=downloading] .file-name");
  await p.fill("#d-limit", "55");
  await p.fill("#d-conns", "2");
  await p.click("#d-limits-save");
  await p.waitForFunction(() => window.__devidm.state.totalSpeed === 55 * 1024);
  await p.click("#d-actions [data-act=pause]");
  await p.waitForSelector("#d-actions [data-act=resume]");
  await p.click("#d-close");
  await p.waitForSelector(".child[data-status=downloading]");
  await p.click(".item.group [data-act=pause]");
  assert.equal(await p.locator(".child[data-status=paused]").count(), 2);
});

test("speed preset covers fresh installs and only restores the three performance controls", async t => {
  const p = await preview(t, true);
  await p.click('[data-view="settings"]');
  await p.waitForSelector("#s-recommended");
  const values = () => p.evaluate(() =>
    ["s-concurrent", "s-conns", "s-limit", "s-retries", "s-stall"].map(id => document.getElementById(id).valueAsNumber)
  );
  assert.deepEqual(await values(), [6, 32, 0, 10, 30]);
  await p.fill("#s-dir", "C:\\Test\\Selected");
  await p.fill("#s-concurrent", "3");
  await p.fill("#s-conns", "16");
  await p.fill("#s-limit", "700");
  await p.fill("#s-retries", "5");
  await p.fill("#s-stall", "15");
  await p.check("#s-sha");
  await p.click("#btn-save-settings");
  await p.waitForFunction(() => window.__devidm.state.settings.engine.speed_limit_kbps === 700);
  await p.click('[data-filter="all"]');
  await p.click('[data-view="settings"]');
  assert.deepEqual(await values(), [3, 16, 700, 5, 15]);
  await p.click("#s-use-recommended");
  assert.deepEqual(await values(), [6, 32, 0, 5, 15]);
  assert(await p.isChecked("#s-sha"));
  assert.equal(await p.inputValue("#s-dir"), "C:\\Test\\Selected");
  assert.equal(await p.evaluate(() => window.__devidm.state.settings.engine.speed_limit_kbps), 700);
  await p.click("#btn-save-settings");
  await p.waitForFunction(() => window.__devidm.state.settings.engine.speed_limit_kbps === 0);
  assert.equal(await p.innerText("#foot-speed"), "Unlimited");
  assert(await p.isVisible("#s-recommended"));
  assert.equal(await p.inputValue("#s-signin"), "off");
  assert.match(await p.innerText("#tools-status"), /Deno/);
  await p.setViewportSize({ width: 360, height: 750 });
  assert(await p.evaluate(() => [...document.querySelectorAll(".settings .card")].every(e => e.scrollWidth <= e.clientWidth + 1)));
});

test("navigation and primary actions are reachable on short and narrow windows", async t => {
  const p = await preview(t);
  for (const [width, height] of [[360, 750], [660, 580], [860, 560], [1024, 700], [1180, 760], [1440, 900]]) {
    await p.setViewportSize({ width, height });
    const checkLayout = () => p.evaluate(() => {
      const blocks = ".titlebar, .main, .view-head, .file-grid, .selection-actions, .chart-card, .modal-actions, .statusbar";
      return Array.from(document.querySelectorAll(blocks)).filter(n =>
        n.clientWidth && n.scrollWidth > n.clientWidth + 1
      ).map(n => n.className);
    });
    assert.deepEqual(await checkLayout(), [], String(width));
    await p.check("#select-all");
    assert.deepEqual(await checkLayout(), [], String(width));
    await p.keyboard.press("Escape");
    await p.click(width <= 835 ? "#quick-add" : "#btn-add");
    await p.fill("#m-url", "https://example.test/1\nhttps://example.test/2");
    assert.deepEqual(await checkLayout(), [], String(width));
    const submit = await p.locator("#m-ok").boundingBox();
    assert(submit.x + submit.width <= width && submit.y + submit.height <= height, String(width));
    await p.keyboard.press("Escape");
  }
  assert(await p.evaluate(() => document.fonts.check("14px Inter")));
});

test("a thousand links stay reviewable, searchable and selectable without rendering a thousand rows", async t => {
  const p = await preview(t, true);
  const links = Array.from({ length: 1000 }, (_, i) => `https://example.test/clip-${i}.zip`);
  await drop(p, links.join("\n"));
  assert.equal(await p.locator("#m-review input").count(), 50);
  await p.click("#m-next");
  assert.match(await p.innerText("#m-range"), /51–100 of 1000/);
  await p.fill("#m-find", "clip-892.");
  await p.uncheck("#m-review input");
  await p.fill("#m-find", "");
  assert.match(await p.innerText("#m-summary"), /999 of 1000/);
  await p.check("#m-paused");
  await p.click("#m-ok");
  await p.waitForSelector(".item.group.collapsed");
  assert.equal(await p.locator(".item").count(), 1);
  await p.check(".item.group .pick");
  assert.match(await p.innerText("#selected-count"), /999 selected/);
  await p.keyboard.press("Escape");
  await p.fill("#search", "clip-892.");
  assert(await p.isVisible("#empty"));
  await p.fill("#search", "clip-891.");
  assert.equal(await p.locator(".item").count(), 1);
  assert.equal(await p.innerText(".item-name"), "clip-891.zip");
});

test("extension popup appends drops, reports errors and keeps existing capture settings", async t => {
  const p = await browser.newPage({ viewport: { width: 328, height: 600 }, colorScheme: "dark" });
  t.after(() => p.close());
  p.setDefaultTimeout(4000);
  await p.addInitScript(() => {
    window.browser = {
      storage: { local: { get: async defaults => defaults, set: async value => { window.saved = value; } } },
      runtime: { sendMessage: async message => {
        if (message.type === "review") {
          window.sent = message;
          return { ok: false, error: "Test unavailable helper" };
        }
        return { ok: true, version: "sample" };
      } },
    };
  });
  await p.goto(new URL("../extension/popup.html", import.meta.url).href);
  assert.match(await p.innerText("#status"), /Connected/);
  assert(await p.isDisabled("#review"));
  await p.fill("#links", "https://example.test/first");
  const dataTransfer = await p.evaluateHandle(() => {
    const data = new DataTransfer();
    data.setData("text/uri-list", "https://example.test/second");
    return data;
  });
  await p.dispatchEvent("body", "dragover", { dataTransfer });
  await p.dispatchEvent("body", "drop", { dataTransfer });
  await dataTransfer.dispose();
  await p.click("#review");
  assert.deepEqual(await p.evaluate(() => window.sent), {
    type: "review", text: "https://example.test/first\nhttps://example.test/second",
  });
  assert.equal(await p.innerText("#hint"), "Test unavailable helper");
  assert(await p.isEnabled("#review"));
  await p.click("summary");
  await p.fill("#types", "zip, mp4");
  await p.locator("#types").blur();
  assert.equal(await p.evaluate(() => window.saved.types), "zip, mp4");
  assert(await p.evaluate(() => document.body.scrollWidth <= 328 && document.body.scrollHeight <= 600));
});

test("extension sends only explicit links for review via Chromium and Firefox APIs", async () => {
  const script = await readFile(new URL("../extension/background.js", import.meta.url), "utf8");
  for (const kind of ["chrome", "browser"]) {
    const messages = [];
    let message, click;
    const api = {
      runtime: {
        sendNativeMessage: async (_host, body, callback) => {
          messages.push(body);
          const reply = { ok: true };
          callback?.(reply);
          return reply;
        },
        onInstalled: { addListener() {} }, onStartup: { addListener() {} },
        onMessage: { addListener(fn) { message = fn; } },
      },
      downloads: { onCreated: { addListener() {} } },
      contextMenus: { onClicked: { addListener(fn) { click = fn; } } },
    };
    runInNewContext(script, { [kind]: api, URL, TextEncoder });
    await click({ menuItemId: "devidm-selection", selectionText: "Notes: https://example.test/one?a=%2F&s=1, https://example.test/two" });
    assert.deepEqual(JSON.parse(JSON.stringify(messages[0])), {
      cmd: "review", urls: ["https://example.test/one?a=%2F&s=1", "https://example.test/two"],
    });
    const send = text => new Promise(resolve => message({ type: "review", text }, {}, resolve));
    assert(!(await send("file:///private.txt")).ok);
    assert(!(await send("https://example.test/" + "x".repeat(256 * 1024))).ok);
    assert((await send("# comment\nhttps://example.test/zip")).ok);
    assert.equal(messages.length, 2);
    assert.equal(messages[1].urls[0], "https://example.test/zip");
  }
});

test("extension resumes the same browser transfer on failure and deduplicates successful handoffs", async () => {
  const script = await readFile(new URL("../extension/background.js", import.meta.url), "utf8");
  for (const kind of ["chrome", "browser"]) {
    const actions = [], saved = { connected: true };
    let created, click, offline = true, attempts = 0;
    const api = {
      runtime: {
        sendNativeMessage: async (_host, body, callback) => {
          assert.equal(body.cmd, "add");
          attempts++;
          if (offline) {
            if (kind === "browser") throw Error("Native host missing");
            api.runtime.lastError = { message: "Native host missing" };
            callback();
            delete api.runtime.lastError;
            return;
          }
          callback?.({ ok: true });
          return { ok: true };
        },
        onInstalled: { addListener() {} }, onStartup: { addListener() {} }, onMessage: { addListener() {} },
      },
      storage: { local: { get: async () => saved, set: async obj => Object.assign(saved, obj) } },
      action: { setBadgeText() {}, setTitle() {} },
      cookies: { async getAll() { return []; } },
      downloads: {
        onCreated: { addListener(fn) { created = fn; } },
        async pause(id) { actions.push("pause " + id); if (id === 99) throw Error("Already finished"); },
        async cancel(id) { actions.push("cancel " + id); },
        async erase({ id }) { actions.push("erase " + id); },
        async resume(id) { actions.push("resume " + id); },
      },
      contextMenus: { onClicked: { addListener(fn) { click = fn; } } },
    };
    runInNewContext(script, { [kind]: api, URL, TextEncoder, navigator: { userAgent: "test" } });
    const item = { id: 1, state: "in_progress", url: "https://example.test/one.zip" };
    await created(item);
    assert.deepEqual(actions, ["pause 1", "resume 1"]);
    assert.equal(saved.connected, false);
    await created({ ...item, id: 2 });
    assert.equal(attempts, 1);
    offline = false;
    const choose = () => click({ menuItemId: "devidm-link", linkUrl: item.url });
    await Promise.all([choose(), choose()]);
    await choose();
    assert.equal(attempts, 2, "one immediate retry despite multiple simultaneous events");
    assert.equal(saved.connected, true);
    for (const extra of [{ paused: true }, { state: "complete" }, { url: "blob:local" }]) {
      await created({ ...item, ...extra });
    }
    await created({ ...item, id: 99 });
    await created({ ...item, id: 3, url: "https://example.test/two.zip" });
    assert.deepEqual(actions, ["pause 1", "resume 1", "pause 99", "pause 3", "cancel 3", "erase 3"]);
    assert.equal(attempts, 3);
  }
});

test("speed history is keyboard accessible and shows the latest sample", async t => {
  const p = await preview(t);
  await p.hover("#chart");
  assert.match(await p.innerText("#chart-value"), /s ago/);
  await p.focus("#chart");
  await p.keyboard.press("End");
  assert.match(await p.innerText("#chart-value"), /^Now/);
  await p.keyboard.press("ArrowLeft");
  assert.match(await p.innerText("#chart-value"), /0\.5s ago/);
  await p.keyboard.press("Escape");
  assert(await p.isHidden("#chart-value"));
});
