// Rebuild all shipped icons, brand exports and NSIS artwork from one vector mark.
// No installed typefaces are needed. The wordmark is the original outlined lettering.
import "./gen-brand.mjs";
import { Resvg } from "@resvg/resvg-js";
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync, copyFileSync, mkdirSync, readdirSync } from "node:fs";

const source = readFileSync("brand/logos/symbol/symbol-dark.svg", "utf8").trim();
const light = source.replace(/#[a-f0-9]{6}/gi, color => ({
  "#a1ffe1": "#15b995", "#45e3c2": "#008f81", "#10a5cb": "#0074ac",
  "#c5fff3": "#15c9b2", "#28bdb1": "#0a777c", "#44b7ff": "#2975df",
  "#5856f7": "#4730cc", "#27c4b8": "#037486", "#59e8b3": "#069884",
  "#a2ffe1": "#18c388",
})[color] || color);
writeFileSync("brand/logos/symbol/symbol-light.svg", light + "\n");
copyFileSync("brand/logos/symbol/symbol-dark.svg", "app/ui/mark.svg");

const svg = (w, h, content) => `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">${content}</svg>`;
const place = (art, x, y, scale) => `<g transform="translate(${x} ${y}) scale(${scale})">${art.replace(/^<svg[^>]*>/, "").replace(/<\/svg>\s*$/, "")}</g>`;
const render = (s, width) => new Resvg(s, { fitTo: { mode: "width", value: width } }).render();
const png = (file, s, w) => writeFileSync(file, render(s, w).asPng());
const label = theme => readFileSync(`brand/logos/wordmark/wordmark-${theme}.svg`, "utf8").trim();
const backdrop = (w, h, color) => `<rect width="${w}" height="${h}" fill="${color}"/>`;
const output = "app/src-tauri/icons";
const scratch = "target/brand-icons";
mkdirSync(scratch, { recursive: true });

for (const theme of ["dark", "light"]) {
  const dark = theme === "dark", mark = dark ? source : light, word = label(theme);
  const bg = dark ? "#11161c" : "#ffffff";
  const horizontal = svg(1370, 400, place(mark, 5, 8, 4) + place(word, 469, 111, 1));
  const stacked = svg(863, 658, place(mark, 239, 5, 4) + place(word, 0, 479, 1));
  for (const [layout, artwork, w, h] of [["symbol", mark, 512, 512], ["horizontal", horizontal, 1370, 400], ["stacked", stacked, 863, 658]]) {
    const prefix = `brand/logos/${layout}/${layout}-${theme}`;
    if (layout !== "symbol") writeFileSync(prefix + ".svg", artwork + "\n");
    png(prefix + "-transparent.png", artwork, w);
    const [width, height] = layout === "horizontal" ? [1800, 800] : [1200, 1200];
    const scale = layout === "symbol" ? 8 : 1;
    const size = layout === "symbol" ? 768 : w;
    const tile = place(artwork, (width - size) / 2, (height - (layout === "symbol" ? size : h)) / 2, scale);
    png(prefix + ".png", svg(width, height, backdrop(width, height, bg) + tile), width);
  }
  const tile = (size) => {
    const inset = size <= 32 ? 7 : 12;
    return svg(100, 100, `<defs><linearGradient id="tile" x2="0.5" y2="1">
      <stop stop-color="${dark ? "#26333b" : "#ffffff"}"/><stop offset="1" stop-color="${dark ? "#0a0e17" : "#e4f0f3"}"/>
    </linearGradient></defs>
    <rect x="1" y="1" width="98" height="98" rx="23" fill="url(#tile)" stroke="${dark ? "#394851" : "#dce6ee"}" stroke-width="1"/>`
    + place(mark, inset, inset, (100 - 2 * inset) / 96));
  };
  for (const n of [16, 32, 64, 128, 256, 512, 1024]) {
    png(`brand/app-icons/devidm-${theme}-${n}.png`, tile(n), n);
  }
  // Ask the Tauri CLI for platform-specific ICNS/ICO and Windows Store formats.
  const input = `brand/app-icons/devidm-${theme}-1024.png`;
  execFileSync(process.execPath, ["node_modules/@tauri-apps/cli/tauri.js", "icon", input, "-o", scratch], { stdio: "pipe" });
  copyFileSync(scratch + "/icon.ico", `brand/app-icons/devidm-${theme}.ico`);
  if (dark) {
    for (const file of readdirSync(scratch).filter(f => /\.(ico|icns|png)$/.test(f))) {
      copyFileSync(scratch + "/" + file, output + "/" + file);
    }
    copyFileSync(input, output + "/source.png");
    for (const n of [16, 32, 48, 128]) png(`extension/icons/${n}.png`, tile(n), n);
  }
}

// The NSIS header and sidebar expect uncompressed 24-bit, bottom-up BMP.
function bmp(file, art, width) {
  const { pixels, height } = render(art, width);
  const stride = (width * 3 + 3) & ~3;
  const bytes = Buffer.alloc(54 + height * stride);
  bytes.write("BM");
  for (const [at, n] of [[2, bytes.length], [10, 54], [14, 40], [18, width], [22, height], [34, height * stride]]) {
    bytes.writeUInt32LE(n, at);
  }
  bytes.writeUInt16LE(1, 26);
  bytes.writeUInt16LE(24, 28);
  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
    const i = 4 * (y * width + x);
    const dest = 54 + (height - 1 - y) * stride + x * 3;
    bytes[dest] = pixels[i + 2]; bytes[dest + 1] = pixels[i + 1]; bytes[dest + 2] = pixels[i];
  }
  writeFileSync("app/src-tauri/installer/" + file + ".bmp", bytes);
}

bmp("header", svg(150, 57, backdrop(150, 57, "#ffffff") + place(light, 92, 6, .46)), 150);
const ribbons = Array.from({ length: 10 }, (_, i) =>
  `<path d="M-20 ${158 + 7 * i} Q60 ${270 + 4 * i} 190 ${230 - 4 * i}" fill="none" stroke="#61e3bb" stroke-opacity="${.28 - i * .025}"/>`).join("");
bmp("sidebar", svg(164, 314, backdrop(164, 314, "#11161c") + ribbons + place(source, 39, 68, .9) + place(label("dark"), 30, 167, .12)), 164);
console.log("Rebuilt Devidm identity, icons and installer art");
