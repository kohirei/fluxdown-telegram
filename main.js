// 网页只能提交直链或媒体标识。仅桌面端能领取请求和发布中继文件。
const pageOrigin = /^https:\/\/(?:web\.telegram\.org\/(?:a|k)|web[kz]\.telegram\.org)\//;
const telegramUrl = /^https?:\/\/(?:[a-z0-9-]+\.)*(?:telegram\.org|telesco\.pe|telegram-cdn\.org|cdn-telegram\.org|t\.me)\/[^\s\\]*$/i;
const mediaName = /^[^\x00-\x1f\x7f<>:"/\\|?*\u202a-\u202e\u2066-\u2069]{1,240}\.(?:mp4|m4v|webm|mov|mkv|ogg|oga|opus|mp3|m4a|aac|wav|jpg|jpeg|png|webp|gif|avif|heic|bmp|svg|bin)$/i;
const jobs = new Map();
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
  const { taskId } = job;
  const current = () => jobs.get(job.id) === job && job.taskId === taskId && !job.delivered &&
    (job.state === "downloading" || job.state === "sent");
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

function finish(job, state, error = "") {
  job.state = state;
  job.error = error;
  job.finished = Date.now();
  if (job.taskId && state !== "sent") return removeTask(job);
}

function prune() {
  const now = Date.now();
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
    if (!job.finished && !active()) finish(job, "failed", "relay");
    if (!job.finished) pending++;
  }
  return pending;
}

flux.rpc.handle("queueMedia", (args, ctx) => {
  const { id, locator } = args || {};
  if (!fromTelegram(ctx) || typeof id !== "string" || !/^[a-f0-9]{32}$/.test(id) || !validLocator(locator)) {
    return { error: "invalid" };
  }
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
  return { state: "queued" };
}, { page: true });

flux.rpc.handle("mediaStatus", async (args, ctx) => {
  const job = jobs.get(args?.id);
  if (!fromTelegram(ctx) || !job || job.origin !== ctx.pageUrl.split("/")[2]) return { error: "invalid" };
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
  return { state: "queued" };
});

// One desktop poll renews the receiver lease, updates progress and claims queued jobs.
flux.rpc.handle("syncReceiver", async (args, ctx) => {
  if (ctx?.caller !== "desktop" || !Number.isInteger(args?.port) || args.port < 0 || args.port > 65535 ||
      !Array.isArray(args.running) || args.running.length > 2) return { error: "invalid" };
  prune();
  port = args.port;
  heartbeat = Date.now();
  const cancel = [];
  const start = [];
  const queued = [];
  const delivered = [];
  const checks = [];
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
    if (port && !job.delivered && job.taskId && heartbeat >= job.nextCheck &&
        (job.state === "downloading" || job === oldest)) {
      job.nextCheck = heartbeat + (job.state === "sent" ? 30000 : 4000);
      checks.push(inspectTask(job));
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
    if (!port || (job.state !== "queued" && !args.running.some(item => item.id === job.id))) {
      finish(job, "failed", "relay");
    } else if (job.state === "queued" && args.available && slots > 0 &&
               start.length + args.running.length < Math.min(2, 128 - waiting)) {
      slots--;
      job.state = "preparing";
      start.push({ id: job.id, locator: job.locator, fileName: job.fileName });
    } else if (job.state === "queued") {
      queued.push({ id: job.id, fileName: job.fileName, locator: job.locator });
    }
  }
  if (checks.length) await Promise.all(checks);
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
      return { requeued: true };
    }
    if (result.error) finish(job, "failed", result.error);
    else Object.assign(job, { state: "downloading", size, taskId: result.taskId, nextCheck: Date.now() + 4000 });
    return result;
  }
  if (type === "link" && job.state === "preparing") job.state = "link";
  else if (type === "done" && job.taskId) {
    job.written = job.size;
    finish(job, "sent");
  }
  else if (type === "cancelled" || type === "failed") await finish(job, type, type === "failed" ? "desktop" : "");
  else return { error: "invalid" };
  return { ok: true };
});
