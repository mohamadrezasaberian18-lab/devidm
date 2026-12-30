// Loopback-only UI preview. The mock bridge lives outside frontendDist.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";

const types = { html: "text/html", css: "text/css", js: "text/javascript", svg: "image/svg+xml", woff2: "font/woff2" };

export function createPreviewServer() {
  return createServer(async (req, res) => {
    const path = req.url.split("?")[0];
    const file = path === "/" ? "index.html" : path.slice(1);
    const match = /^[-\w]+\.(js|css|html|svg|woff2)$/.exec(file);
    if (!match || !["GET", "HEAD"].includes(req.method)) return res.writeHead(404).end();
    try {
      const url = new URL(file === "preview.js" ? file : "../app/ui/" + file, import.meta.url);
      let data = await readFile(url);
      if (file === "index.html") {
        data = data.toString().replace('<script src="app.js">', '<script src="preview.js"></script>\n  <script src="app.js">');
      }
      res.writeHead(200, {
        "Content-Type": types[match[1]] + (match[1] === "woff2" ? "" : "; charset=utf-8"),
        "Cache-Control": "no-store",
        "Content-Security-Policy": "default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
      }).end(data);
    } catch {
      res.writeHead(404).end();
    }
  });
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  const server = createPreviewServer();
  server.listen(Number(process.argv[2] || 5173), "127.0.0.1", () => {
    console.log(`Devidm preview at http://127.0.0.1:${server.address().port}/`);
  });
}
