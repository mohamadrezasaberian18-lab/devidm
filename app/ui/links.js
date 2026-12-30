"use strict";

// Conservative extraction for pasted text, browser drag formats and plain link lists.
// Keep the original URL (especially signed query strings) for the actual request.
function linkKey(raw) {
  try {
    if (!/^https?:\/\/[^/\s?#\\]/i.test(raw) || /[\u0000-\u0020\\]/.test(raw)) return null;
    const url = new URL(raw);
    url.hash = "";
    return url.href;
  } catch { return null; }
}

function extractLinks(raw) {
  const links = [];
  let ignored = 0;
  for (const line of raw.split(/\r\n?|\n/)) {
    const text = line.trim();
    if (!text || text.startsWith("#")) continue;
    // Split adjacent addresses but preserve commas/semicolons inside a URL.
    const normalized = text.replace(/[,;](?=\s*https?:\/\/)/gi, " ");
    const re = /(?:^|[\s<("'[\u201c])((?:https?):\/\/[^\s<>"\u201d]+)/gi;
    let found = false;
    for (const match of normalized.matchAll(re)) {
      let url = match[1];
      const wrapper = match[0][0];
      if (wrapper === "'" && url.endsWith("'")) url = url.slice(0, -1);
      if (wrapper === "(" && url.endsWith(")")) url = url.slice(0, -1);
      if (wrapper === "[" && url.endsWith("]") && !/^https?:\/\/\[[^\]]+\]$/i.test(url)) url = url.slice(0, -1);
      if (linkKey(url)) {
        links.push(url);
        found = true;
      }
    }
    if (!found) ignored++;
  }
  return { links, ignored };
}

function transferLinks(data) {
  const uris = data.getData("text/uri-list");
  if (uris && extractLinks(uris).links.length) return uris;
  const moz = data.getData("text/x-moz-url");
  if (moz) return moz.split(/\r?\n/).filter((_, i) => i % 2 === 0).join("\n");
  const plain = data.getData("text/plain") || data.getData("text");
  if (plain && extractLinks(plain).links.length) return plain;
  const html = data.getData("text/html");
  if (html) {
    // A template's contents stay inert. Extract absolute hrefs and never attach the markup.
    const template = document.createElement("template");
    template.innerHTML = html;
    const hrefs = [...template.content.querySelectorAll("a[href]")].map(a => a.getAttribute("href")).filter(linkKey);
    if (hrefs.length) return hrefs.join("\n");
  }
  return plain;
}

async function linkFiles(files) {
  let out = "", skipped = 0;
  for (const file of files) {
    if (!/\.(?:txt|csv|url|webloc)$/i.test(file.name) || file.size > 1024 * 1024) { skipped++; continue; }
    const data = await file.arrayBuffer();
    const bom = new Uint8Array(data, 0, Math.min(2, data.byteLength));
    const text = new TextDecoder(bom[0] === 255 && bom[1] === 254 ? "utf-16le" : "utf-8").decode(data);
    let links = text;
    if (/\.csv$/i.test(file.name)) {
      // Only import absolute URL cells, including quoted cells with commas in queries.
      links = [...text.matchAll(/(?:^|[,;\r\n])\s*(?:"((?:[^"]|"")*)"|([^,;\r\n]+))/g)]
        .map(cell => (cell[1] ?? cell[2]).trim().replaceAll('""', '"')).filter(linkKey).join("\n");
    }
    if (/\.url$/i.test(file.name)) links = text.match(/^URL\s*=\s*(https?:\/\/[^\r\n]+)/im)?.[1] || "";
    if (/\.webloc$/i.test(file.name)) {
      const match = text.match(/<key>URL<\/key>\s*<string>(https?:\/\/[^<]+)<\/string>/i);
      links = match?.[1].replaceAll("&amp;", "&") || "";
    }
    if (links) out += links + "\n";
    else skipped++;
  }
  if (skipped) toast("Use .txt, .csv, .url or .webloc link lists up to 1 MB each.");
  return out;
}

function defaultGroupName() {
  const label = new Date().toLocaleDateString(undefined, { month: "short", day: "numeric" });
  const base = `Downloads · ${label}`;
  const names = new Set([...groups.values()].map(g => g.name));
  let name = base, n = 1;
  while (names.has(name)) name = `${base} (${++n})`;
  return name;
}

let addSession = 0, submitting = false, groupChosen = false;
let pendingSource = "manual", headerLink = null, pendingHeaders = [];
let reviewed = [], excluded = new Set();
const pendingPrompts = [];

function openAdd(prefill = {}) {
  const dialog = $("#modal");
  if (dialog.open || $("#confirm").open) {
    if (prefill.url) pendingPrompts.push(prefill);
    return;
  }
  addSession++;
  closeMenu();
  toggleNavigation(false);
  $("#m-url").value = prefill.url || "";
  $("#m-name").value = prefill.file_name || "";
  $("#m-dir").value = ""; $("#m-sha").value = ""; $("#m-conns").value = "";
  $("#m-paused").checked = false;
  $("#m-file-opts").open = !!prefill.file_name;
  $("#m-error").classList.add("hidden");
  $("#m-conns").placeholder = `Auto (up to ${state.settings?.engine.connections_per_download || 16})`;
  $("#m-dir").placeholder = state.settings?.engine.organize_by_category ? "Automatic (by category)" : state.settings?.engine.download_dir || "Default folder";
  pendingHeaders = prefill.headers || [];
  headerLink = pendingHeaders.length ? linkKey(prefill.url) : null;
  pendingSource = prefill.source || "manual";
  excluded = new Set();
  groupChosen = !!(prefill.groupId || prefill.newGroup);
  fillGroups($("#m-group"));
  $("#m-group").value = prefill.groupId ? String(prefill.groupId) : prefill.newGroup ? "new" : "none";
  $("#m-group-name").value = defaultGroupName();
  $("#mh-token").value = "";
  $("#mh-title").textContent = "";
  $("#mh-files").replaceChildren();
  resetMedia();
  reviewLinks();
  dialog.showModal();
  $(".modal-body").scrollTop = 0;
  $("#m-url").focus();
  if (prefill.media_hint) fetchMedia();
}

function nextPrompt() {
  if (!$("#modal").open && !$("#confirm").open && pendingPrompts.length) openAdd(pendingPrompts.shift());
}

function closeAdd() {
  if (submitting) return;
  addSession++;
  $("#modal").close();
  $("#mh-token").value = "";
  $("#m-url").value = "";
  $("#m-review").replaceChildren();
  $("#m-select-links").onclick = $("#m-prev").onclick = $("#m-next").onclick = $("#m-find").oninput = null;
  reviewed = [];
  excluded.clear();
  pendingHeaders = []; headerLink = null;
  hideDrop();
}

function chosenLinks() {
  return reviewed.filter(entry => !entry.duplicate && !excluded.has(entry.key));
}

function reviewLinks() {
  const raw = $("#m-url").value.trim();
  const { links, ignored } = extractLinks(raw);
  const seen = new Set();
  const queued = new Set([...state.tasks.values()].filter(t => running(t) || t.status === "paused").map(t => linkKey(t.url)));
  reviewed = [];
  for (const url of links) {
    const key = linkKey(url);
    if (seen.has(key)) continue;
    seen.add(key);
    reviewed.push({ url, key, duplicate: queued.has(key) });
  }
  const many = links.length > 1, all = reviewed.length;
  if (!many) excluded.clear();
  if (headerLink && !seen.has(headerLink)) {
    headerLink = null;
    pendingHeaders = [];
    pendingSource = "manual";
  }
  const list = $("#m-review");
  list.replaceChildren();
  list.classList.toggle("hidden", !many);
  $("#m-special").classList.toggle("hidden", many);
  $("#m-name-field").classList.toggle("hidden", many);
  $("#m-sha-field").classList.toggle("hidden", many);
  if (!groupChosen) $("#m-group").value = all > 1 ? "new" : "none";
  const pageSize = 50;
  let page = 0, filtered = reviewed;
  const find = $("#m-find");
  find.value = "";
  $("#m-pages").classList.toggle("hidden", all <= pageSize);
  find.oninput = () => {
    const q = find.value.trim().toLowerCase();
    filtered = q ? reviewed.filter(item => {
      if (item.url.toLowerCase().includes(q)) return true;
      try { return decodeURIComponent(item.url).toLowerCase().includes(q); }
      catch { return false; }
    }) : reviewed;
    page = 0;
    showPage();
  };
  $("#m-prev").onclick = () => { page--; showPage(); };
  $("#m-next").onclick = () => { page++; showPage(); };
  if (many) showPage();

  function showPage() {
    const start = page * pageSize;
    const end = Math.min(filtered.length, start + pageSize);
    $("#m-prev").disabled = page <= 0;
    $("#m-next").disabled = end === filtered.length;
    $("#m-range").textContent = filtered.length ? `${start + 1}–${end} of ${filtered.length}` : "No matches";
    list.classList.toggle("hidden", !filtered.length);
    const fragment = document.createDocumentFragment();
    for (const { url, key, duplicate } of filtered.slice(start, end)) {
      const parsed = new URL(url);
      const row = document.createElement("label");
      row.className = "check";
      row.title = url;
      const box = document.createElement("input");
      box.type = "checkbox"; box.checked = !duplicate && !excluded.has(key); box.disabled = duplicate;
      box.onchange = () => {
        if (box.checked) excluded.delete(key); else excluded.add(key);
        update();
      };
      const label = document.createElement("span");
      const name = parsed.pathname.split("/").filter(Boolean).pop() || parsed.hostname;
      try { label.textContent = decodeURIComponent(name); } catch { label.textContent = name; }
      const host = document.createElement("small");
      host.textContent = duplicate ? "Already queued" : parsed.host;
      row.append(box, label, host);
      fragment.append(row);
    }
    list.replaceChildren(fragment);
    list.scrollTop = 0;
  }
  const duplicates = links.length - all;
  const existing = reviewed.filter(v => v.duplicate).length;
  function update() {
    const count = chosenLinks().length;
    const summary = $("#m-summary");
    summary.classList.toggle("warning", !!(ignored || duplicates || existing));
    summary.textContent = [
      many && `${count} of ${all} selected`,
      duplicates && `${duplicates} repeated`,
      existing && `${existing} already in queue`,
      ignored && !HF_BARE.test(raw) && `${ignored} unsupported ${ignored === 1 ? "line" : "lines"} skipped`,
    ].filter(Boolean).join(" · ");
    $("#m-title").textContent = many ? "Add downloads" : "New download";
    $("#m-ok").disabled = !!(submitting || (links.length && !count));
    const toggle = $("#m-select-links");
    toggle.classList.toggle("hidden", !many || existing === all);
    toggle.textContent = count === all - existing ? "Clear selection" : "Select all";
    toggle.title = "Applies to all links in this list, including other pages";
    toggle.onclick = () => {
      const check = count !== all - existing;
      for (const { key } of reviewed) {
        if (check) excluded.delete(key);
        else excluded.add(key);
      }
      for (const box of $$("input:not(:disabled)", list)) box.checked = check;
      update();
    };
    updateAddLabel();
  }
  update();
}

function updateAddLabel() {
  const n = chosenLinks().length;
  const group = $("#m-group");
  $("#m-group-field").classList.toggle("hidden", group.value !== "new");
  $("#m-group-options").classList.toggle("hidden", !$("#m-hf").classList.contains("hidden") || !!media || (group.options.length < 3 && reviewed.length < 2 && !groupChosen));
  if (hf) return hfUpdateTotal();
  if (media?.info.drm) { $("#m-ok").disabled = true; return; }
  if (submitting) return;
  const verb = $("#m-paused").checked ? "Add paused" : "Download";
  $("#m-ok").textContent = n > 1 ? `${verb} (${n})` : verb;
}

function acceptLinks(raw, source, groupId = null) {
  const { links } = extractLinks(raw);
  if (!links.length) {
    const message = "Use HTTP or HTTPS links, or a text file containing links.";
    return $("#modal").open ? mErr(message) : toast(message);
  }
  if ($("#confirm").open || submitting) return toast("Finish the current action first.");
  const text = raw.trim();
  if (!$("#modal").open) return openAdd({ url: text, source, groupId, newGroup: state.filter === "groups" });
  const field = $("#m-url");
  field.value = [field.value.trim(), text].filter(Boolean).join("\n");
  field.dispatchEvent(new Event("input"));
  field.scrollTop = field.scrollHeight;
  field.focus();
}

async function submitAdd() {
  if (submitting || !$("#modal").open || $("#m-ok").disabled) return;
  $("#m-error").classList.add("hidden");
  const v = $("#m-url").value.trim();
  if (!media && !hf && (HF_PAGE.test(v) || HF_BARE.test(v))) return openHf();
  if (!hf && !$("#m-hf").classList.contains("hidden")) return mErr("Enter a Hugging Face model address or edit the links above.");
  const entries = chosenLinks();
  if (!hf && !media && !entries.length) return mErr(reviewed.length ? "Select at least one new link." : "Enter an HTTP or HTTPS link.");
  if (media?.info.drm) return;
  if (!hf && !media && !$("#m-conns").checkValidity()) {
    $("#m-file-opts").open = true;
    return mErr("Use a whole number from 1 to 32 for connections.");
  }
  const single = !media && reviewed.length === 1 && $("#m-name-field").classList.contains("hidden") === false;
  const sha = single ? $("#m-sha").value.trim() : "";
  if (sha && !/^[a-f0-9]{64}$/i.test(sha)) return mErr("SHA-256 must contain exactly 64 hexadecimal characters.");
  const group = $("#m-group").value;
  const target = media || group === "none" ? null : group === "new" ? { name: $("#m-group-name").value.trim() } : { id: Number(group) };
  if (!hf && target && !target.name && !target.id) return mErr("Give your group a name.");
  const dir = $("#m-dir").value.trim() || null, start_paused = $("#m-paused").checked;
  submitting = true;
  $("#m-paused").disabled = true;
  $(".modal-body").inert = true;
  const ok = $("#m-ok");
  ok.disabled = true;
  busy(ok, "Adding…");
  let message;
  try {
    if (hf) {
      const paths = hfSelectedPaths();
      if (!paths.length) return mErr("Choose at least one file.");
      const r = await invoke("hf_add", { repo: hf.repo, paths, token: $("#mh-token").value.trim() || null, dir, startPaused: start_paused });
      if (!r.ids.length) return mErr("All selected files are on disk or already queued.");
      message = `${r.ids.length} model files added${start_paused ? " paused" : ""}${r.skipped.length ? ` · ${r.skipped.length} skipped` : ""}`;
    } else {
      const selected = media ? [{ url: media.url, key: linkKey(media.url) }] : entries;
      const requests = selected.map(({ url, key }) => ({
        url, dir, start_paused,
        file_name: single ? $("#m-name").value.trim() || null : null,
        expected_sha256: sha || null,
        connections: media ? null : Number($("#m-conns").value) || null,
        media: media ? mediaSpec() : null,
        headers: key === headerLink ? pendingHeaders : [],
        source: pendingSource,
      }));
      const r = await invoke("add_downloads", { requests, group: target });
      if (!r.ids.length) return mErr("These links are already in the queue.");
      const count = r.ids.length;
      const skipped = r.skipped.length;
      message = `${count} download${count > 1 ? "s" : ""} added${start_paused ? " paused" : ""}${skipped ? ` · ${skipped} already queued` : ""}`;
      if (r.group && (groups.get(r.group.id)?.ids.length ?? count) <= EXPANDED_GROUP_LIMIT) state.collapsed.delete(r.group.id);
    }
  } catch (e) { mErr(String(e)); }
  finally {
    submitting = false;
    $("#m-paused").disabled = false;
    $(".modal-body").inert = false;
    ok.disabled = false;
    updateAddLabel();
  }
  if (message) {
    closeAdd();
    navigateDownloads();
    toast(message);
  }
}

let dragging = 0;
function dropGroup(target) {
  if ($("#modal").open) return null;
  const row = target.closest?.(".item.group");
  return row ? groups.get(Number(row.dataset.group)) : null;
}

function updateDrop(target) {
  const title = $("#drop-overlay strong");
  const group = dropGroup(target);
  const text = group ? `Add links to “${group.name}”` : $("#modal").open ? "Append links to this list" : "Drop links to review";
  if (title.textContent !== text) title.textContent = text;
}

function hideDrop() {
  dragging = 0;
  const overlay = $("#drop-overlay");
  overlay.classList.remove("visible");
  if (overlay.parentElement !== document.body) document.body.append(overlay);
}

function bindLinks() {
  $("#m-url").addEventListener("input", () => {
    addSession++;
    $("#m-error").classList.add("hidden");
    resetMedia();
    reviewLinks();
  });
  $("#m-group").onchange = () => { groupChosen = true; updateAddLabel(); };
  $("#m-paused").onchange = updateAddLabel;
  $("#m-close").onclick = $("#m-cancel").onclick = closeAdd;
  $("#m-ok").onclick = submitAdd;
  $("#m-import").onclick = () => $("#m-list-file").click();
  $("#m-list-file").onchange = async e => {
    try { acceptLinks(await linkFiles([...e.target.files]), "import"); }
    catch { mErr("The selected link list could not be read."); }
    finally { e.target.value = ""; }
  };
  $("#modal").oncancel = e => { e.preventDefault(); closeAdd(); };
  $("#modal").onclose = $("#confirm").onclose = nextPrompt;
  $("#quick-add").onclick = $("#btn-add").onclick = $("#drop-hint").onclick = () => openAdd({ newGroup: state.filter === "groups" });
  document.addEventListener("paste", e => {
    if ($("#confirm").open || !e.clipboardData) return;
    if (e.target.closest("input:not([type=checkbox]), textarea, select, [contenteditable]") && e.target !== $("#m-url")) return;
    const raw = transferLinks(e.clipboardData);
    if (e.target === $("#m-url")) {
      const field = e.target;
      const atEnd = field.selectionStart === field.value.length && field.value.trim();
      // Keep native text editing (including replacing a selection), but separate consecutive link pastes.
      if (!atEnd || !extractLinks(raw).links.length || !extractLinks(field.value).links.length) {
        if (e.clipboardData.getData("text/plain")) return;
      }
    }
    if (!raw) return;
    e.preventDefault();
    acceptLinks(raw, "clipboard");
  });
  document.addEventListener("dragenter", e => {
    e.preventDefault();
    dragging++;
    if ($("#confirm").open || submitting) return;
    const overlay = $("#drop-overlay");
    updateDrop(e.target);
    const parent = $("#modal").open ? $("#modal") : document.body;
    if (overlay.parentElement !== parent) parent.append(overlay);
    overlay.classList.add("visible");
  });
  document.addEventListener("dragover", e => {
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    updateDrop(e.target);
  });
  document.addEventListener("dragleave", () => { if (--dragging <= 0) hideDrop(); });
  document.addEventListener("dragend", hideDrop);
  window.addEventListener("blur", hideDrop);
  document.addEventListener("drop", async e => {
    e.preventDefault();
    hideDrop();
    const data = e.dataTransfer;
    if (!data) return;
    const groupId = dropGroup(e.target)?.id;
    const files = [...data.files], raw = transferLinks(data);
    try {
      const urls = extractLinks(raw).links;
      const text = urls.length || !files.length ? raw : await linkFiles(files);
      acceptLinks(text, "drop", groupId);
    } catch { toast("Could not read the dropped links."); }
  });
}
