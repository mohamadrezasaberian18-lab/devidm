# Devidm

A segmented, resumable internet download manager for Windows: Rust engine, Tauri v2 desktop app, Chromium/Firefox extension.

Status: **v0.1.0, a working foundation.** This README is the engineering report. It separates what was built and verified from what remains.

## Architecture

```
crates/engine   devidm-engine   download engine (library): probe, segmented job, queue manager
crates/cli      devidm          command-line downloader / benchmark tool
crates/nmh      devidm-nmh      browser native-messaging host (stdio ⇄ named pipe)
app/src-tauri   devidm-app      desktop shell: commands, tray, notifications, IPC server, scheduler
app/ui                          UI: plain HTML/CSS/JS, no build step, strict CSP
extension/                      MV3 extension (Chrome, Edge, Brave, Firefox 121+)
scripts/                        icon generator, extension key, native-host build, test servers
```

**Why this stack:** Rust gives predictable memory use and safe concurrency for the engine. Tauri uses the system WebView2 instead of bundling Chromium, so the whole installer is **2.4 MB**. HTTP comes from reqwest/hyper with TLS through Windows SChannel (the OS certificate store; no OpenSSL). Downloads deliberately use **HTTP/1.1**: over HTTP/2 every range request would be multiplexed onto one TCP connection, sharing a single congestion window and any per-connection server cap, so extra connections could not add speed. Compression is deliberately disabled so byte offsets always refer to the file on disk.

**aria2 was considered and not used.** Running it as a sidecar would mean a JSON-RPC port on localhost, a second process to supervise, and less control over checkpoints and verification. A purpose-built engine was small enough to own outright.

### Download engine (`crates/engine/src/job.rs`)
1. **Probe:** `GET` with `Range: bytes=0-0` detects size, range support, ETag/Last-Modified, the `Content-Disposition` filename and the HTTP version. Retried with backoff.
2. **Plan:** the file is split into as many segments as the starting connections (≥ 1 MiB each). The part file is created **sparse** (`FSCTL_SET_SPARSE`) and pre-sized, so writes far into a multi-GB file don't stall on NTFS zero-fill, and a full disk is reported immediately.
3. **Workers:** each connection streams a byte range and writes at exact offsets (`seek_write`) through 512 KiB buffers on blocking threads. An idle worker **splits the largest remaining segment** (work stealing), so fast connections take work from slow ones.
4. **Throughput-driven connections:** a download starts with 4 connections. Every 0.5 s a controller measures total speed. After each step it skips one sample while the new connections handshake, then compares the next sample with the speed before the step:
   - near-linear gain: **double** the connections;
   - smaller gain (at least 10%): add 50%;
   - no gain twice in a row: the line or the server is saturated, so **stop adding**, and re-probe every 10 s in case conditions change.

   The setting is a ceiling (default **16**, maximum 32), not a fixed count. A server that caps speed per connection gets as many connections as it takes to fill your line. A line that one connection already fills is not flooded with useless requests. On HTTP 429/503 a connection **retires and releases its segment**, growth stops for good, and no more splits are made. The last connection never retires; it backs off for at most 8 s. The peak count is shown in the details panel.
5. **Retries:** exponential backoff per connection for network, 5xx, timeout and stall errors (30 s with no data). The retry counter resets whenever bytes arrive.
6. **Checkpoints:** every 2 s: snapshot segments → `fsync` data → atomically replace `<file>.devidm-meta`. A checkpoint never claims bytes that could still be sitting in the OS cache.
7. **Resume:** reuses the checkpoint only if size, ETag and Last-Modified still match. Otherwise it restarts from zero (never mixing old and new bytes) and records a notice. Servers without range support restart from zero on any interruption.
8. **Finish:** the size must match exactly. An optional SHA-256 must match, or the file is **not** marked complete. Then `fsync`, and rename `.devidm-part` → final name. Existing files are never overwritten: the new file gets a `name (1).ext` suffix.

The **manager** (`manager.rs`) handles the queue and concurrency limit, global and per-download speed limits (token bucket), pause/resume, refreshing an expired link, crash recovery (`tasks.json`, written atomically) and speed sampling (EMA, 2 Hz events).

### Browser path
Extension → `runtime.sendNativeMessage("com.devidm.host")` → `devidm-nmh.exe` → per-user named pipe `\\.\pipe\devidm-<user>` → app.

- The pipe rejects remote clients and is created with `first_pipe_instance`, so no other process can claim the name.
- Every request must carry a random 256-bit token from `%APPDATA%\app.devidm.desktop\ipc.token`, compared in constant time.
- Only `ping`, `add` and `show` are accepted.
- **No TCP port is ever opened.**
- The extension forwards the page's cookies, referrer and user agent, so downloads behind a login work.
- If the app is unreachable, the download goes back to the browser.

### Security
- Untrusted filenames are sanitized: separators, `..`, control and bidi-override characters, Windows reserved names (`CON`, `NUL`…), trailing dots, and length.
- The UI escapes every server-supplied string and runs under a strict CSP with no inline script.
- Downloaded files are never executed automatically. Opening an executable requires a warning dialog, enforced again in the backend.
- Completed files are deleted only after an explicit "Delete file" choice.
- No telemetry.

## Verified results (on this machine, 2026-12-07)

