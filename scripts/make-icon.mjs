// Renders the Devidm mark (white downward chevron over a baseline, on a black rounded
// square) to a 1024×1024 PNG using only Node built-ins. Feed it to `tauri icon`.
import { deflateSync } from "node:zlib";
import { writeFileSync, mkdirSync } from "node:fs";
import { dirname } from "node:path";

const out = process.argv[2] ?? "app/src-tauri/icons/source.png";
const N = parseInt(process.argv[3] ?? "1024", 10);
const K = 1024 / N; // render in 1024-space, sample per output pixel
const px = Buffer.alloc(N * N * 4);

const sdRoundRect = (x, y, cx, cy, hw, hh, r) => {
  const qx = Math.abs(x - cx) - hw + r, qy = Math.abs(y - cy) - hh + r;
  return Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0) - r;
};
const sdSegment = (x, y, ax, ay, bx, by, w) => {
  const pax = x - ax, pay = y - ay, bax = bx - ax, bay = by - ay;
  const h = Math.max(0, Math.min(1, (pax * bax + pay * bay) / (bax * bax + bay * bay)));
  return Math.hypot(pax - bax * h, pay - bay * h) - w;
};
const cov = (d) => Math.max(0, Math.min(1, 0.5 - d / K)); // 1px anti-aliasing at output size

for (let py = 0; py < N; py++) {
  for (let px_ = 0; px_ < N; px_++) {
    const x = (px_ + 0.5) * K, y = (py + 0.5) * K;
    const bg = cov(sdRoundRect(x, y, 512, 512, 470, 470, 210));
    const stroke = 46;
    const glyph = Math.max(
      cov(sdSegment(x, y, 512, 250, 512, 610, stroke)),        // stem
      cov(sdSegment(x, y, 340, 460, 512, 632, stroke)),        // chevron left
      cov(sdSegment(x, y, 684, 460, 512, 632, stroke)),        // chevron right
      cov(sdSegment(x, y, 330, 770, 694, 770, stroke)),        // baseline
    );
    const v = Math.round(255 * glyph);
    const i = (py * N + px_) * 4;
    px[i] = px[i + 1] = px[i + 2] = v;
    px[i + 3] = Math.round(255 * bg);
  }
}

const crcTable = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
const crc = (buf) => {
  let c = 0xffffffff;
  for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
};
const chunk = (type, data) => {
  const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
  const td = Buffer.concat([Buffer.from(type), data]);
  const c = Buffer.alloc(4); c.writeUInt32BE(crc(td));
  return Buffer.concat([len, td, c]);
};
const ihdr = Buffer.alloc(13);
ihdr.writeUInt32BE(N, 0); ihdr.writeUInt32BE(N, 4);
ihdr[8] = 8; ihdr[9] = 6; ihdr[10] = 0; ihdr[11] = 0; ihdr[12] = 0;
const raw = Buffer.alloc(N * (N * 4 + 1));
for (let y = 0; y < N; y++) px.copy(raw, y * (N * 4 + 1) + 1, y * N * 4, (y + 1) * N * 4);
const png = Buffer.concat([
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
  chunk("IHDR", ihdr), chunk("IDAT", deflateSync(raw, { level: 9 })), chunk("IEND", Buffer.alloc(0)),
]);
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, png);
console.log(`wrote ${out} (${png.length} bytes)`);
