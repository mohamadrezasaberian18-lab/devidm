// End-to-end test of the actual Windows shell, with an isolated queue and WebView.
// Build a debug app first. Run with the normal Devidm window and tray app closed.
import { strict as assert } from "node:assert";
import { once } from "node:events";
import { execFile, spawn } from "node:child_process";
import { promisify } from "node:util";
import { randomBytes, createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile, readFile, readdir } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve, join } from "node:path";
import { setTimeout as wait } from "node:timers/promises";
import { chromium } from "playwright";

const build = resolve(process.env.CARGO_TARGET_DIR || "target");
const app = join(build, "debug", "devidm-app.exe");
const cli = join(build, "debug", "devidm.exe");
const helper = join(build, "debug", "devidm-nmh.exe");
assert([app, cli, helper].every(file => existsSync(file)), "Build the debug Windows app, CLI and browser helper first.");
const tmp = await mkdtemp(join(build, "smoke-"));
const downloads = join(tmp, "downloads");
const hash = data => createHash("sha256").update(data).digest("hex");
const MiB = 1024 ** 2;
const body = randomBytes(10 * MiB);
const requests = [];
const server = createServer(async (req, res) => {
  const match = /bytes=(\d+)-(\d*)/.exec(req.headers.range || "");
  const start = match ? +match[1] : 0;
  const end = match?.[2] ? Math.min(+match[2], body.length - 1) : body.length - 1;
  requests.push({ path: req.url, start, end });
  const headers = { "Content-Length": end + 1 - start, "ETag": '"stable"', "Content-Type": "application/octet-stream" };
  if (match) headers["Content-Range"] = `bytes ${start}-${end}/${body.length}`;
  res.writeHead(match ? 206 : 200, headers);
  for (let at = start; at <= end; at += 65536) {
    if (res.destroyed) return;
    res.write(body.subarray(at, Math.min(end + 1, at + 65536)));
    await wait(55);
  }
  res.end();
});
async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}
const port = await listen(server);
const settings = { download_dir: downloads, organize_by_category: false, max_concurrent: 2, connections_per_download: 4, compute_sha256: true };
await mkdir(downloads);
await writeFile(join(tmp, "settings.json"), JSON.stringify(settings));
await writeFile(join(tmp, "app-settings.json"), JSON.stringify({ clipboard_monitor: false, close_to_tray: false, notify_on_complete: false }));
const errors = [];
const run = promisify(execFile);
async function command(...args) {
  const result = await run(cli, [...args, "--json"], {
    windowsHide: true, env: { ...process.env, DEVIDM_DATA_DIR: tmp }, timeout: 10000,
  });
  return JSON.parse(result.stdout);
}
async function fromBrowser(message) {
  // Native messaging uses a four-byte length prefix followed by UTF-8 JSON.
  const child = spawn(helper, [], { windowsHide: true, env: { ...process.env, DEVIDM_DATA_DIR: tmp }, timeout: 10000 });
  const chunks = [];
  child.stdout.on("data", chunk => chunks.push(chunk));
  const body = Buffer.from(JSON.stringify(message));
  const header = Buffer.alloc(4);
  header.writeUInt32LE(body.length);
  child.stdin.end(Buffer.concat([header, body]));
  const [code] = await once(child, "close");
  assert.equal(code, 0);
  const bytes = Buffer.concat(chunks);
  assert.equal(bytes.readUInt32LE(), bytes.length - 4);
  return JSON.parse(bytes.subarray(4).toString());
}

