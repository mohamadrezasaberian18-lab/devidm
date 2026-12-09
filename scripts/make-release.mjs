// Builds the signed installer and the update feed for a GitHub release.
//   node scripts/make-release.mjs [notes...]
// Needs the private signing key (default: %USERPROFILE%\.devidm-keys\updater.key, or TAURI_SIGNING_PRIVATE_KEY[_PATH]).
// Output in dist/: Devidm_<ver>_x64-setup.exe, its .sig, and latest.json. Upload all three to a release tagged v<ver>;
// installed apps read https://github.com/<repo>/releases/latest/download/latest.json.
import { readFileSync, writeFileSync, copyFileSync, mkdirSync, existsSync } from "node:fs";
import { execSync } from "node:child_process";
import { homedir } from "node:os";
import { join } from "node:path";

const root = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const conf = JSON.parse(readFileSync(join(root, "app/src-tauri/tauri.conf.json"), "utf8"));
const version = process.env.RELEASE_VERSION || conf.version;
const repo = conf.plugins.updater.endpoints[0].match(/github\.com\/([^/]+\/[^/]+)\//)[1];
const key = process.env.TAURI_SIGNING_PRIVATE_KEY_PATH || join(homedir(), ".devidm-keys", "updater.key");
if (!process.env.TAURI_SIGNING_PRIVATE_KEY && !existsSync(key)) throw new Error(`signing key not found: ${key}`);

const env = { ...process.env, TAURI_SIGNING_PRIVATE_KEY: process.env.TAURI_SIGNING_PRIVATE_KEY || readFileSync(key, "utf8"), TAURI_SIGNING_PRIVATE_KEY_PASSWORD: process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? "" };
execSync("node scripts/build-nmh.mjs", { cwd: root, stdio: "inherit", env });
const override = process.env.RELEASE_VERSION ? `--config ${JSON.stringify(JSON.stringify({ version }))}` : "";
execSync(`npx tauri build ${override}`, { cwd: root, stdio: "inherit", env });

const target = process.env.CARGO_TARGET_DIR || join(root, "target");
const name = `Devidm_${version}_x64-setup.exe`;
const exe = join(target, "release/bundle/nsis", name);
const sig = readFileSync(exe + ".sig", "utf8").trim();
mkdirSync(join(root, "dist"), { recursive: true });
copyFileSync(exe, join(root, "dist", name));
copyFileSync(exe + ".sig", join(root, "dist", name + ".sig"));
const feed = {
  version,
  notes: process.argv.slice(2).join(" ") || `Devidm ${version}`,
  pub_date: new Date().toISOString(),
  platforms: { "windows-x86_64": { signature: sig, url: `https://github.com/${repo}/releases/download/v${version}/${name}` } },
};
writeFileSync(join(root, "dist/latest.json"), JSON.stringify(feed, null, 2) + "\n");
console.log(`\nRelease files in dist/: ${name}, ${name}.sig, latest.json  (tag v${version})`);
