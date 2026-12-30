# Devidm

Devidm is a Windows download manager with a Rust engine, a Tauri desktop window, a command-line client and a Chromium/Firefox extension. The source tree is based on v0.2.0.

## Try the interface

Run `npm run preview` from the repository root with Node 20 or newer. Open [the sample queue](http://127.0.0.1:5173/) or [an empty queue](http://127.0.0.1:5173/?empty). You can also use `node scripts/preview.mjs 8080` to choose another port.

The preview runs on loopback. Its queue, speed graph and settings use simulated data in the page and reset on refresh. Links entered there never start transfers. The mock bridge lives outside the desktop frontend. Use the Windows app for real downloads.

## Work with downloads

- Drop web links anywhere in the window, press **Ctrl+V**, or choose **New download**. The app always shows a review before adding pasted or dropped links. Dropping on a group heading targets that group.
- **Import list** accepts plain text, CSV, Windows internet shortcuts (`.url`) and XML web bookmarks (`.webloc`) up to 1 MiB each. Use one URL per line in text files. Quote CSV cells containing commas.
- Review skips repeated HTTP(S) addresses and links already running, queued or paused. Fragments are ignored for matching. Query strings are preserved. Lists over 50 entries have search and paging.
- Several links default to a new named group. Choose an existing group or **No group** to change this. **Add paused** keeps files waiting until you resume. Group labels leave file paths unchanged.
- Click a group name to collapse or expand it. Groups over 40 files start collapsed. The group bar tracks progress per file until every file size is known, then uses bytes. Use the group menu to rename, retry failed items, copy links or ungroup.
- Check rows or use **Shift+click** to select a range. **Ctrl+A** selects all files in the current view, including collapsed members. Group actions on a filtered subset affect only the selected items. Bulk removal discards partial data and keeps finished files.
- Select a file to see ranges, transfer limits, checksums and diagnostic information. **Ctrl+K** searches by name, group, website or URL. Use **Ctrl+N** for a new download, **Ctrl+Enter** to submit, and **Esc** to close a dialog or clear selection.
- Hover over the speed chart or focus it and press the arrow keys to inspect samples. Active ETA estimates the time left for running files. Settings control the number of active files, the connection ceiling per file, speed limits, daily scheduling, theme and motion.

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

### Download engine

The desktop app uses the system WebView2 runtime. The Rust client uses Windows SChannel for TLS, HTTP/1.1 connections for byte ranges, and identity encoding so offsets refer to the bytes on disk.

1. For a fresh download the engine requests up to the first MiB. A single-connection download requests the entire range. The first response supplies metadata and file data, including when a server ignores Range. Resumes use a one-byte probe to validate saved segments.
2. Each worker writes at exact offsets through a reusable 512 KiB buffer. On Windows the engine marks the partial file sparse. Exclusive creation resolves simultaneous filename collisions. Final publication keeps existing files intact.
3. Transfers start with up to four workers. A controller samples aggregate speed every 300 ms and lets new connections warm up before judging a change. It can double the count on near-linear gains, add half on smaller gains, or stop growing after consecutive misses. It checks again after about ten seconds. The desktop ceiling defaults to 16 connections, with a maximum of 32.
4. Idle workers can take part of a long active range. When a server responds with 429 or 503, a worker can release its range to another worker. The last worker retries with backoff or reports the error. Global and per-file bandwidth limits use shared, cancellable token buckets.
5. The engine saves segment offsets to `.devidm-meta` after syncing data. It checks the partial file length, coverage, ETag and Last-Modified before resume. A server without range support restarts interrupted files from zero. The final length and any expected SHA-256 must match before a file is marked complete.

The queue manager validates an entire batch before allocating IDs, limits simultaneous downloads, and stores group membership with each task in `tasks.json`. A serialized writer combines pending saves and writes the file atomically. Active tasks emit progress twice a second. Pausing, removing, or failing work suppresses the successful-completion system action for that run.

### Browser path
Extension → `runtime.sendNativeMessage("com.devidm.host")` → `devidm-nmh.exe` → per-user named pipe `\\.\pipe\devidm-<user>` → app.

- The pipe rejects remote clients and is created with `first_pipe_instance`, so no other process can claim the name.
- Every request must carry a random 256-bit token from `%APPDATA%\app.devidm.desktop\ipc.token`, compared in constant time.
- The browser helper accepts only `ping`, `add`, `review` and `show`. The app uses a local named pipe for browser and CLI traffic.
- Select text with web addresses on a page and choose **Review selected links in Devidm**, or paste or drop links in the extension popup. The manual review path forwards only URLs and opens the desktop dialog.
- For a captured single download the extension can forward cookies, referrer and user agent. The app keeps request headers for unfinished downloads in its local history. It clears them after completion and when a replacement URL changes origin.
- Browser capture pauses the original transfer until Devidm accepts it. If the handoff fails, the extension resumes that transfer and keeps future downloads in the browser until you reconnect. Opening the extension popup checks the connection again.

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
- **Video sign-in** (Settings › Video sign-in, **off by default**). When a site asks the connection to sign in, Devidm can answer with the sign-in you already use: read from **Firefox** on each lookup and download (`--cookies-from-browser firefox`), or from a **cookies.txt file** you exported (`--cookies <path>`). Only the browser name or the file's path is passed, never a cookie.
  - Chrome, Edge and Brave are not offered: on Windows they lock their cookie store and encrypt it (App-Bound Encryption) so no other program can read it. Their users can export a cookies.txt file.
  - yt-dlp sends each site only its own cookies. Lookups and downloads started from the **MCP server never use the sign-in** (requests labelled `mcp`), so an assistant cannot make signed-in requests.
  - A cookies file that has gone missing stops the job with an explanation, because yt-dlp would otherwise skip it silently and create an empty one.

### Hugging Face models (`crates/engine/src/hf.rs`)
Add dialog → **Hugging Face model** (or paste a model page and press Download). Devidm lists the repository, offers one choice per GGUF quantisation (smallest first, shards grouped), the safetensors weights with config and tokenizer, config only, or all files, plus a per-file checklist.
- Files are ordinary tasks (queue, pause/resume, segmented download) saved to `Models\owner__name\…`; the **Models** category holds `.gguf`, `.safetensors`, `.onnx`, `.pt`…
- Large files are verified against the SHA-256 Hugging Face publishes for them. Small files have no published SHA-256 and are not verified (the sidebar shows a ✓ only on verified files).
- Files already present with the right size, or already queued, are skipped and reported.
- The optional access token (gated or private models) is sent only to huggingface.co. It is stored with the task so a paused download can resume, in the same file as browser cookies for other downloads.
- Repository names and file paths are validated; traversal paths (`..`, drive letters, backslashes) are refused.

### Command line (`devidm-cli.exe` beside the desktop executable)
`devidm-cli get <url>` downloads on its own (no app needed). Every other command controls the **running app**, so the CLI, the window and the browser share one queue and history:
`list`, `status <id>`, `add <url>…`, `video <url> [--inspect] [-q 1080p] [--audio mp3]`, `model <owner/name> [--list] [--preset Q4_K_M]`, `pause|resume <id>|--all`, `remove <id> [--delete-file]`, `wait <id>` (exit 0 completed, 1 failed), `stats`, `settings`. Add `--json` for scripts. Run `devidm-cli --help` for the full list (examples below write `devidm` for short; a source build produces `devidm.exe`).
The CLI talks to the app over the same token-protected named pipe as the browser, through a separate `ctl` command that the browser's native host never forwards, so the extension cannot reach it. Gated-model tokens come from the `HF_TOKEN` environment variable (preferred over `--token`, which is visible in the process list).

The CLI submits multiple URLs in one batch. Use `--group NAME` to create a named group, or `--group-id N` to add to an existing one. The list output includes group IDs. Replace the sample URLs and ID below with your own.

```powershell
devidm-cli add https://example.org/a.zip https://example.org/b.zip --group "Reference files" --paused
devidm-cli list --group-id 1
devidm-cli add https://example.org/c.zip --group-id 1 --paused
devidm-cli resume --group-id 1
devidm-cli pause --group-id 1
```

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

## Current verification

On Windows x64, 88 Rust tests and 12 browser interface tests passed. Five optional network and media tests were skipped. A separate WebView2 test used the real desktop app, native messaging host and CLI to drop URLs, pause and restart the app, resume a group and verify the downloaded files. The interface tests simulate extension APIs for Chromium and Firefox. A separate Chromium test loaded the unpacked extension, dropped links into the popup and exercised capture with a local server. It simulated the native replies, verified a byte-exact fallback with one HTTP request and checked that a successful handoff cleared the browser copy.

The unsigned local build was tested from both the extracted NSIS package and the extracted ZIP with a fresh data folder. Each copy downloaded four files as a group, matched their SHA-256 values, persisted its queue and exited cleanly. The WebView2 debug port stayed closed. These checks left the Windows installation and browser registration unchanged.

### Download timings on 2026-12-30

The table shows median elapsed time over five runs per Windows release binary against the same loopback HTTP server. The test alternated binary order and allowed up to 16 connections unless indicated. Times include process startup and final disk sync. All 50 files passed an independent SHA-256 check outside the timed interval.

| Local test | Baseline `c33ce88` | Updated CLI |
|---|---:|---:|
| 192 KiB, 100 ms response delay | 245 ms | 138 ms |
| 2 MiB, no byte ranges, 100 ms response delay | 242 ms | 134 ms |
| 8 MiB, one connection, 100 ms response delay | 250 ms | 140 ms |
| 40 MiB, 640 KiB/s per connection | 5,833 ms | 5,141 ms |
| 256 MiB, unrestricted | 196 ms | 183 ms |

Reusing the first response saved a request in the first three cases. The capped test exercises how quickly workers adapt to the server. Internet transfers still depend on the host, network and local disk. To repeat the comparison, run `node scripts/benchmark.mjs path/to/baseline.exe path/to/devidm-cli.exe`. Supplying one binary also works.

## Historical results from 2026-12-07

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

## Building and testing on Windows

Use stable Rust with a Windows linker, Node 20 or newer, npm and WebView2. Keep the Cargo target path short on Windows. The desktop app needs its two native helpers in `app/src-tauri/binaries`. The development and local build scripts compile those automatically.

```powershell
npm ci
npm run preview                 # browser UI with an in-memory sample queue
npm run dev                     # native desktop development build
npm run icon                    # regenerate logo assets and installer artwork
npm run build:local             # unsigned NSIS build without updater artifacts
```

The installer goes into `target/release/bundle/nsis/`. The local override leaves the signed release settings in `tauri.conf.json` unchanged. The GNU linker may warn about multiple manifests if MinGW injects `default-manifest.o` alongside Tauri’s manifest. Use an MSVC toolchain or a GNU toolchain without the extra default manifest when packaging.

```powershell
npx playwright install chromium
npm run test:ui
npm run test:extension
node scripts/build-nmh.mjs --debug
cargo test --locked --workspace
cargo build --locked -p devidm-app
npm run test:desktop
```

The extension test uses a fresh Chrome for Testing profile under `target`. It leaves browser registration unchanged. To test a packaged copy, run `npm run test:extension -- path/to/extension`.

Close any running Devidm window and tray instance before starting the desktop test. The test uses an isolated data directory under `target`, its own WebView2 profile, and a loopback file server. It exercises URL drops, the browser helper’s native message framing, the queue, grouping, pause, restart, resume, SHA-256 integrity, CLI control and removal. Set `DEVIDM_SCREENSHOTS=1` to retain screen captures. The WebView2 debugging port is available only in debug builds. Optional network and media tests remain ignored by default.

To set up the extension, open Devidm → **Browser** → *Connect browsers* (writes per-user HKCU native-messaging keys). Then load `extension/` unpacked (Chromium) or as a temporary add-on (Firefox). The extension ID is fixed by the key in `manifest.json`: `jblbceieencnjmgcgmjgffhkckdfhdhb`.

### Earlier verification from 2026-12-09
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
| Proxy for video downloads (2026-12-12) | Real yt-dlp 2026.12.06 and FFmpeg through two local proxies that each want a user name and password, and a local site that records the port of every connection it receives (`proxy_carries_every_video_connection`). **HTTP proxy:** a lookup, an HLS download, and FFmpeg recording a live stream all went through it; every connection the site received came from the proxy. The container's own `no_proxy` lists 127.0.0.1, so this also shows Devidm's proxy overriding it. **SOCKS5 proxy:** the HLS download went through it (yt-dlp's own downloader); the live stream failed with the FFmpeg explanation, and FFmpeg fetched nothing. A wrong password and a proxy that isn't running gave their messages, and nothing reached the site. While yt-dlp and FFmpeg were both running, neither command line held the password or the proxy address (checked in `/proc`). **Not verified:** an `https://` proxy (no TLS proxy in the test), and YouTube itself. |

Run the real-network tests with `DEVIDM_MEDIA_TEST_DIR=<scratch folder> cargo test -p devidm-engine --test media_real -- --ignored --test-threads=1`.
`DEVIDM_DATA_DIR` moves the app's data folder (used for isolated tests). `DEVIDM_DEBUG_PORT` (debug builds only) opens the UI debug port.

## Current limits

- The app targets Windows. Other operating systems need a local IPC implementation.
- Direct file transfers support HTTP(S). Torrent, magnet, FTP/SFTP and mirrors are outside the current engine.
- Media extraction uses the optional local tools. Authenticated media and DRM-protected streams are unsupported.
- The extension is loaded from its folder. It has no store listing. Local packages have no Windows code signature.
- The browser preview simulates file transfers. Native file opening, browser registration, system power actions and update installation need the desktop app.

## Identity and motion

The master symbol is [the folded download arrow and open D](brand/logos/symbol/symbol-dark.svg). The app, clipboard prompt, extension, Windows icons and installer share this artwork. The original outlined Devidm lettering remains in the startup screen and brand exports. The UI bundles Inter Variable for Latin text with system fallback fonts.

The startup animation lasts about 750 ms before fading out. Click to skip or change startup and animation settings under **Settings**. Reduced motion keeps a soft fade on busy indicators. See [the brand notes](brand/README.txt) for regeneration and licensing.

## Updates

Settings › Updates checks GitHub Releases (`releases/latest/download/latest.json`) on start (switchable) and on demand. It never installs without a click; before installing it pauses running downloads, which resume afterwards. Update packages are signed (minisign, Tauri updater); the public key is compiled into the app, and a package whose signature does not verify is refused before anything runs.

**Publishing a release** (maintainer): bump the version in `tauri.conf.json`, `Cargo.toml` and `package.json`, run `node scripts/make-release.mjs "release notes"`, then create a GitHub release tagged `v<version>` and upload the three files in `dist/` (installer, `.sig`, `latest.json`). The private key is `%USERPROFILE%\.devidm-keys\updater.key` (not in the repo, no password): **back it up**. If it is lost, installed apps can never accept another update and users must reinstall manually.

Verified with a local feed and a signed test build 0.2.1: the 0.2.0 app detects the update, downloads it and the signature verifies; a package with one byte altered is rejected (`The signature verification failed`); a feed with the same version reports up to date; the Settings UI shows the result. **Not verified:** actually running the downloaded installer to replace the app, and a real GitHub-hosted feed (no release is published yet). Versions before 0.2.0 have no updater, so 0.2.0 must be installed manually once.
