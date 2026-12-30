// 网页只能提交直链或媒体标识。仅桌面端能领取请求和发布中继文件。
const pageOrigin = /^https:\/\/(?:web\.telegram\.org\/(?:a|k)|web[kz]\.telegram\.org)\//;
const telegramUrl = /^https?:\/\/(?:[a-z0-9-]+\.)*(?:telegram\.org|telesco\.pe|telegram-cdn\.org|cdn-telegram\.org|t\.me)\/[^\s\\]*$/i;
const mediaName = /^[^\x00-\x1f\x7f<>:"/\\|?*\u202a-\u202e\u2066-\u2069]{1,240}\.(?:mp4|m4v|webm|mov|mkv|ogg|oga|opus|mp3|m4a|aac|wav|jpg|jpeg|png|webp|gif|avif|heic|bmp|svg|bin)$/i;
const jobs = new Map();
const knownTaskIds = new Set();
const PROBE_TOKEN_KEY = "ws-probe";
const PROBE_FILE_NAME = "ws-probe";
const JOB_JOURNAL_KEY = "active-jobs";
const relayTaskUrl = /^http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/media\/[a-f0-9]{48}#fluxdown-telegram=[1-9]\d{0,9}$/;
const originHosts = /^(?:web\.telegram\.org|web[kz]\.telegram\.org)$/;

function rememberTaskId(taskId) {
  if (typeof taskId !== "string" || !taskId) return;
  if (knownTaskIds.size >= 4096) knownTaskIds.delete(knownTaskIds.values().next().value);
  knownTaskIds.add(taskId);
}

function isRelayTaskUrl(url) {
  if (typeof url !== "string") return false;
  const match = relayTaskUrl.exec(url);
  return Boolean(match && Number(match[1]) <= 65535);
}

let port = 0;
let heartbeat = 0;
let lastToastAt = 0;
const creationTimes = [];
let blockedUntil = 0;

function creationSlots() {
  const now = Date.now();
  while (creationTimes.length && creationTimes[0] <= now - 60000) creationTimes.shift();
  return now < blockedUntil ? 0 : 20 - creationTimes.length;
}

function fromTelegram(ctx) {
  return ctx?.caller === "page" && typeof ctx.pageUrl === "string" && pageOrigin.test(ctx.pageUrl);
}

function validLocator(value) {
  return value && typeof value.peer === "string" && /^(?:-?[1-9]\d{0,15}|@[A-Za-z][A-Za-z0-9_]{0,31})?$/.test(value.peer) &&
    Number.isInteger(value.messageId) && value.messageId >= 0 && value.messageId <= 2147483647 &&
    typeof value.mediaId === "string" && /^(?:-?[1-9]\d{0,18})?$/.test(value.mediaId) &&
    ["video", "audio", "image"].includes(value.kind) && typeof value.story === "boolean";
}

async function createTask(request, size) {
  if (!flux.tasks) return { error: "permission" };
  if (!creationSlots()) return { error: "limited" };
  creationTimes.push(Date.now());
  try {
    const params = { request, unattended: true };
    if (size) params.hintFileSize = size;
    const { taskId } = await flux.tasks.create(params);
    if (taskId) rememberTaskId(taskId);
    return taskId ? { taskId } : { error: "rejected" };
  } catch (error) {
    if (/rate limited/i.test(error.message)) {
      blockedUntil = Date.now() + 60000;
      return { error: "limited" };
    }
    return { error: "rejected" };
  }
}

flux.rpc.handle("createMediaTask", async (args, ctx) => {
  const { url, fileName } = args || {};
  if (!fromTelegram(ctx) || typeof url !== "string" || url.length > 8192 || !telegramUrl.test(url) ||
      /^https?:\/\/web[kz]?\.telegram\.org(?=\/)[^?#]*(?:\/(?:stream|progressive|hls|hls_stream|download|d|video|audio|document|photo)\/|\/(?:document|photo|video|audio)-?\d+(?:[?#]|$)|%7b)/i.test(url) ||
      typeof fileName !== "string" || !mediaName.test(fileName)) return { error: "invalid" };
  return createTask({ url, fileName, referrer: ctx.pageUrl.split("/", 3).join("/") + "/" });
}, { page: true });

function active() {
  return port && Date.now() - heartbeat < 15000;
}

function taskMissing(error) {
  return /(?:^|:\s*)(?:task )?not ?found$/i.test(String(error?.message || error).trim());
}

// Deleting a task does not emit onCancel. Only repeated, explicit misses are
// evidence of deletion. A disconnected daemon must never purge a queued file.
async function inspectTask(job) {
  if (job.checking) return;
  job.checking = true;
  const { taskId } = job;
  const current = () => jobs.get(job.id) === job && job.taskId === taskId && !job.delivered &&
    (job.state === "downloading" || job.state === "sent");
  try {
    try {
      const task = await flux.tasks.get(taskId);
      if (!current()) return;
      job.missing = false;
      if (task.taskId === taskId && task.status === 3) job.delivered = true;
    } catch (error) {
      if (!current()) return;
      const missing = taskMissing(error);
      if (missing && job.missing) {
        delete job.taskId;
        job.cancelPending = true;
        finish(job, "cancelled");
      } else {
        job.missing = missing;
        if (missing) job.nextCheck = Date.now() + 2000;
      }
    }
  } finally {
    job.checking = false;
  }
}

async function removeTask(job) {
  if (!job.taskId) return true;
  const taskId = job.taskId;
  try {
    await flux.tasks.remove(taskId, false);
  } catch (error) {
    if (!taskMissing(error)) {
      flux.ui.toast("warning", `未能移除 Telegram 下载任务 ${taskId}，请重试删除。`);
      return false;
    }
  }
  delete job.taskId;
  return true;
}

function removableRelayTask(task, taskId) {
  // Pending, paused or failed. A previously active task may still complete
  // from ranges FluxDown received before the helper stopped.
  return task?.taskId === taskId && isRelayTaskUrl(task.url) &&
    (task.status === 0 || task.status === 2 || task.status === 4);
}

let recoveryChecks = 0;
async function reconcileRecoveredTask(job) {
  const taskId = job.previousTaskId;
  const current = () => !job.finished && job.previousTaskId === taskId;
  job.recoveryAt = Infinity;
  recoveryChecks++;
  try {
    let task;
    try {
      task = await flux.tasks.get(taskId);
    } catch (error) {
      if (!taskMissing(error)) return;
    }
    if (!current()) return;
    if (task?.taskId === taskId && isRelayTaskUrl(task.url)) {
      if (task.status === 3) {
        job.taskId = taskId;
        job.delivered = true;
        finish(job, "sent");
      } else if (removableRelayTask(task, taskId)) {
        try {
          await flux.tasks.remove(taskId, false);
        } catch (error) {
          if (!taskMissing(error)) return;
        }
      } else {
        return;
      }
    }
    delete job.previousTaskId;
    scheduleJournalSave();
  } finally {
    job.recoveryAt = Date.now() + 4000;
    recoveryChecks--;
  }
}

function finish(job, state, error = "") {
  job.state = state;
  job.error = error;
  job.finished = Date.now();
  scheduleJournalSave();
  if (job.taskId && state !== "sent") return removeTask(job);
}

function prune() {
  const now = Date.now();
  const isActive = active();
  let pending = 0;
  for (const [id, job] of jobs) {
    if (job.state === "sent" && !job.released) {
      // The receiver owns delete-on-close files. Once it has stopped, old
      // URLs cannot be served by a new instance, even on the same port.
      if (port) continue;
      job.released = true;
      job.finished = now;
    }
    if (job.finished && now - job.finished > (job.state === "failed" ? 1800000 : 300000)) {
      jobs.delete(id);
      continue;
    }
    if (!job.finished && !isActive && !job.restored) finish(job, "failed", "relay");
    if (!job.finished) pending++;
  }
  return pending;
}

flux.rpc.handle("queueMedia", async (args, ctx) => {
  const { id, locator } = args || {};
  if (!fromTelegram(ctx) || typeof id !== "string" || !/^[a-f0-9]{32}$/.test(id) || !validLocator(locator)) {
    return { error: "invalid" };
  }
  await journalReady;
  const pending = prune();
  if (!active()) {
    if (Date.now() - lastToastAt >= 10000) {
      lastToastAt = Date.now();
      flux.ui.toast("warning", "请打开「Telegram 推流」并登录 Telegram。");
    }
    return { state: "connecting" };
  }
  if (jobs.has(id)) return { error: "invalid" };
  if (pending >= 128) return { error: "limited" };
  // Bound short-lived page receipts even when requests are cancelled rapidly.
  if (jobs.size >= 512) {
    for (const [oldId, job] of jobs) {
      if (job.finished && !job.taskId && !job.cancelPending) {
        jobs.delete(oldId);
        break;
      }
    }
    if (jobs.size >= 512) return { error: "limited" };
  }
  const { peer, messageId, mediaId, kind, story } = locator;
  const fileName = typeof args.fileName === "string" && mediaName.test(args.fileName) ? args.fileName : "";
  jobs.set(id, { id, origin: ctx.pageUrl.split("/")[2], fileName, locator: { peer, messageId, mediaId, kind, story }, state: "queued" });
  scheduleJournalSave();
  return { state: "queued" };
}, { page: true });

flux.rpc.handle("mediaStatus", async (args, ctx) => {
  if (!fromTelegram(ctx)) return { error: "invalid" };
  await journalReady;
  const job = jobs.get(args?.id);
  if (!job || job.origin !== ctx.pageUrl.split("/")[2]) return { error: "invalid" };
  prune();
  if (args.cancel === true && !job.finished) {
    await finish(job, "cancelled");
  }
  const { state, taskId, size, written, fileName, error } = job;
  return { state: state === "creating" ? "preparing" : state, taskId, size, written, fileName: fileName || "", error };
}, { page: true });

flux.events.on("onCancel", ({ taskId }) => {
  for (const job of jobs.values()) {
    if (taskId && job.taskId === taskId && !job.finished) return finish(job, "cancelled");
  }
});

flux.events.on("onDone", ({ taskId }) => {
  for (const job of jobs.values()) {
    if (taskId && job.taskId === taskId) {
      job.delivered = true;
      break;
    }
  }
});

flux.rpc.handle("stopMedia", async (args, ctx) => {
  if (ctx?.caller !== "desktop" || !active() || args?.port !== port) return { error: "inactive" };
  const job = jobs.get(args.id);
  if (!job) return { error: "expired" };
  if (args.remove !== true && job.delivered) return { error: "complete" };
  const removed = await finish(job, "cancelled");
  if (removed === false) return { error: "remove" };
  // Leave a short cancellation receipt for the page's next status poll.
  if (args.remove === true) {
    delete job.locator;
    delete job.fileName;
    scheduleJournalSave();
  }
  return { ok: true };
});

flux.rpc.handle("retryMedia", (args, ctx) => {
  if (ctx?.caller !== "desktop" || !active() || args?.port !== port) return { error: "inactive" };
  const pending = prune();
  const job = jobs.get(args.id);
  if (!job || job.state !== "failed" || job.taskId) return { error: "invalid" };
  if (pending >= 128) return { error: "limited" };
  jobs.delete(job.id);
  jobs.set(job.id, { id: job.id, origin: job.origin, locator: job.locator, fileName: job.fileName, state: "queued" });
  scheduleJournalSave();
  return { state: "queued" };
});

// One desktop poll renews the receiver lease, updates progress and claims queued jobs.
flux.rpc.handle("syncReceiver", async (args, ctx) => {
  if (ctx?.caller !== "desktop" || !Number.isInteger(args?.port) || args.port < 0 || args.port > 65535 ||
      !Array.isArray(args.running) || args.running.length > 2) return { error: "invalid" };
  await journalReady;
  prune();
  port = args.port;
  heartbeat = Date.now();
  const cancel = [];
  const start = [];
  const queued = [];
  const delivered = [];
  let oldest;
  let waiting = 0;
  for (const job of jobs.values()) {
    if (job.state !== "sent" || job.released || job.delivered) continue;
    waiting++;
    if (job.nextCheck <= heartbeat && (!oldest || job.nextCheck < oldest.nextCheck)) oldest = job;
  }
  let slots = creationSlots();
  for (const { id, written } of args.running) {
    const job = jobs.get(id);
    if (!job || job.state === "cancelled" || (job.state === "failed" && job.error === "relay")) cancel.push(id);
    else if (Number.isSafeInteger(written) && written >= 0 && written <= job.size) job.written = written;
    if (job && !job.finished && ["preparing", "link"].includes(job.state)) slots--;
  }
  for (const job of jobs.values()) {
    if (port && !job.delivered && !job.checking && job.taskId && heartbeat >= job.nextCheck &&
        (job.state === "downloading" || job === oldest)) {
      job.nextCheck = heartbeat + (job.state === "sent" ? 30000 : 4000);
      void inspectTask(job);
    }
    if (job.finished) {
      if (port && job.cancelPending) {
        if (!cancel.includes(job.id)) cancel.push(job.id);
        job.cancelPending = false;
      }
      if (port && job.state === "sent" && job.delivered && !job.released) {
        delivered.push(job.id);
        job.released = true;
        job.finished = heartbeat;
      }
      continue;
    }
    if (!port && job.restored) continue;
    if (job.previousTaskId) {
      if (recoveryChecks < 4 && heartbeat >= job.recoveryAt) void reconcileRecoveredTask(job);
      queued.push({ id: job.id, fileName: job.fileName, locator: job.locator });
      continue;
    }
    if (!port || (job.state !== "queued" && !args.running.some(item => item.id === job.id))) {
      finish(job, "failed", "relay");
    } else if (job.state === "queued" && args.available && slots > 0 &&
               start.length + args.running.length < Math.min(2, 128 - waiting)) {
      slots--;
      job.state = "preparing";
      delete job.restored;
      start.push({ id: job.id, locator: job.locator, fileName: job.fileName });
    } else if (job.state === "queued") {
      queued.push({ id: job.id, fileName: job.fileName, locator: job.locator });
    }
  }
  scheduleJournalSave();
  void sweepOrphanTasks();
  return { start, cancel, queued, delivered };
});

flux.rpc.handle("updateMedia", async (args, ctx) => {
  const job = jobs.get(args?.id);
  if (ctx?.caller !== "desktop" || !job || job.finished || !active() || args.port !== port) return { error: "inactive" };
  const { type, key, fileName, size, segments = 0 } = args;
  if (type === "ready" && ["preparing", "link"].includes(job.state)) {
    if (typeof key !== "string" || !/^[a-f0-9]{48}$/.test(key) || !Number.isSafeInteger(size) || size <= 0 ||
        !Number.isInteger(segments) || segments < 0 || segments > 512 ||
        size > 4 * 1024 ** 3 || typeof fileName !== "string" || !mediaName.test(fileName)) return { error: "invalid" };
    job.fileName = fileName;
    job.state = "creating";
    // Only the resolver needs the size marker. URL fragments never reach HTTP.
    const url = `http://127.0.0.1:${port}/media/${key}#fluxdown-telegram=${size}`;
    const result = await createTask({ url, fileName, segments }, size);
    if (job.finished || !active() || args.port !== port) {
      if (result.taskId) {
        job.taskId = result.taskId;
        await removeTask(job);
      }
      if (!job.finished) finish(job, "failed", "relay");
      return { error: "inactive" };
    }
    if (result.error === "limited") {
      job.state = "queued";
      scheduleJournalSave();
      return { requeued: true };
    }
    if (result.error) finish(job, "failed", result.error);
    else Object.assign(job, { state: "downloading", size, taskId: result.taskId, nextCheck: Date.now() + 4000 });
    scheduleJournalSave();
    return result;
  }
  if (type === "link" && job.state === "preparing") job.state = "link";
  else if (type === "done" && job.taskId) {
    job.written = job.size;
    finish(job, "sent");
  }
  else if (type === "cancelled" || type === "failed") await finish(job, type, type === "failed" ? "desktop" : "");
  else return { error: "invalid" };
  scheduleJournalSave();
  return { ok: true };
});

// flux.storage keys (`plugin.<id>.kv.*`) and flux.fs workspace (`plugins-work/<id>`)
// are preserved by host install/reinstall/upgrade and removed by host uninstall.
let journalTimer = null;
let journalWrites = Promise.resolve();
let lastJournal = "";
let workspaceProbePromise = null;
function ensureWorkspaceProbe() {
  if (!workspaceProbePromise) {
    workspaceProbePromise = (async () => {
      let token = await flux.storage.get(PROBE_TOKEN_KEY);
      if (typeof token !== "string" || !/^[0-9a-f]{32}$/.test(token)) {
        token = (Date.now().toString(16) + Array.from({ length: 6 }, () =>
          Math.floor(Math.random() * 0xffffffff).toString(16).padStart(8, "0")).join("")).slice(0, 32);
      }
      await flux.storage.set(PROBE_TOKEN_KEY, token);
      await flux.fs.writeFile(PROBE_FILE_NAME, token);
      return token;
    })().catch(() => {
      workspaceProbePromise = null;
      return "";
    });
  }
  return workspaceProbePromise;
}

flux.rpc.handle("workspaceProbe", async (_args, ctx) => {
  if (ctx?.caller !== "desktop" || !flux.storage || !flux.fs) return { error: "unavailable" };
  const token = await ensureWorkspaceProbe();
  return token ? { token } : { error: "unavailable" };
});

function journalSnapshot() {
  const entries = [];
  for (const job of jobs.values()) {
    if (entries.length >= 120) break;
    if (job.finished || !job.locator || job.state === "link") continue;
    const { peer, messageId, mediaId, kind, story } = job.locator;
    entries.push({
      id: job.id, origin: job.origin, fileName: typeof job.fileName === "string" ? job.fileName : "",
      locator: { peer, messageId, mediaId, kind, story },
      taskId: job.previousTaskId || job.taskId || "",
    });
  }
  return entries;
}

function flushJournal() {
  journalTimer = null;
  let text;
  try {
    text = JSON.stringify(journalSnapshot());
    if (utf8ByteLength(text) >= 60000 || text === lastJournal || !flux.storage) return;
  } catch {
    return;
  }
  lastJournal = text;
  journalWrites = journalWrites.then(() => flux.storage.set(JOB_JOURNAL_KEY, text)).catch(() => {
    if (lastJournal === text) lastJournal = "";
  });
}

function scheduleJournalSave() {
  if (journalTimer !== null || !flux.storage) return;
  if (flux.timers?.setTimeout) {
    journalTimer = flux.timers.setTimeout(flushJournal, 250);
  } else {
    journalTimer = 0;
    queueMicrotask(flushJournal);
  }
}

function utf8ByteLength(value) {
  return encodeURIComponent(value).replace(/%[0-9A-F]{2}/g, "x").length;
}

let sweepingTasks = false;
let lastTaskSweepAt = 0;
async function sweepOrphanTasks() {
  if (!flux.tasks || sweepingTasks || Date.now() - lastTaskSweepAt < 20000) return;
  sweepingTasks = true;
  lastTaskSweepAt = Date.now();
  try {
    const protectedIds = new Set(knownTaskIds);
    for (const job of jobs.values()) {
      if (job.taskId) protectedIds.add(job.taskId);
      if (!job.finished && job.previousTaskId) protectedIds.add(job.previousTaskId);
    }
    const now = Date.now();
    const candidates = [];
    let cursor = "";
    for (let page = 0; page < 20; page++) {
      const params = { limit: 1000 };
      if (cursor) params.cursor = cursor;
      const list = await flux.tasks.list(params);
      if (!Array.isArray(list) || !list.length) break;
      for (const task of list) {
        if (typeof task?.taskId !== "string" || protectedIds.has(task.taskId) || !removableRelayTask(task, task.taskId)) continue;
        // Never race another relay instance's fresh hand-off.
        if (now - Number(task.created_at || 0) * 1000 < 60000) continue;
        candidates.push(task.taskId);
      }
      const nextCursor = String(list[list.length - 1]?.taskId || "");
      if (!nextCursor || nextCursor === cursor) break;
      cursor = nextCursor;
    }
    for (const taskId of candidates) {
      try {
        const task = await flux.tasks.get(taskId);
        if (!knownTaskIds.has(taskId) && removableRelayTask(task, taskId)) await flux.tasks.remove(taskId, false);
      } catch (error) {
        if (!taskMissing(error)) flux.logger?.warn?.("remove stale task failed", error?.message || error);
      }
    }
  } catch {
    // Next heartbeat retries; orphan sweep never disrupts receiver sync.
  } finally {
    sweepingTasks = false;
  }
}

const journalReady = (async () => {
  let restored = 0;
  try {
    const raw = flux.storage ? await flux.storage.get(JOB_JOURNAL_KEY) : null;
    const list = raw ? JSON.parse(raw) : [];
    if (Array.isArray(list)) {
      for (const item of list) {
        if (restored >= 120) break;
        if (!item || typeof item.id !== "string" || !/^[a-f0-9]{32}$/.test(item.id) ||
            !originHosts.test(item.origin) || !validLocator(item.locator) ||
            (item.fileName !== "" && (typeof item.fileName !== "string" || !mediaName.test(item.fileName))) ||
            typeof item.taskId !== "string" || item.taskId.length > 128) continue;
        if (jobs.has(item.id) || jobs.size >= 512) continue;
        const { peer, messageId, mediaId, kind, story } = item.locator;
        jobs.set(item.id, {
          id: item.id, origin: item.origin, fileName: item.fileName || "",
          locator: { peer, messageId, mediaId, kind, story }, state: "queued",
          // Restoration is waiting for a new receiver, not losing an existing one.
          restored: true, previousTaskId: item.taskId, recoveryAt: 0,
        });
        restored++;
      }
    }
  } catch {
    // Corrupt journal is ignored; credentials live independently in the workspace.
  }
})();
void journalReady.then(sweepOrphanTasks);
