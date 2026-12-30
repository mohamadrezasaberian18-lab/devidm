// In-memory sample queue for browser previews. No files, network or desktop access.
(() => {
  const mb = 1024 ** 2;
  const now = Math.floor(Date.now() / 1000);
  const defaults = { max_concurrent: 6, connections_per_download: 32, speed_limit_kbps: 0, max_retries: 10, stall_timeout_secs: 30 };
  const settings = {
    defaults,
    engine: { ...defaults, download_dir: "C:\\Downloads\\Devidm", organize_by_category: true, compute_sha256: false,
      auto_resume: true, proxy: null, user_agent: "Devidm", media_sign_in: { kind: "off" }, ipv4_only: false },
    app: { schedule: { enabled: false, start: "02:00", stop: "07:00" }, close_to_tray: true,
      notify_on_complete: true, clipboard_monitor: true, after_completion: "none", theme: "dark" },
  };
  const listeners = new Map();
  const send = payload => listeners.get("devidm://event")?.({ payload: structuredClone(payload) });
  let next = 1;
  function make(name, category, host, status, size, percent, group = null) {
    const id = next++;
    return { id, name, category, host, url: "https://" + host + "/" + encodeURIComponent(name),
      status, total: size * mb, downloaded: Math.floor(size * mb * percent / 100),
      dir: settings.engine.download_dir, created_at: id <= 7 ? now - (10 - id) * 950 : Math.floor(Date.now() / 1000),
      completed_at: status === "completed" ? now - (10 - id) * 350 : null,
      speed: 0, phase: status, connections: status === "downloading" ? 8 : 0,
      retries: 0, resumable: true, group, error_code: status === "failed" ? "network" : null };
  }
  const group = { id: 5, name: "Design resources" };
  const tasks = location.search.includes("empty") ? [] : [
    make("Product guidelines.pdf", "Documents", "drive.google.com", "completed", 8, 100),
    make("Blender 4.5 LTS.msi", "Programs", "download.blender.org", "completed", 356, 100),
    make("Ocean field recordings.flac", "Music", "archive.org", "failed", 512, 21),
    make("Rocky Mountains 4K.mp4", "Video", "videos.pexels.com", "paused", 2140, 68),
    make("Inter-4.1.zip", "Archives", "github.com", "completed", 32, 100, group),
    make("Studio lighting.hdr", "Images", "dl.polyhaven.org", "downloading", 2048, 34, group),
    make("ubuntu-24.04-desktop-amd64.iso", "Archives", "releases.ubuntu.com", "downloading", 6144, 57),
  ];
  let nextGroup = 6;
  function groupFor(target) {
    if (!target) return null;
    if (target.id) return tasks.find(t => t.group?.id === target.id)?.group;
    return { id: nextGroup++, name: target.name };
  }
  const changed = task => send({ type: "changed", task });
  // Use the same time series for the sample history and the first live preview tick.
  let sample = 120;
  function sampleSpeed(id, time) {
    const t = time + id * 3;
    const wave = 1.6 * Math.sin(t / 8) + 1.1 * Math.sin(t / 3.8) + Math.cos(t / 1.7) * .6;
    const jitter = Math.sin(t * 12.345 + id) * .38 + Math.sin(t * 1.45) * .42;
    return Math.max(.5, 6 + id % 4 + wave + jitter) * mb;
  }
  function tick() {
    const live = tasks.filter(t => t.status === "downloading");
    const started = [];
    for (const t of tasks) {
      if (live.length >= settings.engine.max_concurrent) break;
      if (t.status !== "queued") continue;
      t.status = t.phase = "downloading";
      live.push(t);
      started.push(t);
    }
    const cap = settings.engine.speed_limit_kbps * 1024 || Infinity;
    let sum = 0;
    for (const t of live) {
      t.connections = Math.min(8, t.connectionLimit || settings.engine.connections_per_download);
      t.speed = Math.min(sampleSpeed(t.id, sample), t.speedLimit * 1024 || Infinity);
      sum += t.speed;
    }
    const ended = [];
    const ratio = Math.min(1, cap / sum);
    for (const t of live) {
      t.speed = Math.floor(t.speed * ratio);
      t.downloaded = Math.min(t.total, t.downloaded + Math.round(t.speed / 2));
      t.eta_secs = Math.round((t.total - t.downloaded) / t.speed);
      if (t.downloaded === t.total) {
        t.status = t.phase = "completed";
        t.completed_at = Math.floor(Date.now() / 1000);
        t.connections = t.speed = 0;
        ended.push(t);
      }
    }
    if (started.length || ended.length) send({ type: "batch", tasks: [...started, ...ended], removed: [] });
    const running = live.filter(t => t.status === "downloading");
    send({ type: "tick", tasks: running, total_speed: running.reduce((n, t) => n + t.speed, 0) });
    if (ended.length && !running.length && !tasks.some(t => t.status === "queued")) {
      settings.app.after_completion = "none";
      send({ type: "queue_idle" });
    }
    sample++;
  }
  setInterval(tick, 500);
  addEventListener("DOMContentLoaded", () => {
    if (tasks.length && window.__devidm) {
      const live = tasks.filter(t => t.status === "downloading");
      window.__devidm.state.history = Array.from({ length: 120 }, (_, i) =>
        live.reduce((n, t) => n + sampleSpeed(t.id, i), 0));
      tick();
      window.__devidm.drawChart();
    }
  });
  async function invoke(cmd, args = {}) {
    const task = tasks.find(t => t.id === args.id);
    switch (cmd) {
      case "add_downloads": {
        const ids = [], skipped = [], group = groupFor(args.group);
        const busy = new Map(tasks.filter(t => running(t) || t.status === "paused").map(t => [linkKey(t.url), t]));
        for (const req of args.requests) {
          const key = linkKey(req.url);
          const existing = busy.get(key);
          if (existing) { skipped.push(existing.id); continue; }
          const url = new URL(req.url);
          const name = req.file_name || url.pathname.split("/").pop() || url.host;
          const category = { zip: "Archives", rar: "Archives", iso: "Archives", pdf: "Documents", txt: "Documents", jpg: "Images", png: "Images", mp3: "Music", flac: "Music", mp4: "Video", mkv: "Video", msi: "Programs", exe: "Programs" }[name.split(".").pop().toLowerCase()] || "Other";
          const t = make(name, category, url.hostname, req.start_paused ? "paused" : "queued", 400, 0, group);
          t.url = req.url;
          t.dir = req.dir || t.dir;
          t.created_at = Math.floor(Date.now() / 1000);
          t.connectionLimit = req.connections;
          busy.set(key, t);
          tasks.push(t); ids.push(t.id);
        }
        const added = new Set(ids);
        send({ type: "batch", tasks: tasks.filter(t => added.has(t.id)), removed: [] });
        return { ids, skipped, group };
      }
      case "group_tasks": case "rename_group": {
        const group = cmd === "rename_group" ? { id: args.id, name: args.name } : groupFor(args.group);
        const selected = new Set(args.ids);
        const members = tasks.filter(t => cmd === "rename_group" ? t.group?.id === args.id : selected.has(t.id));
        for (const t of members) t.group = group;
        send({ type: "batch", tasks: members, removed: [] });
        return;
      }
      case "manage_tasks": {
        const selected = new Set(args.ids);
        const members = tasks.filter(t => selected.has(t.id));
        for (const t of members) {
          if (args.action === "remove") continue;
          else if (args.action === "pause" && running(t)) { t.status = "paused"; t.speed = 0; }
          else if (args.action === "resume" && resumableTask(t) || args.action === "retry" && t.status === "failed") t.status = "queued";
        }
        const remove = args.action === "remove";
        if (remove) {
          const keep = tasks.filter(t => !selected.has(t.id));
          tasks.length = 0;
          for (const t of keep) tasks.push(t);
        } else for (const t of members) {
          t.phase = t.status;
          if (t.status !== "downloading") { t.eta_secs = null; t.connections = 0; }
        }
        send({ type: "batch", tasks: remove ? [] : members, removed: remove ? args.ids : [] });
        return;
      }
      case "set_task_limits": task.speedLimit = args.speedLimitKbps; task.connectionLimit = args.connections; return;
      case "refresh_url": task.url = args.url; task.host = new URL(args.url).hostname; task.status = "queued"; changed(task); return;
      case "take_add_prompts": return [];
      case "media_tools_status": return { yt_dlp: false, ffmpeg: false, js_runtime: null, can_install: true };
      case "media_install_tools": throw "Open the desktop app to install video tools.";
      case "get_settings": return structuredClone(settings);
      case "save_settings": Object.assign(settings, structuredClone(args)); return;
      case "app_version": return "preview";
      case "check_update": return { current: "preview", available: false };
      case "browser_status": return { host_found: false, registered: [] };
      case "list_tasks": return structuredClone(tasks);
      case "task_detail": return task && { task: structuredClone(task), segments: [], connection_limit: task.connectionLimit || settings.engine.connections_per_download, speed_limit_kbps: task.speedLimit };
      case "set_after_completion": settings.app.after_completion = args.action; return;
      case "clip_suppress": return;
      case "pause_all": case "resume_all": case "pause_task": case "resume_task":
        return invoke("manage_tasks", {
          ids: task ? [task.id] : tasks.map(t => t.id),
          action: cmd.startsWith("pause") ? "pause" : "resume",
        });
      case "remove_task": return invoke("manage_tasks", { ids: [args.id], action: "remove" });
      default: throw "This action requires the desktop app.";
    }
  }
  window.__TAURI__ = {
    core: { invoke },
    event: { listen: async (name, fn) => { listeners.set(name, fn); return () => listeners.delete(name); } },
    window: { getCurrentWindow: () => null },
    dialog: { open: async options => options?.directory ? settings.engine.download_dir : null, ask: async msg => confirm(msg) },
  };
  const preview = document.createElement("span");
  preview.className = "badge";
  preview.textContent = "Preview";
  preview.title = "Simulated downloads. Refresh to reset.";
  const controls = document.querySelector(".winctl");
  controls.classList.add("hidden");
  controls.before(preview);
})();