let proc, browser, page;
async function launch() {
  const temp = createServer(), debug = await listen(temp);
  await new Promise(resolve => temp.close(resolve));
  proc = spawn(app, [], { windowsHide: true, stdio: ["ignore", "ignore", "inherit"], env: {
    ...process.env, WEBVIEW2_USER_DATA_FOLDER: join(tmp, "webview"), DEVIDM_DATA_DIR: tmp, DEVIDM_DEBUG_PORT: String(debug),
  } });
  const endpoint = "http://127.0.0.1:" + debug;
  for (let i = 0; i < 160; i++) {
    if (proc.exitCode !== null) throw Error("Debug app exited. Close other Devidm instances and retry.");
    try {
      const tabs = await (await fetch(endpoint + "/json/list")).json();
      if (tabs.some(t => t.url.includes("tauri.localhost"))) break;
    } catch { /* wait for WebView2 */ }
    await wait(125);
  }
  browser = await chromium.connectOverCDP(endpoint, { timeout: 5000 });
  for (let i = 0; i < 50; i++) {
    page = browser.contexts().flatMap(c => c.pages()).find(p => p.url().includes("tauri.localhost"));
    if (page) break;
    await wait(100);
  }
  assert(page, "No Tauri WebView found");
  page.setDefaultTimeout(7500);
  page.on("pageerror", e => errors.push(e.message));
  page.on("console", m => { if (m.type() === "error") console.error(m.text()); });
  await page.waitForSelector("#splash.out, #splash.gone", { state: "attached" });
  await page.evaluate(() => localStorage.setItem("devidm.autoupdate", "off"));
}
async function quit() {
  const done = once(proc, "exit");
  await page.click("#win-close", { noWaitAfter: true }).catch(() => {});
  await Promise.race([done, wait(6000, undefined, { ref: false })]);
  assert.equal(proc.exitCode, 0, "App did not quit cleanly");
  await browser.close().catch(() => {});
  proc = null;
}
async function screenshot(name) {
  if (process.env.DEVIDM_SCREENSHOTS) await page.screenshot({path:join(tmp, name + ".png")});
}
async function drop(text) {
  // Exercise the WebView's drag pipeline, including native handling and navigation prevention.
  const cdp = await page.context().newCDPSession(page);
  try {
    const box = await page.locator("#empty").boundingBox();
    const drag = {
      x: Math.round(box.x + box.width / 2), y: Math.round(box.y + box.height / 2),
      data: { items: [{ mimeType: "text/uri-list", data: text }], dragOperationsMask: 1 },
    };
    for (const type of ["dragEnter", "dragOver", "drop"]) {
      await cdp.send("Input.dispatchDragEvent", { type, ...drag });
      if (type === "dragOver") assert(await page.isVisible("#drop-overlay"));
    }
  } finally { await cdp.detach(); }
}

