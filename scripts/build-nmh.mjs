// Builds the native-messaging host and places it where Tauri's externalBin expects it
// (binaries/devidm-nmh-<target-triple>.exe). Tauri installs it next to Devidm.exe.
import { execSync } from "node:child_process";
import { mkdirSync, copyFileSync } from "node:fs";
import { join } from "node:path";
const triple = execSync("rustc -vV").toString().match(/host: (\S+)/)[1];
const profile = process.argv.includes("--debug") ? "debug" : "release";
execSync(`cargo build -p devidm-nmh ${profile === "release" ? "--release" : ""}`, { stdio: "inherit" });
const target = process.env.CARGO_TARGET_DIR || "target";
const ext = process.platform === "win32" ? ".exe" : "";
mkdirSync("app/src-tauri/binaries", { recursive: true });
copyFileSync(join(target, profile, `devidm-nmh${ext}`), `app/src-tauri/binaries/devidm-nmh-${triple}${ext}`);
console.log(`devidm-nmh (${profile}) -> app/src-tauri/binaries/devidm-nmh-${triple}${ext}`);