**Automated tests: 31 passing** (`cargo test --workspace --exclude devidm-app`)
- 13 unit tests: filename sanitizing and traversal, Content-Disposition/RFC 6266 parsing, Content-Range, segment planning, categories, and the connection controller (climbs to the cap when each connection is capped, stops after one step on a saturated line, stops near line capacity, re-probes later).
- 15 integration tests against a fault-injecting HTTP server: byte-exact 12 MB segmented download; checksum verified and checksum mismatch rejected; recovery from dropped connections; server without range support plus an interruption; unknown length; empty file; pause and resume from checkpoint; server file changed mid-download; expired link (403); filename conflict never overwrites; rate limit honoured; splitting when resuming with more connections; adapting to a server that allows 2 connections and returns 429 to the rest; climbing to ≥ 12 connections when each connection is capped; staying at ≤ 6 connections while still filling a shared 3 MiB/s "line".
- 3 native-host tests: message framing, size limit, command allow-list.

**Desktop app, end to end:**
- Browser path through the real `devidm-nmh.exe` and pipe: ping succeeds, an unknown command is rejected, an add creates a download, a forged token gets `unauthorized`.
- **Crash recovery:** the app was hard-killed (`taskkill /F`) at 44% of a 40 MB download and relaunched. It resumed into the same file and finished, SHA-256 identical to the source.

**Speed: where the limit is.** A download is capped by the slowest of three things: the engine, the server, and your line. Each was measured separately (release build, 2026-12-07):

| What was measured | Result |
|---|---|
| **Engine ceiling:** 1 GB from an unthrottled local server | **0.8–1.3 s ≈ 6–10 Gbit/s** (c1: 374 MB/s, c4: 1.2 GB/s), SHA-256 identical. Far above any home connection, so the engine is not the limit. |
| **This machine's line:** 4 Hetzner servers in parallel, or 1 curl connection | ≈ **6.5–7 MB/s (≈ 52–55 Mbit/s)**. One connection already fills it. |
| **Real internet,** 100 MB, alternating curl ↔ Devidm (max 32) | curl 18.3 s / 25.6 s; Devidm **19.2 s / 17.8 s**. The controller saw no gain and **stayed at 4 connections**; same SHA-256 as curl. |
| **Server capping each connection** at 640 KiB/s, 40 MB | 1 conn **66.6 s** · max 8: 9.6 s · max 16: **6.0 s (11×)**, peaked at 16. Old fixed-timer ramp: 6.5 s. |

So Devidm runs at the line's full speed. Extra connections only help when the *server* limits each connection (common on file hosts and CDNs). There they are added automatically until the line is full. **No download manager can exceed the line's capacity, and the numbers above don't claim to.** Throughput on this line varied between runs (curl alone: 15–36 s for the same file).

**Installer:** `dist/Devidm_0.1.0_x64-setup.exe` (NSIS, per-user, 2.41 MB, SHA-256 `29381d46…2d5ec9`), built from the final code above. The contents were checked with 7-Zip: app, `devidm-nmh.exe`, extension, uninstaller. It was installed silently (`/S`) on this machine: it creates the per-user install in `%LOCALAPPDATA%\Devidm`, a Start-menu shortcut and an uninstall entry, and the app launched and rendered correctly in its native window. **It is not code-signed**, so Windows SmartScreen will warn on first run.

## Building

Requirements: Rust (the GNU toolchain is used here), Node 20+, and WebView2 (built into Windows 11).
On paths longer than about 200 characters, set `CARGO_TARGET_DIR` to a short folder to stay under Windows' path limit.

```powershell
npm install
node scripts/build-nmh.mjs          # builds the native host into app/src-tauri/binaries
npx tauri build                     # → target/release/bundle/nsis/Devidm_<ver>_x64-setup.exe
cargo test --workspace --exclude devidm-app
cargo run --release -p devidm-cli -- get <url> -c 16 --hash   # -c is the ceiling; the engine adds connections only while they help
```

Browser setup: open Devidm → **Browser** → *Connect browsers* (writes per-user HKCU native-messaging keys). Then load `extension/` unpacked (Chromium) or as a temporary add-on (Firefox). The extension ID is fixed by the key in `manifest.json`: `jblbceieencnjmgcgmjgffhkckdfhdhb`.

## Not done yet (honest list)
- **Torrent/magnet:** not implemented. Plan: librqbit (Rust) as a separate job type.
- **Media:** only direct `<video>`/`<audio>` sources via the context menu. No HLS/DASH, quality picker, subtitles or merging yet (would need ffmpeg). DRM-protected streams are out of scope by design.
- **Protocols:** HTTP/1.1 only for downloads (chosen for real parallel TCP connections). No HTTP/3, FTP/SFTP or mirror lists.
- **Persistence:** JSON files, not SQLite. Fine for thousands of entries; SQLite plus history search and tags is the next step.
- **Not built:** compact floating window, file/protocol associations, clipboard watcher, per-site folders and naming rules, auto-updater, AI features.
- **Store releases:** extensions are not published to any store, and the installer is unsigned (no certificate available).
- **Unverified UI paths:** the native window was checked after install, but the UI was mostly reviewed in a browser preview with sample data. Tray, notifications, taskbar progress and the scheduler compile and are wired up but were not exercised by hand. The linker reports "multiple non-default manifests" under MinGW; the app runs, but native dialogs should be checked, or build with the MSVC toolchain.
- **Not cross-platform yet:** macOS/Linux builds need the Unix-socket IPC (stubbed in `ipc.rs`).
