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
- Only `ping`, `add`, `show`, `sign_in` and `forget_sign_in` are accepted. Only `add` and `show` start the app when it isn't running.
- **No TCP port is ever opened.**
- The extension forwards the page's cookies, referrer and user agent, so downloads behind a login work.
- **Share my YouTube sign-in** (extension popup, **off by default**): sends the app the browser's youtube.com cookies, and no other site's, for video downloads (see Video sign-in below).
- If the app is unreachable, the download goes back to the browser.

### Clipboard links (`app/src-tauri/src/clipboard.rs`)
Copy a link to a file and a small non-focusable card offers **Download now**, **Add to queue** or **Ignore**; for a video-site link it offers **Choose quality**, which opens the video options.
- The clipboard is read only when Windows reports a change (`GetClipboardSequenceNumber`), never on a timer. Copies flagged "exclude from monitoring" (password managers) and copies made while a Devidm window is the active window are skipped.
- Only direct links to common file types (and known video-site pages) match; ordinary web pages, GitHub blobs and prose do not. Nothing is logged or stored.
- A link is offered once per session, and never when the same address is already queued, running or paused.
- Switch off in Settings. `DEVIDM_DEBUG_CLIP=1` prints why a copy was skipped (never the text).

### Video and audio (`crates/engine/src/media.rs`, `mediatools.rs`)
Media downloads run yt-dlp (and FFmpeg for merging and conversion) as a supervised child process, as ordinary tasks: same queue, pause/resume, history, progress and events.
- **Inspect before download:** quality choices come from the formats the site actually offers (e.g. 4K60 HDR, 1080p60, 360p, audio-only MP3/M4A); an estimated size is shown where the site reports one. Playlists, subtitles, chapters, embedded metadata/thumbnail and SponsorBlock are options.
- **Tools install into `<data>/tools`,** from the yt-dlp, yt-dlp/FFmpeg-Builds and Deno GitHub releases (about 275 MB to download), and each file is verified against the publisher's SHA-256 before it is moved into place. No admin rights, nothing outside the data folder. Install or update them any time in **Settings › Video tools**; files that already match the current release are not downloaded again.
- **Deno** is the JavaScript runtime yt-dlp uses to solve YouTube's JavaScript challenges; without one, YouTube offers fewer formats. Deno publishes its Windows checksum as PowerShell `Get-FileHash` output (`Hash : <HEX>`, `Path : …\<file>`); the installer reads that format, only for the exact file name, and refuses Deno if no SHA-256 is published. Only `deno.exe` is taken from the archive. Devidm's copy is preferred over one on PATH and passed to yt-dlp as `--js-runtimes deno:<path>`. If Deno can't be installed, yt-dlp and FFmpeg are still installed and the error says so.
- **Safe invocation:** the address always follows `--`; every option is validated against a whitelist; yt-dlp's config files are ignored; cookies and the proxy address are never put on a command line.
- **Proxy:** lookups and downloads use the proxy from **Settings › Network**, like every other download; blank leaves yt-dlp on the system proxy. The address goes to yt-dlp in its environment (`http_proxy`, `https_proxy`, `all_proxy`; `no_proxy` is cleared, as Devidm's own downloads have no exceptions either), never as `--proxy`, because other programs can read a command line and the address may hold a password.
  - Accepted: `http`, `https`, `socks4`, `socks4a`, `socks5` and `socks5h`. `host:8080` means `http://host:8080`; SOCKS without a port means 1080. Anything else (another scheme, a path, spaces) is refused when Settings are saved, and error messages never repeat the address.
  - FFmpeg can use only an `http://` proxy. With any other kind, HLS and DASH are downloaded by yt-dlp itself (`--downloader native`) and FFmpeg is kept off the network (`-protocol_whitelist file,crypto,data`). The few streams only FFmpeg can fetch, mainly **live streams**, then fail with an explanation instead of connecting around the proxy.
- **Pause** kills the whole process tree; **resume** reuses a per-task partial folder (`.devidm-media-<id>`), which removing the task deletes.
- **DRM and access checks are never bypassed.** DRM-protected streams are refused with an explanation. Bot checks ("confirm you're not a bot"), age-restricted and members-only videos are explained, and the only remedy offered is the user's own sign-in (below). Private and region-locked videos are reported plainly.
- **Video sign-in** (Settings › Video sign-in, **off by default**). When a site asks the connection to sign in, Devidm can answer with the sign-in you already use, from one of these:
  - **Chrome, Edge, Brave or Opera, through the Devidm extension.** On Windows these browsers lock their cookie store and encrypt it (App-Bound Encryption), so yt-dlp can't read it the way it reads Firefox's. Instead, with **Share my YouTube sign-in** turned on in the extension, the extension sends the app the browser's youtube.com cookies (`cookies.getAll`, the normal profile only, never another site's). The extension checks every 5 minutes and sends them again when YouTube has changed them, and also each time its popup opens; it never starts the app to do so.
    - The app keeps them only while this choice is selected, as `<data>/sign-in/extension-cookies.txt`, passed as `--cookies <path>`.
    - Every cookie is checked before it is written: a cookie for any other site refuses the whole set, and a field with a tab, line break or other control character is left out, so nothing can add lines to the file.
    - Cookies without a signed-in YouTube account delete the stored copy, so signing out in the browser signs Devidm out too. Turning sharing off, or choosing something else in Settings, deletes it as well.
    - Settings shows which browser it came from and when.
  - **Firefox**, read on each lookup and download (`--cookies-from-browser firefox`).
  - A **cookies.txt file** you exported (`--cookies <path>`).
  - Only a browser name or a file's path is passed on the command line, never a cookie.
  - yt-dlp sends each site only its own cookies. Lookups and downloads started from the **MCP server never use the sign-in** (requests labelled `mcp`), so an assistant cannot make signed-in requests.
  - A cookies file that has gone missing stops the job with an explanation, because yt-dlp would otherwise skip it silently and create an empty one.

