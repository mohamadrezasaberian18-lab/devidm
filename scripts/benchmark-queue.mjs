// Windows queue benchmark with an isolated data directory, never a user's queue.
import { strict as assert } from "node:assert";
import { once } from "node:events";
import { execFile, spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtemp, mkdir, writeFile, readFile, unlink } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve, join } from "node:path";
import { setTimeout as wait } from "node:timers/promises";
import { promisify } from "node:util";
import { existsSync } from "node:fs";

// Run after the Windows build with Devidm and its tray instance closed.
// Usage: node scripts/benchmark-queue.mjs target/release 3/16,default
const folder = resolve(process.argv[2] || "target/release");
const configs = (process.argv[3] || "3/16,default").split(",").map((label) => {
  if (label === "default") return {};
  if (!/^\d+(\/\d+)?$/.test(label)) throw Error("Choose default or files/connections, for example 6/32.");
  const [files, connections] = label.split("/").map(Number);
  if (files < 1 || files > 32 || connections < 1 || connections > 32) throw Error("Use 1 to 32 files or connections.");
  return { files, connections };
});
const rounds = +(process.env.ROUNDS || 3);
const run = promisify(execFile);
if (!Number.isSafeInteger(rounds) || rounds < 1) throw Error("ROUNDS must be a positive whole number.");
const MiB = 1024 ** 2;
const tests = [
  { title: "24 small files at 100ms", count: 24, size: 192 * 1024, latency: 100 },
  { title: "12 files without ranges at 2MiB/s each", count: 12, size: MiB, cap: 2 * MiB, plain: true },
  { title: "12 small files with six server slots", count: 12, size: 192 * 1024, latency: 120, slots: 6 },
  { title: "6 segmented files at 2MiB/s per connection", count: 6, size: 8 * MiB, cap: 2 * MiB },
];
if (
  spawnSync(
    "powershell.exe",
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "if(Get-Process -Name 'devidm-app' -ErrorAction SilentlyContinue) {exit 1}",
    ],
    { windowsHide: true },
  ).status !== 0
) {
  throw Error("Close any running Devidm window or tray app before testing.");
}
await mkdir(resolve("target"), { recursive: true });
const scratch = await mkdtemp(resolve("target", "queue-bench-"));
const appExe = join(folder, "devidm-app.exe");
const cliExe = join(folder, "devidm-cli.exe");
assert(existsSync(appExe) && existsSync(cliExe));
console.log("Testing", folder, "in", scratch);
let test,
  data,
  requests,
  throttled,
  peak,
  active = 0;
const server = createServer(async (req, res) => {
  requests++;
  if (test.slots && active >= test.slots) {
    throttled++;
    return res.writeHead(429, { "Content-Length": 0 }).end();
  }
  active++;
  peak = Math.max(peak, active);
  res.once("close", () => active--);
  const match = !test.plain && /^bytes=(\d+)-(\d*)$/.exec(req.headers.range || "");
  const start = match ? +match[1] : 0;
  const end = match?.[2] ? Math.min(+match[2], data.length - 1) : data.length - 1;
  const headers = { "Content-Length": end - start + 1, ETag: '"local"' };
  if (match) headers["Content-Range"] = `bytes ${start}-${end}/${data.length}`;
  if (test.latency) await wait(test.latency);
  if (res.destroyed) return;
  res.writeHead(match ? 206 : 200, headers);
  if (!test.cap) return res.end(data.subarray(start, end + 1));
  res.flushHeaders();
  const begin = performance.now();
  for (let at = start; at <= end; at += 65536) {
    const next = Math.min(end + 1, at + 65536);
    await wait(Math.max(1, begin + ((next - start) * 1000) / test.cap - performance.now()));
    if (res.destroyed) return;
    res.write(data.subarray(at, next));
  }
  res.end();
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const url = "http://127.0.0.1:" + server.address().port + "/";
try {
  for (const { files, connections } of configs) {
    const temp = await mkdtemp(join(scratch, "profile-"));
    const dir = join(temp, "out");
    await mkdir(dir);
    const settings = {
      download_dir: dir,
      organize_by_category: false,
      max_concurrent: files,
      connections_per_download: connections,
    };
    await writeFile(join(temp, "settings.json"), JSON.stringify(settings));
    await writeFile(
      join(temp, "app-settings.json"),
      JSON.stringify({ clipboard_monitor: false, close_to_tray: false, notify_on_complete: false }),
    );
    const env = { ...process.env, WEBVIEW2_USER_DATA_FOLDER: join(temp, "webview"), DEVIDM_DATA_DIR: temp };
    const app = spawn(appExe, [], { windowsHide: true, env, stdio: ["ignore", "ignore", "inherit"] });
    const command = async (...args) =>
      JSON.parse((await run(cliExe, [...args, "--json"], { env, windowsHide: true, timeout: 6000 })).stdout);
    try {
      let stats;
      for (let i = 0; i < 80; i++) {
        if (app.exitCode != null) throw Error("app exited " + app.exitCode);
        try {
          stats = await command("stats");
          break;
        } catch {
          await wait(100);
        }
      }
      assert.equal(stats?.total, 0);
      const opts = await command("settings");
      const label = opts.max_concurrent + "/" + opts.connections_per_download;
      console.log("File and connection limits", label);
      for (const scenario of tests) {
        test = scenario;
        const times = [];
        for (let i = 0; i < rounds; i++) {
          data = randomBytes(test.size);
          const names = Array.from({ length: test.count }, (_, n) => `${tests.indexOf(test)}-${i}-${n}.bin`);
          requests = throttled = peak = 0;
          const start = performance.now();
          const response = await command(
            "add",
            ...names.map((n) => url + n),
            "--group",
            "Test " + tests.indexOf(test) + " " + i,
          );
          assert.equal(response.length, test.count);
          while (!names.every((name) => existsSync(join(dir, name)))) {
            if (performance.now() - start > 30000) throw Error("Timed out waiting for group");
            await wait(5);
          }
          const ms = Math.round(performance.now() - start);
          for (const name of names) {
            const file = join(dir, name);
            assert(data.equals(await readFile(file)));
            await unlink(file);
          }
          times.push(ms);
          console.log(
            test.title,
            label,
            ms,
            "ms",
            requests,
            "requests",
            throttled,
            "throttled",
            peak,
            "peak",
            names.length,
            "files OK",
          );
        }
        times.sort((a, b) => a - b);
        const mid = Math.floor(times.length / 2);
        console.log(test.title, label, "median ms", times.length % 2 ? times[mid] : (times[mid - 1] + times[mid]) / 2);
      }
      assert.equal(
        (await command("stats")).completed,
        tests.reduce((n, t) => n + t.count * rounds, 0),
      );
      const close = once(app, "exit");
      const closed = spawnSync(
        "powershell.exe",
        ["-NoProfile", "-NonInteractive", "-Command", "(Get-Process -Id " + app.pid + ").CloseMainWindow()"],
        { encoding: "utf8", windowsHide: true },
      );
      assert.equal(closed.stdout.trim(), "True");
      await Promise.race([close, wait(6000, undefined, { ref: false })]);
      assert.equal(app.exitCode, 0);
    } finally {
      if (app.exitCode == null) app.kill();
    }
  }
} finally {
  server.close();
  server.closeAllConnections();
}
