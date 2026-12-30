// Builds the sidecar programs and places them where Tauri's externalBin expects them
// (binaries/<name>-<target-triple>.exe). Tauri installs them next to Devidm.exe:
//   devidm-nmh.exe  the browser's native-messaging host
//   devidm-cli.exe  the command line and MCP server (named devidm-cli: "devidm.exe" would clash with Devidm.exe)
import { execSync } from "node:child_process";
import { mkdirSync, copyFileSync } from "node:fs";
import { join } from "node:path";
const triple = execSync("rustc -vV").toString().match(/host: (\S+)/)[1];
const profile = process.argv.includes("--debug") ? "debug" : "release";
const target = process.env.CARGO_TARGET_DIR || "target";
const ext = process.platform === "win32" ? ".exe" : "";
mkdirSync("app/src-tauri/binaries", { recursive: true });
// [cargo package, built binary name, installed name]
for (const [pkg, built, name] of [["devidm-nmh", "devidm-nmh", "devidm-nmh"], ["devidm-cli", "devidm", "devidm-cli"]]) {
  execSync(`cargo build --locked -p ${pkg} ${profile === "release" ? "--release" : ""}`, { stdio: "inherit" });
  copyFileSync(join(target, profile, `${built}${ext}`), `app/src-tauri/binaries/${name}-${triple}${ext}`);
  console.log(`${name} (${profile}) -> app/src-tauri/binaries/${name}-${triple}${ext}`);
}
