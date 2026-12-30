// Controlled local comparison. Run: node scripts/benchmark.mjs <CLI> [other CLI ...]
// The timer includes process startup and final sync, excludes hash verification.
// Use the real defaults unless a scenario explicitly tests one connection.
import { createHash, randomBytes } from "node:crypto";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { createReadStream } from "node:fs";
import { mkdtemp, rmdir, unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";
import { promisify } from "node:util";
import { once } from "node:events";

const run = promisify(execFile);
const cli = process.argv.slice(2).map(p => resolve(p));
if (!cli.length) throw Error("Provide the path to one or more Devidm CLI binaries");
const rounds = Number(process.env.ROUNDS || 5);
if (!Number.isSafeInteger(rounds) || rounds < 1) throw Error("ROUNDS must be a positive whole number");
const MiB = 1024 ** 2;
const dir = await mkdtemp(join(tmpdir(), "devidm-bench-"));
async function fileHash(path) {
  const hasher = createHash("sha256");
  for await (const chunk of createReadStream(path)) hasher.update(chunk);
  return hasher.digest("hex");
}
function median(times) {
  const sorted = times.sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}
const cases = [
  { title: "192 KiB, 100 ms response delay", size: 192 * 1024, latency: 100 },
  { title: "2 MiB, no ranges, 100 ms delay", size: 2 * MiB, latency: 100, plain: true },
  { title: "8 MiB, one connection, 100 ms delay", size: 8 * MiB, latency: 100, connections: 1 },
  { title: "32 MiB, 150 ms response delay", size: 32 * MiB, latency: 150 },
  { title: "40 MiB, 640 KiB/s per connection", size: 40 * MiB, cap: 640 * 1024 },
  { title: "96 MiB, 1 MiB/s per connection", size: 96 * MiB, cap: MiB },
  { title: "256 MiB, unrestricted", size: 256 * MiB },
];
for (const test of cases) {
  const data = randomBytes(test.size);
  const expected = createHash("sha256").update(data).digest("hex");
  let requests = 0;
  const server = createServer(async (req, res) => {
    requests++;
    const match = !test.plain && /^bytes=(\d+)-(\d*)$/.exec(req.headers.range || "");
    const start = match ? +match[1] : 0;
    const end = match && match[2] ? Math.min(+match[2], data.length - 1) : data.length - 1;
    const headers = { "Content-Length": end + 1 - start, "ETag": '"v1"' };
    if (match) headers["Content-Range"] = `bytes ${start}-${end}/${data.length}`;
    if (test.latency) await wait(test.latency);
    if (res.destroyed) return;
    res.writeHead(match ? 206 : 200, headers);
    if (!test.cap) return res.end(data.subarray(start, end + 1));
    res.flushHeaders();
    const begin = performance.now(), step = Math.max(1, Math.floor(test.cap / 20));
    for (let at = start; at <= end; at += step) {
      const next = Math.min(end + 1, at + step);
      await wait(Math.max(1, begin + (next - start) * 1000 / test.cap - performance.now()));
      if (res.destroyed) return;
      res.write(data.subarray(at, next));
    }
    res.end();
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const url = `http://127.0.0.1:${server.address().port}/sample.bin`;
  const times = cli.map(() => []);
  try {
    for (let round = 0; round < rounds; round++) {
      for (let i = 0; i < cli.length; i++) {
        const index = (round + i) % cli.length;
        const exe = cli[index];
        requests = 0;
        const start = performance.now();
        const args = ["get", url, "-o", dir];
        if (test.connections) args.push("-c", String(test.connections));
        await run(exe, args, { windowsHide: true, timeout: 90000 });
        const ms = Math.round(performance.now() - start);
        const file = join(dir, "sample.bin");
        if (await fileHash(file) !== expected) throw Error("SHA-256 mismatch");
        await unlink(file);
        console.log(`${test.title} | ${basename(exe)} | ${ms} ms | ${requests} request${requests === 1 ? "" : "s"} | SHA-256 OK`);
        times[index].push(ms);
      }
    }
    console.log(`${test.title} | median ms`, times.map(median));
  } finally { server.close(); server.closeAllConnections(); }
}
await rmdir(dir);
