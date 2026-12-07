// End-to-end check of the browser path without a browser: speaks the native-messaging
// protocol to devidm-nmh exactly as Chrome/Firefox do, which forwards to the running app.
// usage: node scripts/test-native-host.mjs <path-to-devidm-nmh.exe> [url]
import { spawn } from "node:child_process";

const [exe, url] = process.argv.slice(2);
const host = spawn(exe, ["chrome-extension://test/"], { stdio: ["pipe", "pipe", "inherit"] });
let buf = Buffer.alloc(0);
const pending = [];
host.stdout.on("data", (d) => {
  buf = Buffer.concat([buf, d]);
  while (buf.length >= 4) {
    const n = buf.readUInt32LE(0);
    if (buf.length < 4 + n) break;
    pending.shift()?.(JSON.parse(buf.subarray(4, 4 + n)));
    buf = buf.subarray(4 + n);
  }
});
const send = (msg) => new Promise((res) => {
  pending.push(res);
  const b = Buffer.from(JSON.stringify(msg));
  const len = Buffer.alloc(4); len.writeUInt32LE(b.length);
  host.stdin.write(Buffer.concat([len, b]));
});

console.log("ping      ->", JSON.stringify(await send({ cmd: "ping" })));
console.log("bad cmd   ->", JSON.stringify(await send({ cmd: "exec", url: "calc.exe" })));
if (url) console.log("add       ->", JSON.stringify(await send({ cmd: "add", url, referrer: "https://example.com/", browser: "test" })));
host.stdin.end();