console.log("Testing with temporary data in", tmp);
try {
  await launch();
  await screenshot("empty");
  assert(await page.evaluate(() => document.fonts.check("14px Inter")));
  assert(await page.locator(".brand-mark svg").count());
  const urls = ["kit.zip", "footage.mp4", "notes.pdf"].map(n => "http://127.0.0.1:" + port + "/" + n);
  assert((await fromBrowser({ cmd: "ping" })).ok);
  assert(!(await fromBrowser({ cmd: "review", urls: ["file:///tmp/unsupported"] })).ok);
  assert(!(await fromBrowser({ cmd: "ctl", op: "list" })).ok);
  await page.click("#btn-add");
  await page.fill("#m-url", urls[0]);
  assert((await fromBrowser({ cmd: "review", urls })).ok);
  // A second prompt should wait behind the one we are still editing.
  assert.equal(await page.inputValue("#m-url"), urls[0]);
  await page.click("#m-cancel");
  await page.waitForSelector("#m-review input");
  assert.equal(await page.locator("#m-review input:checked").count(), 3);
  assert.equal(requests.length, 0);
  await page.click("#m-cancel");

  await drop(["# browser drag", ...urls, urls[2] + "#copy"].join("\r\n"));
  await page.waitForSelector("#modal[open]");
  assert.equal(await page.locator("#m-review input:checked").count(), 3);
  assert.match(await page.innerText("#m-summary"), /1 repeated/);
  await page.fill("#m-group-name", "Studio pack");
  await page.check("#m-paused");
  await screenshot("review");
  await page.click("#m-ok");
  await page.waitForSelector('.item.group[data-status="paused"]');
  assert.equal(await page.locator(".item.child").count(), 3);
  assert.equal(requests.length, 0, "Paused batch must make no network requests");
  await page.click(".group [data-act=resume]");
  await page.waitForFunction(() => [...window.__devidm.state.tasks.values()].filter(t => t.status === "downloading" && t.downloaded > 0).length === 2);
  assert.match(await page.innerText(".group .item-meta"), /1 queued/);
  assert(await page.locator(".group .bar").getAttribute("aria-valuenow") !== null);
  await screenshot("transfers");
  await page.click(".group [data-act=pause]");
  await page.waitForFunction(() => [...window.__devidm.state.tasks.values()].every(t => t.status === "paused"));
  const retained = await page.evaluate(() => [...window.__devidm.state.tasks.values()].reduce((s,t)=>s+t.downloaded,0));
  assert(retained > 0);
  await page.click(".group [data-act=menu]");
  await page.click('[data-action="rename"]');
  await page.fill("#confirm-input", "Studio archive");
  await page.click("#confirm-ok");
  await page.waitForFunction(() => document.querySelector(".group .item-name").textContent === "Studio archive");
  await quit();
  await launch();
  await page.waitForSelector('.item.group[data-status="paused"]');
  assert.equal(await page.innerText(".group .item-name"), "Studio archive");
  assert.equal(await page.evaluate(() => [...window.__devidm.state.tasks.values()].reduce((s,t)=>s+t.downloaded,0)), retained);
  await page.click(".group [data-act=resume]");
  await page.waitForSelector('.item.group[data-status="completed"]', { timeout: 22000 });
  assert.equal((await readdir(downloads)).length, 3);
  for (const name of ["kit.zip", "footage.mp4", "notes.pdf"]) {
    assert.equal(hash(await readFile(join(downloads, name))), hash(body));
  }
  await screenshot("complete");
  await page.click(".group .pick");
  await page.click('[data-multi="remove"]');
  await page.click("#confirm-ok");
  await page.waitForSelector("#empty");
  assert.equal((await readdir(downloads)).length, 3, "Finished files must remain on disk");

  // The CLI talks to the same manager over the real local pipe.
  const cliUrls = ["alpha.zip", "beta.zip", "gamma.zip"].map(name => "http://127.0.0.1:" + port + "/" + name);
  const added = await command("add", cliUrls[0], cliUrls[0], cliUrls[1], "--group", "CLI group", "--paused");
  assert.equal(added[0].id, added[1].id);
  assert(added[1].duplicate);
  assert(!added[2].duplicate);
  const group = String(added[0].group.id);
  await command("add", cliUrls[2], "--group-id", group, "--paused");
  await page.waitForFunction(() => document.querySelectorAll(".item.child").length === 3);
  assert.equal(await page.innerText(".group .item-name"), "CLI group");
  assert.equal((await command("list", "--group-id", group)).tasks.length, 3);
  await command("resume", "--group-id", group);
  await page.waitForSelector('.item.child[data-status="downloading"]');
  await command("pause", "--group-id", group);
  await page.waitForFunction(() => [...window.__devidm.state.tasks.values()].every(t => t.status === "paused"));
  await page.click(".group .pick");
  await page.click('[data-multi="remove"]');
  await page.click("#confirm-ok");
  await page.waitForSelector("#empty");
  assert.equal((await command("list")).tasks.length, 0);
  for (let i = 0; i < 50 && (await readdir(downloads)).length > 3; i++) await wait(100);
  assert.equal((await readdir(downloads)).length, 3, "Clean up removed partial downloads");
  // The fixture has saved limits. Applying the preset must leave the chosen
  // destination, integrity preference and other unrelated settings alone.
  await page.click('[data-view="settings"]');
  await page.waitForSelector("#s-use-recommended");
  assert.equal(await page.inputValue("#s-concurrent"), "2");
  assert.equal(await page.inputValue("#s-conns"), "4");
  await page.click("#s-use-recommended");
  await page.waitForSelector("#s-recommended");
  assert.equal(await page.inputValue("#s-concurrent"), "6");
  assert.equal(await page.inputValue("#s-conns"), "32");
  assert.equal(await page.inputValue("#s-limit"), "0");
  assert(await page.isChecked("#s-sha"));
  assert.equal(await page.inputValue("#s-dir"), downloads);
  await page.click("#btn-save-settings");
  await page.waitForFunction(() => window.__devidm.state.settings.engine.max_concurrent === 6);
  const saved = await command("settings");
  assert.equal(saved.connections_per_download, 32);
  assert.equal(saved.max_concurrent, 6);
  assert.equal(saved.download_dir, downloads);
  const prefs = JSON.parse(await readFile(join(tmp, "settings.json"), "utf8"));
  assert.equal(prefs.compute_sha256, true);
  assert.equal(prefs.media_sign_in.kind, "off");
  await screenshot("recommended");
  await quit();
  assert.deepEqual(errors, []);
  console.log("PASS: drop, review, group, queue limit, pause, rename, restart, resume, three SHA-256 checks, safe bulk removal, browser helper, CLI groups and saved speed preset");
} catch (e) {
  if (page) {
    await screenshot("error").catch(() => {});
    console.error((await page.locator("body").innerText({timeout:1500}).catch(() => "")).slice(0, 1800));
  }
  console.error(errors);
  throw e;
} finally {
  if (proc && proc.exitCode === null) proc.kill();
  if (browser) await browser.close().catch(() => {});
  server.close(); server.closeAllConnections();
}
