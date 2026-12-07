// Generates the public key embedded in extension/manifest.json so the unpacked extension
// has the same ID on every machine (the native host's allowed_origins depends on it).
// The private key is NOT written anywhere; it is only needed to sign a .crx, which the
// Chrome Web Store does for you.
import { generateKeyPairSync, createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

const { publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const der = publicKey.export({ type: "spki", format: "der" });
const id = [...createHash("sha256").update(der).digest().subarray(0, 16)]
  .flatMap((b) => [b >> 4, b & 15])
  .map((n) => String.fromCharCode(97 + n))
  .join("");

const mPath = "extension/manifest.json";
const manifest = JSON.parse(readFileSync(mPath, "utf8"));
manifest.key = der.toString("base64");
writeFileSync(mPath, JSON.stringify(manifest, null, 2) + "\n");
writeFileSync("extension/EXTENSION_ID", id + "\n");
console.log("extension id:", id);