### Hugging Face models (`crates/engine/src/hf.rs`)
Add dialog → **Hugging Face model** (or paste a model page and press Download). Devidm lists the repository, offers one choice per GGUF quantisation (smallest first, shards grouped), the safetensors weights with config and tokenizer, config only, or all files, plus a per-file checklist.
- Files are ordinary tasks (queue, pause/resume, segmented download) saved to `Models\owner__name\…`; the **Models** category holds `.gguf`, `.safetensors`, `.onnx`, `.pt`…
- Large files are verified against the SHA-256 Hugging Face publishes for them. Small files have no published SHA-256 and are not verified (the sidebar shows a ✓ only on verified files).
- Files already present with the right size, or already queued, are skipped and reported.
- The optional access token (gated or private models) is sent only to huggingface.co. It is stored with the task so a paused download can resume, in the same file as browser cookies for other downloads.
- Repository names and file paths are validated; traversal paths (`..`, drive letters, backslashes) are refused.

### Command line (`devidm-cli.exe`, installed next to Devidm.exe)
`devidm-cli get <url>` downloads on its own (no app needed). Every other command controls the **running app**, so the CLI, the window and the browser share one queue and history:
`list`, `status <id>`, `add <url>…`, `video <url> [--inspect] [-q 1080p] [--audio mp3]`, `model <owner/name> [--list] [--preset Q4_K_M]`, `pause|resume <id>|--all`, `remove <id> [--delete-file]`, `wait <id>` (exit 0 completed, 1 failed), `stats`, `settings`. Add `--json` for scripts. Run `devidm-cli --help` for the full list (examples below write `devidm` for short; a source build produces `devidm.exe`).
The CLI talks to the app over the same token-protected named pipe as the browser, through a separate `ctl` command that the browser's native host never forwards, so the extension cannot reach it. Gated-model tokens come from the `HF_TOKEN` environment variable (preferred over `--token`, which is visible in the process list).

