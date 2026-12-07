// Local HTTP server with Range support and per-connection throttling, for manual and
// crash-recovery testing of the desktop app.
// usage: node scripts/range-server.mjs <file> [port=5179] [KiB/s per connection=512]
import { createServer } from "node:http";
import { statSync, createReadStream } from "node:fs";
import { basename } from "node:path";

const [file, port = "5179", rate = "512"] = process.argv.slice(2);
const size = statSync(file).size;
const bytesPerTick = (parseInt(rate, 10) * 1024) / 10; // 100 ms ticks

createServer((req, res) => {
  let start = 0, end = size - 1, status = 200;
  const m = /bytes=(\d+)-(\d*)/.exec(req.headers.range || "");
  if (m) {
    start = +m[1];
    end = m[2] ? Math.min(+m[2], size - 1) : size - 1;
    if (start >= size) { res.writeHead(416, { "Content-Range": `bytes */${size}` }); return res.end(); }
    status = 206;
  }
  const headers = {
    "Accept-Ranges": "bytes",
    "Content-Length": end - start + 1,
    "Content-Type": "application/octet-stream",
    "Content-Disposition": `attachment; filename="${basename(file)}"`,
    ETag: `"${size}-fixed"`,
  };
  if (status === 206) headers["Content-Range"] = `bytes ${start}-${end}/${size}`;
  res.writeHead(status, headers);
  if (bytesPerTick === 0) { // unthrottled: stream at full speed
    createReadStream(file, { start, end, highWaterMark: 1 << 20 }).pipe(res);
    return;
  }
  const stream = createReadStream(file, { start, end, highWaterMark: Math.max(4096, bytesPerTick | 0) });
  stream.on("data", (chunk) => {
    stream.pause();
    res.write(chunk, () => setTimeout(() => stream.resume(), 100));
  });
  stream.on("end", () => res.end());
  req.on("close", () => stream.destroy());
}).listen(+port, "127.0.0.1", () => console.log(`serving ${file} (${size} bytes) on http://127.0.0.1:${port}/ at ${rate} KiB/s per connection`));
