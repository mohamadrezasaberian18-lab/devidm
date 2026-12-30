// Load the unpacked extension in a fresh Chrome for Testing profile. Only the
// native reply is simulated. The desktop suite checks the real native host.
import { strict as assert } from "node:assert";
import { once } from "node:events";
import { createServer } from "node:http";
import { mkdtemp, mkdir, writeFile, readFile } from "node:fs/promises";
import { resolve, join } from "node:path";
import { setTimeout as wait } from "node:timers/promises";
import { chromium } from "playwright";

const extension = resolve(process.argv[2] || "extension");
const target = resolve("target");
await mkdir(target, { recursive: true });
const profile = await mkdtemp(join(target, "chromium-"));
const downloads = join(profile, "out");
await mkdir(downloads);
await mkdir(join(profile, "Default"));
await writeFile(join(profile, "Default", "Preferences"), JSON.stringify({
  download: { default_directory: downloads, prompt_for_download: false, directory_upgrade: true },
}));

const data = Buffer.alloc(1024 * 1024, "Devidm test\r\n");
const requests = [];
const server = createServer(async (req, res) => {
  requests.push(req.url);
  res.writeHead(200, {
    "Content-Type": "text/plain", "Content-Length": data.length,
    "Content-Disposition": 'attachment; filename="test.txt"',
  });
  for (let i = 0; i < data.length; i += 16384) {
    if (res.destroyed) return;
    res.write(data.subarray(i, i + 16384));
    await wait(22);
  }
  res.end();
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const url = `http://127.0.0.1:${server.address().port}/`;

async function until(get, test) {
  for (let i = 0; i < 80; i++) {
    const value = await get();
    if (test(value)) return value;
    await wait(100);
  }
  throw Error("Timed out waiting for the browser to update the download.");
}

let ctx;
try {
  ctx = await chromium.launchPersistentContext(profile, {
    headless: true, channel: "chromium", acceptDownloads: true, downloadsPath: downloads,
    args: ["--disable-extensions-except=" + extension, "--load-extension=" + extension],
  });
  const errors = [];
  ctx.on("weberror", e => errors.push(e.error().message));
  const worker = ctx.serviceWorkers()[0] || await ctx.waitForEvent("serviceworker", { timeout: 10000 });
  const id = new URL(worker.url()).hostname;
  assert.equal(id, "jblbceieencnjmgcgmjgffhkckdfhdhb");
  await until(() => worker.evaluate(() => chrome.storage.local.get("lastCheck")), value => value.lastCheck);
  await worker.evaluate(() => {
    self.changes = [];
    self.messages = [];
    self.connectedForTest = false;
    self.nativeMessage = async msg => {
      self.messages.push(msg);
      return self.connectedForTest ? { ok: true, version: "sample" } : null;
    };
    chrome.downloads.onChanged.addListener(item => {
      if (item.paused) self.changes.push([item.id, item.paused.current ? "paused" : "resumed"]);
    });
    chrome.downloads.onErased.addListener(id => self.changes.push([id, "erased"]));
  });

  const page = await ctx.newPage();
  page.setDefaultTimeout(5000);
  await page.setViewportSize({ width: 328, height: 600 });
  await page.goto(`chrome-extension://${id}/popup.html`);
  await page.getByText("Not connected", { exact: true }).waitFor();
  assert.equal(await page.locator("img.mark").evaluate(e => e.naturalWidth), 48);
  await page.locator("#links").fill(url + "first");
  const session = await ctx.newCDPSession(page);
  for (const type of ["dragEnter", "dragOver", "drop"]) {
    await session.send("Input.dispatchDragEvent", {
      type, x: 50, y: 105,
      data: { items: [{ mimeType: "text/uri-list", data: url + "second" }], dragOperationsMask: 1 },
    });
  }
  await page.click("#review");
  await page.waitForFunction(() => !document.getElementById("review").disabled);
  assert.match(await page.innerText("#hint"), /Connect browsers/);
  assert.equal(await page.inputValue("#links"), url + "first\n" + url + "second");
  assert.deepEqual(await worker.evaluate(() => self.messages.at(-1)), { cmd: "review", urls: [url + "first", url + "second"] });

  // Simulate an app that became unreachable after the previous ping.
  await worker.evaluate(() => chrome.storage.local.set({ connected: true }));
  const start = path => worker.evaluate(url => chrome.downloads.download({ url }), url + path);
  const first = await start("fallback");
  const file = await until(
    () => worker.evaluate(async id => (await chrome.downloads.search({ id }))[0], first),
    value => value?.state === "complete",
  );
  assert.equal(resolve(file.filename, ".."), downloads);
  assert(data.equals(await readFile(file.filename)));
  assert.equal((await worker.evaluate(() => chrome.storage.local.get("connected"))).connected, false);
  assert.deepEqual(await worker.evaluate(() => self.changes), [[first, "paused"], [first, "resumed"]]);

  await worker.evaluate(() => { self.connectedForTest = true; });
  await page.click("#retry");
  await page.getByText("Connected · vsample", { exact: true }).waitFor();
  const second = await start("accepted");
  const events = await until(() => worker.evaluate(() => self.changes), list => list.at(-1)?.[1] === "erased");
  assert.deepEqual(events.slice(-2), [[second, "paused"], [second, "erased"]]);
  assert.deepEqual(requests, ["/fallback", "/accepted"]);
  assert.deepEqual(errors, []);
  console.log("PASS Chromium popup, logo, dropped links, reconnect, single-request fallback and accepted handoff");
} finally {
  await ctx?.close();
  server.close();
  server.closeAllConnections();
}