### MCP server for AI assistants (`devidm mcp`)
A local Model Context Protocol server on stdin/stdout. Register it with an MCP client, for example:
```json
{ "mcpServers": { "devidm": { "command": "C:\\Users\\<you>\\AppData\\Local\\Devidm\\devidm-cli.exe", "args": ["mcp"] } } }
```
Tools: `list_downloads`, `get_download`, `get_stats`, `add_download`, `inspect_video`, `download_video`, `inspect_model`, `download_model`, `pause_download`, `resume_download`, `remove_download`. The Devidm app must be running.
It is deliberately narrower than the CLI, because the caller is an assistant rather than you:
- **No tool deletes files, changes settings, runs commands or reads files.** `remove_download` only removes the list entry; a `delete_file` argument is ignored.
- Downloads go to your download folder or a validated sub-folder of it (`..`, drive letters, absolute paths refused).
- Addresses must be http(s) and must not point at this computer or a private network: loopback, private, link-local (cloud metadata), carrier-grade NAT, unique-local IPv6, `.local`/`.internal`/single-label names, and numeric tricks such as `2130706433` or `127.1`. Host names are resolved and every address checked. *Limit:* a name that changes its answer between this check and the download (DNS rebinding) is not caught.
- A Hugging Face token comes only from the server's own `HF_TOKEN` environment variable, never from tool arguments, so it never passes through the model.
- Everything it queues is labelled `mcp` and appears in the app like any other download. There is no per-request confirmation prompt yet.

### Security
- A credential (`Authorization`, `Cookie`) set for a download is dropped if the download is redirected to a different host, port or scheme (a test with two local servers covers it; it found and fixed a real leak where the redirected address was fetched with the original headers).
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

**Installer (0.2.0):** `dist/Devidm_0.2.0_x64-setup.exe` (NSIS, per-user, 3.45 MB, SHA-256 `0FDDD96FBC96FE9408A452A5E52CC9326FFE1B4C39B47AB47B67835CBEA74F48`). It now also installs `devidm-cli.exe` (CLI and MCP server). Smoke-tested from the release build: the app starts, the bundled CLI controls it, and the UI debug port stays closed in release builds. **The 0.2.0 installer itself was not run on a machine** (an install would replace the existing 0.1.0 and its data); the 0.1.0 installer verification below used the same NSIS configuration.

**Installer (0.1.0, previous):** `dist/Devidm_0.1.0_x64-setup.exe` (NSIS, per-user, 2.41 MB, SHA-256 `29381d46…2d5ec9`), built from the final code above. The contents were checked with 7-Zip: app, `devidm-nmh.exe`, extension, uninstaller. It was installed silently (`/S`) on this machine: it creates the per-user install in `%LOCALAPPDATA%\Devidm`, a Start-menu shortcut and an uninstall entry, and the app launched and rendered correctly in its native window. **It is not code-signed**, so Windows SmartScreen will warn on first run.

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

### Added in this round (2026-12-09), and how each was verified
| Feature | Verified how |
|---|---|
| Clipboard prompt (file links) | Unit tests for detection; real app: copied a link, clicked **Download now** with a real mouse click, 8 MB file downloaded, SHA-256 identical; **Add to queue** created a paused task; repeat copy showed no prompt |
| Duplicate prevention | Unit test; real app skipped an already-downloading link. The browser-extension path compiles but was **not** exercised in a real browser |
| Tool installer | Real run: yt-dlp (23 MB) and FFmpeg (206 MB) downloaded, checksum-verified, installed; hostile-archive unit test |
| Video from a real site | archive.org's CC-BY *Big Buck Bunny*: inspect, 360p download (61.9 MB), FFprobe confirmed video+audio and a 596 s duration |
| Merge, MP3, pause/resume, cleanup | Real yt-dlp + FFmpeg on a locally served HLS stream with separate video and audio (**synthetic test pattern, not a real site**) |
| Video UI | Real app driven through WebView2's debug port (debug builds only): options, quality list, download, completion, error display |
| Hugging Face (engine) | Real huggingface.co: `ggml-org/tiny-llamas` Q4_0 (19 MB, checksum verified, GGUF magic checked) and `hf-internal-testing/tiny-random-gpt2` (7 files incl. nested paths, safetensors checksum verified, second run skipped everything); missing repo and traversal path refused |
| Hugging Face (UI) | Real app: pasted a model page, pressed Download, chooser opened, picked Q4_0, downloaded, appeared under **Models** with the SHA-256 badge |
| Token not leaked on redirect | Integration test with two local servers (hub and "CDN"): the hub gets the token, the CDN never does |
| CLI against the real app | `devidm.exe` with the app running (isolated data folder): add, duplicate detection, list, status, `wait` exit codes, stats, model list and download; real mid-download **pause** (bytes frozen at 4,653,056 while paused), **resume** from 28% not 0, final file SHA-256 identical to the source; `remove` kept the file; "app not running" reported plainly |
| MCP over the real process | JSON-RPC to `devidm.exe mcp` → running app: handshake, tool list, listing, a real public HTTPS download into a sub-folder, Hugging Face preset download; loopback, cloud-metadata address, 6 folder-escape attempts and 3 file-name tricks all refused; no delete/settings/exec tool exists |
| YouTube | **Not verified.** From the test connection YouTube answered "sign in to confirm you're not a bot"; Devidm reports this and does not work around it |
| Deno with the video tools (2026-12-12) | Real latest Deno release (2.9.9) installed with the engine's own code (`deno_release_is_verified_and_installed`): checksum parsed from Deno's published file and matched, `deno.exe` (101,419,296 bytes) unpacked, a second run downloaded nothing. yt-dlp 2026.12.06 reported `JS runtimes: deno-2.9.9` when given Deno as Devidm passes it (Linux build of the same release), `none` without it. yt-dlp splits `--js-runtimes` at the first colon only, so a Windows path (`deno:C:\…`) is passed intact. Settings card checked in the UI with a stubbed backend. **Not verified:** the full installer run on Windows, and YouTube itself (not reachable from the test machine). |
| Video sign-in (2026-12-12) | Real yt-dlp 2026.12.06 against a local server that records `Cookie` headers (`sign_in_reaches_only_its_own_site`): a user's download sent the site its own cookie on every request and never another site's; the same download queued as `mcp` sent none; lookups behave the same; a deleted cookies file failed with an explanation and was not re-created. A Firefox profile was read with `--cookies-from-browser firefox` and only the matching cookie was sent. The real yt-dlp errors for "no Firefox profile" and "not a Netscape cookies file" are matched by the error messages. Settings card and the dialog's **Set up video sign-in** button checked in the UI with a stubbed backend. **Not verified:** a signed-in download from YouTube itself (not reachable from the test machine), and Firefox on Windows. |
| Video sign-in through the extension (2026-12-12) | **Extension:** the real extension in Chromium 1243 (Playwright) against a stand-in native host that records each message. Nothing was sent until the switch was turned on. It then sent the three youtube.com cookies and not the google.com or example.com ones, with HttpOnly, host-only and session cookies mapped correctly, and set its 5-minute refresh. Unchanged cookies were not sent again; a changed one was sent at the next check. Opening the popup sent a fresh copy. The app refusing it and the app not running were both explained in the popup, and after a refusal the background check waited before trying again. Turning it off sent `forget_sign_in` and removed the refresh; a deletion owed while the app was closed was sent once the app answered. **Engine:** with real yt-dlp 2026.12.06 (`extension_sign_in_is_read_by_yt_dlp`), the choice made before anything was shared failed with an explanation without running yt-dlp. A shared set (HttpOnly, host-only and session cookies) was read in full: yt-dlp wrote all five back on exit, and the local site it downloaded from received none. yt-dlp's own cookie jar sends them to `https://www.youtube.com` and its subdomains (the host-only one only to `www`), sends only the non-secure one over `http://`, and sends nothing to `google.com` or `youtube.com.evil.net`. **Settings card** checked with a stubbed backend: the choice, "nothing shared yet", the live update when the extension shares, and the status after a restart. **Not verified:** a signed-in download from YouTube itself (not reachable from the test machine), the app's `sign_in` handler over the real Windows pipe (it compiles for Windows; the engine calls it makes are tested), and the extension in Edge, Brave or Opera. |
| Proxy for video downloads (2026-12-12) | Real yt-dlp 2026.12.06 and FFmpeg through two local proxies that each want a user name and password, and a local site that records the port of every connection it receives (`proxy_carries_every_video_connection`). **HTTP proxy:** a lookup, an HLS download, and FFmpeg recording a live stream all went through it; every connection the site received came from the proxy. The container's own `no_proxy` lists 127.0.0.1, so this also shows Devidm's proxy overriding it. **SOCKS5 proxy:** the HLS download went through it (yt-dlp's own downloader); the live stream failed with the FFmpeg explanation, and FFmpeg fetched nothing. A wrong password and a proxy that isn't running gave their messages, and nothing reached the site. While yt-dlp and FFmpeg were both running, neither command line held the password or the proxy address (checked in `/proc`). **Not verified:** an `https://` proxy (no TLS proxy in the test), and YouTube itself. |

Run the real-network tests with `DEVIDM_MEDIA_TEST_DIR=<scratch folder> cargo test -p devidm-engine --test media_real -- --ignored --test-threads=1`.
`DEVIDM_DATA_DIR` moves the app's data folder (used for isolated tests). `DEVIDM_DEBUG_PORT` (debug builds only) opens the UI debug port.

## Not done yet (honest list)
- **Torrent/magnet:** not implemented. Plan: librqbit (Rust) as a separate job type.
- **Media:** from Chrome, Edge, Brave and Opera only the YouTube sign-in can be used (through the extension; other sites need Firefox or a cookies.txt file); live streams can't be recorded through a SOCKS or `https://` proxy (FFmpeg needs `http://`); Settings › Network's **IPv4 only** is not passed to yt-dlp yet; no automatic detection of media on pages from the browser extension; the quality picker is only in the Add dialog. DRM-protected streams are out of scope by design.
- **Protocols:** HTTP/1.1 only for downloads (chosen for real parallel TCP connections). No HTTP/3, FTP/SFTP or mirror lists.
- **Persistence:** JSON files, not SQLite. Fine for thousands of entries; SQLite plus history search and tags is the next step.
- **Not built:** compact floating window, file/protocol associations, clipboard watcher, per-site folders and naming rules, auto-updater, AI features.
- **Store releases:** extensions are not published to any store, and the installer is unsigned (no certificate available).
- **Unverified UI paths:** the native window was checked after install, but the UI was mostly reviewed in a browser preview with sample data. Tray, notifications, taskbar progress and the scheduler compile and are wired up but were not exercised by hand. The linker reports "multiple non-default manifests" under MinGW; the app runs, but native dialogs should be checked, or build with the MSVC toolchain.
- **Not cross-platform yet:** macOS/Linux builds need the Unix-socket IPC (stubbed in `ipc.rs`), and stopping a video download there stops yt-dlp but not the FFmpeg it started (`kill_tree` in `media.rs` is Windows-only).

## Identity and motion

The logo, icons and installer art come from the identity package in `brand/` (`scripts/gen-brand.mjs` turns it into `app/ui/brand.js`; the Tauri and extension icons were regenerated from it). The logo is inline SVG in `currentColor`, so it follows the dark/light theme.

- **Start-up animation:** the D slides in, the arrow drops into the tray, the wordmark wipes in (about 1.7 s). Click to skip; switch it off in Settings.
- **Loaders:** the same arrow-into-tray motion is used in lookup/install buttons, the title bar (while downloads run) and the clipboard prompt.
- **Reduced motion:** Settings › Animations (Follow Windows / Always animate / Reduce). Verified: with Windows "Animation effects" off, the app does not animate; loaders fall back to a soft fade.
- Verified in the real window by frame capture (splash, title-bar busy state, empty state, settings, light theme). **Not verified:** the clipboard prompt's animated logo and the installer's new header/sidebar art (the 0.2.0 installer was built but not run).

## Updates

Settings › Updates checks GitHub Releases (`releases/latest/download/latest.json`) on start (switchable) and on demand. It never installs without a click; before installing it pauses running downloads, which resume afterwards. Update packages are signed (minisign, Tauri updater); the public key is compiled into the app, and a package whose signature does not verify is refused before anything runs.

**Publishing a release** (maintainer): bump the version in `tauri.conf.json`, `Cargo.toml` and `package.json`, run `node scripts/make-release.mjs "release notes"`, then create a GitHub release tagged `v<version>` and upload the three files in `dist/` (installer, `.sig`, `latest.json`). The private key is `%USERPROFILE%\.devidm-keys\updater.key` (not in the repo, no password): **back it up**. If it is lost, installed apps can never accept another update and users must reinstall manually.

Verified with a local feed and a signed test build 0.2.1: the 0.2.0 app detects the update, downloads it and the signature verifies; a package with one byte altered is rejected (`The signature verification failed`); a feed with the same version reports up to date; the Settings UI shows the result. **Not verified:** actually running the downloaded installer to replace the app, and a real GitHub-hosted feed (no release is published yet). Versions before 0.2.0 have no updater, so 0.2.0 must be installed manually once.
