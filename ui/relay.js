import { View, PathBuilder, div } from "gpui-kit";
import { v_flex, h_flex, Input, InputState, Button, Progress, ProgressTrack, ProgressIndicator } from "gpui-base";
import { Label } from "gpui-component";
import { call, invoke, navigate, toast, identity } from "fluxdown";
import process from "process";
import { exists, mkdir, readFile, writeFile, unlink, readdir, rename } from "fs/promises";
import { createHash } from "crypto";
import { join, dirname, basename } from "path";
import { homedir } from "os";

const RELAY_PORT = 47836;
// GPUI Shell exposes Rust's platform names; Node-compatible hosts use win32/darwin.
const WINDOWS = process.platform === "windows" || process.platform === "win32";
const HELPER_NAME = WINDOWS ? "telegram-core.exe" : "telegram-core";
const PLATFORM_LABEL = WINDOWS ? "Windows" : { linux: "Linux", macos: "macOS", darwin: "macOS" }[process.platform] || process.platform;
const ARCH_LABEL = { x86_64: "x64", aarch64: "arm64", x86: "x86", ia32: "x86" }[process.arch] || process.arch;

// GPUI's Label overrides inherited ink, but only Label exposes static text to
// Windows readers. Keep its accessible value out of layout and paint text once.
function label(text) {
  return div().relative().child(text).child(Label.new(text).absolute().inset(0).opacity(0));
}

function luminance(hex) {
  const rgb = parseInt(hex.slice(1), 16);
  const linear = byte => {
    const channel = byte / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * linear(rgb >> 16) + 0.7152 * linear((rgb >> 8) & 255) + 0.0722 * linear(rgb & 255);
}

function relayColors(theme) {
  const colors = theme.colors;
  const dark = theme.is_dark;
  const bases = [colors.background, colors.surface, colors.muted].map(luminance);
  const readable = (color, fallback) => {
    const value = luminance(color);
    return bases.every(bg => (Math.max(bg, value) + 0.05) / (Math.min(bg, value) + 0.05) >= 4.5) ? color : fallback;
  };
  const foreground = readable(colors.surface_foreground, dark ? "#ffffff" : "#101114");
  const primary = readable(colors.primary, readable(dark ? "#a6d4ff" : "#164ea5", foreground));
  return {
    ...colors, foreground, primary, ring: primary,
    muted_foreground: readable(colors.muted_foreground, readable(dark ? "#d0d7e2" : "#495361", foreground)),
    destructive: readable(colors.destructive, readable(dark ? "#ffb6b6" : "#a31826", foreground)),
    success: readable(dark ? "#89edbc" : "#15603d", foreground),
    onPrimary: luminance(primary) > 0.179 ? "#000000" : "#ffffff",
  };
}

function button(colors, id, text, variant = "secondary", disabled = false) {
  const small = variant === "ghost" || variant === "danger";
  const primary = variant === "primary";
  const ink = disabled ? colors.muted_foreground : primary ? colors.onPrimary :
    variant === "danger" ? colors.destructive : variant === "ghost" ? colors.primary : colors.foreground;
  const control = Button.new(id).accessibility_label(text).disabled(disabled)
    .h(small ? 26 : 32).px(small ? 7 : 10).items_center().justify_center().rounded(6)
    .border_1().border_color(variant === "danger" ? colors.destructive : variant === "ghost" ? colors.surface : colors.border)
    .bg(disabled ? colors.surface : primary ? colors.primary : variant === "ghost" ? colors.surface : colors.muted)
    .text_size(small ? 13 : 14).text_color(ink).child(text);
  if (disabled) return control;
  return control.cursor_pointer().hover(el => el.border_color(colors.ring))
    .active(el => el.bg(colors.background).text_color(colors.foreground))
    .focus(el => el.border_color(colors.ring));
}

function badge(colors, text, tone) {
  return label(text).rounded_full().px(10).py(4).text_size(13).bg(colors.muted).text_color(colors[tone]);
}

function resolveRoute(route) {
  if (["modeNone", "direct", "bypass"].includes(route?.reason)) return { type: "direct" };
  const match = route?.reason === "proxy" && typeof route.endpoint === "string" &&
    /^(http|socks5h?|socks4a?):\/\/(?:\[([\da-f:]+)\]|([a-z0-9.-]+)):(\d{1,5})$/i.exec(route.endpoint);
  if (!match || !Number(match[4]) || Number(match[4]) > 65535) {
    throw new Error("无法确定出口，请为 web.telegram.org 设置固定的 HTTP 或 SOCKS 代理。");
  }
  const protocol = match[1].toLowerCase();
  return { type: protocol.replace(/(?:h|a)$/, ""), addr: match[2] || match[3], port: Number(match[4]) };
}

async function proxyRoute() {
  let route;
  try {
    route = await call("daemon.config.proxyRoute", { url: "https://web.telegram.org/" });
  } catch {
    throw new Error("无法读取代理规则，请检查 FluxDown 版本和桌面连接。");
  }
  return resolveRoute(route);
}

async function downloadSettings() {
  let values;
  try {
    ({ values } = await call("daemon.config.get", {}));
  } catch {
    // Runtime stats also resolves the system Downloads folder when no override is set.
  }
  let saveDir = values?.default_save_dir;
  if (!saveDir?.trim()) {
    try {
      ({ saveDir } = await call("daemon.runtime.stats", {}));
    } catch {
      throw new Error("无法读取 FluxDown 默认下载目录，请检查桌面连接。");
    }
  }
  if (!saveDir?.trim()) throw new Error("请在 FluxDown 设置中选择默认下载目录。");
  const segments = Number(values?.default_segments ?? 0);
  const auto = Number(values?.auto_max_connections ?? 16);
  if (!values || !Number.isInteger(segments) || segments < 0 || segments > 512 ||
      !Number.isInteger(auto) || auto < 0 || auto > 128) return { saveDir, segments: 0, parallelism: 16, fallback: true };
  return { saveDir, segments, parallelism: segments || auto || 16 };
}

function jobLabel(job) {
  if (job.fileName) return job.fileName;
  const kind = { video: "视频", image: "图片", audio: "音频" }[job.locator.kind];
  return job.locator.messageId ? `${kind} · 消息 ${job.locator.messageId}` : kind;
}

const JOB_STATUS = {
  preparing: "准备中", queued: "排队中", progress: "推流中", sent: "等待落盘",
  complete: "已完成", failed: "失败", discard: "已中止",
};
const COLUMNS = { progress: 156, status: 82, speed: 92, actions: 108 };
const HISTORY_PAGE_SIZE = 50;

function sampleSpeed(job, now) {
  if (job.phase !== "progress") return false;
  const elapsed = now - job.sampleAt;
  const previous = job.speed;
  job.speed = job.sampleAt && elapsed > 0 ? Math.max(0, job.written - job.sampleBytes) * 1000 / elapsed : 0;
  job.sampleAt = now;
  job.sampleBytes = job.written;
  return previous !== job.speed;
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const index = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / (1024 ** index);
  return `${index === 0 ? Math.round(value) : value.toFixed(1)} ${units[index]}`;
}

function helperPath() {
  const url = String(import.meta.url || "");
  if (!/^file:\/\//i.test(url)) throw new Error("无法定位插件安装目录，请从本地目录安装插件。");
  const raw = decodeURIComponent(new URL(url).pathname);
  const script = WINDOWS ? raw.replace(/^\/+/, "") : raw;
  return join(dirname(dirname(script)), "bin", HELPER_NAME);
}

const STAGED_BINARY = new RegExp(`^telegram-core-[a-f0-9]{16}${WINDOWS ? "\\.exe" : ""}$`);

// Run the receiver from the data directory so uninstalling or updating the
// plugin can remove the package folder while the service is still running.
// Windows locks a running executable; Unix archives do not preserve modes,
// so the staged copy is marked executable before launch.
async function stageHelper(source, workDir) {
  const bytes = await readFile(source);
  const digest = createHash("sha256").update(bytes).digest("hex").slice(0, 16);
  const name = `telegram-core-${digest}${WINDOWS ? ".exe" : ""}`;
  const target = join(workDir, name);
  if (!(await exists(target))) {
    const temp = `${target}.${Date.now().toString(36)}.tmp`;
    try {
      await writeFile(temp, bytes);
      await rename(temp, target);
    } catch (error) {
      await unlink(temp).catch(() => {});
      if (!(await exists(target))) throw error;
    }
  }
  if (!WINDOWS) {
    const result = await process.run("chmod", ["755", target]);
    if (result.code !== 0) throw new Error(`无法设置内置服务执行权限：${(result.stderr || result.stdout).trim() || result.code}`);
  }
  // Copies held by an exiting process cannot be removed yet; try again next start.
  try {
    for (const entry of await readdir(workDir)) {
      if (entry === name || !STAGED_BINARY.test(entry)) continue;
      await unlink(join(workDir, entry)).catch(() => {});
    }
  } catch {
    // Old copies are optional cleanup and never block starting the service.
  }
  return target;
}

// Credentials and relay state live inside the host-managed workspace
// (`<data_dir>/plugins-work/<encoded-identity>/relay`): host install, reinstall
// and upgrade never touch it, while explicit uninstall removes the whole
// workspace. Staged executables and cwd stay outside it so a running or
// hard-killed process never holds a directory lock during uninstall deletion.
const ACCOUNT_FILE = "account-rust.json";
const STATE_FILES = ["dc-pool.json", "peer-cache.json", "relay-state.json", ACCOUNT_FILE];

function encodeIdentity(value) {
  let encoded = "";
  for (const byte of new TextEncoder().encode(String(value || ""))) {
    const literal = (byte >= 0x30 && byte <= 0x39) || (byte >= 0x41 && byte <= 0x5a) ||
      (byte >= 0x61 && byte <= 0x7a) || byte === 0x2d;
    encoded += literal ? String.fromCharCode(byte) : `_${byte.toString(16).padStart(2, "0")}`;
  }
  return encoded;
}

function workspaceBases(source) {
  const bases = [];
  const home = homedir();
  const pkgDir = dirname(dirname(source));
  // `<data_dir>/plugins/<identity>/bin/telegram-core(.exe)` -> `<data_dir>`.
  if (basename(dirname(pkgDir)) === "plugins") bases.push(dirname(dirname(pkgDir)));
  if (WINDOWS) {
    bases.push(join(process.env.LOCALAPPDATA || join(home, "AppData", "Local"), "FluxDown"));
    bases.push(join(process.env.APPDATA || join(home, "AppData", "Roaming"), "FluxDown"));
  } else if (process.platform === "linux") {
    bases.push(join(process.env.XDG_DATA_HOME || join(home, ".local", "share"), "fluxdown"));
  } else {
    bases.push(join(home, "Library", "Application Support", "fluxdown"));
  }
  return [...new Set(bases)];
}

async function resolveStateDir(source) {
  const probe = await invoke("workspaceProbe", {}).catch(() => null);
  const token = probe?.token;
  if (typeof token === "string" && /^[0-9a-f]{32}$/.test(token)) {
    const folder = encodeIdentity(identity());
    for (const base of workspaceBases(source)) {
      const ws = join(base, "plugins-work", folder);
      const value = await readFile(join(ws, "ws-probe"), "utf8").catch(() => null);
      if (value === token) return join(ws, "relay");
    }
  }
  throw new Error("无法确认 FluxDown 插件工作区。本地登录未更改，请重启推流服务后重试。");
}

async function moveFile(source, target) {
  try {
    await rename(source, target);
    return;
  } catch {
    // Cross-volume moves fall back to write-temp + rename.
  }
  const bytes = await readFile(source);
  const temp = `${target}.${Date.now().toString(36)}.tmp`;
  try {
    await writeFile(temp, bytes);
    await rename(temp, target);
  } catch (error) {
    await unlink(temp).catch(() => {});
    throw error;
  }
  await unlink(source);
}

async function migrateLegacyState(dirs, stateDir) {
  await mkdir(stateDir, { recursive: true });
  let archived = false;
  const account = join(stateDir, ACCOUNT_FILE);
  for (const [index, dir] of [...new Set(dirs)].entries()) {
    const legacyAccount = join(dir, ACCOUNT_FILE);
    const archive = join(stateDir, "migration-archive", `legacy-${index + 1}`);
    // Do not combine a different account's DC keys or peer index with the live session.
    const otherSession = await exists(legacyAccount) && await exists(account) &&
      await readFile(legacyAccount, "utf8") !== await readFile(account, "utf8");
    for (const name of STATE_FILES) {
      const legacy = join(dir, name);
      if (!(await exists(legacy))) continue;
      const target = join(stateDir, name);
      if (!otherSession && !(await exists(target))) {
        await moveFile(legacy, target);
        continue;
      }
      if (!otherSession && await readFile(legacy, "utf8") === await readFile(target, "utf8")) {
        await unlink(legacy);
        continue;
      }
      await mkdir(archive, { recursive: true });
      const backup = join(archive, name);
      if (!(await exists(backup))) await moveFile(legacy, backup);
      else if (await readFile(legacy, "utf8") === await readFile(backup, "utf8")) await unlink(legacy);
      else throw new Error("旧版状态与工作区中的备份冲突，原文件已保留。");
      archived = true;
    }
  }
  return archived;
}

function qrCode(matrix) {
  const rows = matrix.trim().split("\n");
  const unit = 5;
  const side = rows.length * unit;
  const path = PathBuilder.fill();
  rows.forEach((row, index) => {
    const y = index * unit;
    for (const run of row.matchAll(/1+/g)) {
      const x = run.index * unit;
      const end = x + run[0].length * unit;
      path.add_polygon([[x, y], [end, y], [end, y + unit], [x, y + unit]], true);
    }
  });
  return v_flex().bg("#ffffff").p(4 * unit).w(side + 8 * unit).h(side + 8 * unit)
    .child(window.paint_path(path.build(), "#000000").w(side).h(side));
}

export default class TelegramRelayView extends View {
  init(_props, cx) {
    this.cx = cx;
    this.status = "starting";
    this.port = 0;
    this.fallback = false;
    this.runtime = `Rust · ${PLATFORM_LABEL} ${ARCH_LABEL}`;
    this.error = "";
    this.workDir = "";
    this.child = null;
    this.generation = 0;
    this.transfers = new Map();
    this.batchRoute = null;
    this.accountAction = "";
    this.confirmReset = false;
    this.signedIn = null;
    this.accountStatus = "正在检查本机会话…";
    this.prompt = "";
    this.showDetails = false;
    this.showHash = false;
    this.focusedField = null;
    this.invalidField = null;
    this.apiId = this.loginInput("输入数字 API ID");
    this.secret = this.loginInput("输入 32 位十六进制 API Hash");
    this.password = this.loginInput("输入 Telegram 两步验证密码");
    this.secret.set_masked(true);
    this.password.set_masked(true);
    this.links = new Map();
    this.route = "按 web.telegram.org 的规则选择";
    this.syncing = false;
    this.leaseMayBeActive = false;
    this.jobs = new Map();
    this.historyPage = 0;
    this.logs = [];
    this.cacheDir = "";
    this.saveDir = "";
    this.stateDir = "";
    this.cachePathField = InputState.new({ placeholder: "读取中…" });
    this.cachePathField.on("change", (_, cx) => {
      if (this.cachePathField.value() !== this.cacheDir) {
        this.cachePathField.set_value(this.cacheDir);
        cx.notify();
      }
    });
    this.cacheStats = null;
    this.cacheBusy = false;
    this.nextCacheRefresh = 0;
    this.cleanupConfirm = "";
    this.cleanupResult = "";
    this.settingsRequest = 0;
    this.nextPathRefresh = 0;
    this.pendingRestart = 0;
    this.restartDeadline = 0;
    this.appendLog("正在初始化内置 Rust 下载服务…");
    this.startRelay();
    this.heartbeatTask = cx.timer.every(1000, () => {
      const now = Date.now();
      let changed = false;
      for (const job of this.transfers.values()) {
        if (job.sampleAt && sampleSpeed(job, now)) changed = true;
        if (job.progressDirty) {
          job.progressDirty = false;
          changed = true;
        }
        if (job.retryAt) {
          const seconds = Math.max(0, Math.ceil((job.retryAt - now) / 1000));
          if (job.waitSeconds !== seconds) changed = true;
          job.waitSeconds = seconds;
          if (!seconds) job.retryAt = 0;
        }
      }
      if (changed) cx.notify();
      if (this.pendingRestart && now >= this.restartDeadline) {
        this.pendingRestart = 0;
        this.startRelay();
        cx.notify();
      }
      if (this.status === "running") {
        if (now >= this.nextPathRefresh) void this.refreshCache();
        else if (this.nextCacheRefresh === 0 || (this.transfers.size && now >= this.nextCacheRefresh)) this.requestCache(false);
      }
      if (this.status === "running" || this.leaseMayBeActive) void this.reportState();
    });
  }

  appendLog(line) {
    const stamp = new Date().toTimeString().slice(0, 8);
    this.logs.unshift(`[${stamp}] ${line}`);
    if (this.logs.length > 12) this.logs.length = 12;
  }

  loginInput(placeholder) {
    const field = InputState.new({ placeholder });
    field.on("focus", (_, cx) => {
      this.focusedField = field;
      cx.notify();
    });
    field.on("blur", (_, cx) => {
      if (this.focusedField === field) this.focusedField = null;
      cx.notify();
    });
    field.on("change", (_, cx) => {
      if (this.invalidField === field) {
        this.invalidField = null;
        cx.notify();
      }
    });
    return field;
  }

  clearPrompt() {
    this.prompt = "";
    this.matrix = "";
    this.focusedField = null;
    this.invalidField = null;
    this.showHash = false;
    this.secret.set_masked(true);
    this.password.set_value("");
    this.secret.set_value("");
    this.apiId.set_value("");
  }

  send(command) {
    if (command.action === "cancel") this.nextCacheRefresh = 0;
    if (!this.child || this.child.killed) return;
    try {
      this.child.write(JSON.stringify(command) + "\n");
    } catch {
      // Broken pipe before exit event; child.on("exit") reports the failure.
    }
  }

  forget(id) {
    this.transfers.delete(id);
    if (!this.transfers.size) this.batchRoute = null;
    this.links.get(id)?.release();
    this.links.delete(id);
  }

  async reportState() {
    const port = this.status === "running" ? this.port : 0;
    if (this.syncing || (!port && !this.leaseMayBeActive)) return;
    this.syncing = true;
    const gen = this.generation;
    const child = this.child;
    // Even if the reply is lost, the coordinator may have received the lease.
    if (port) this.leaseMayBeActive = true;
    try {
      const running = Array.from(this.transfers, ([id, job]) => ({ id, written: job.written }));
      const result = await invoke("syncReceiver", {
        port, running, available: !this.accountAction,
      });
      if (!port && result && !result.error) this.leaseMayBeActive = false;
      if (gen !== this.generation || child !== this.child) return;
      let changed = false;
      this.syncLost = false;
      for (const id of result.delivered) {
        this.send({ action: "cancel", id });
        const job = this.jobs.get(id);
        if (job) job.phase = "complete";
        changed = true;
      }
      for (const id of result.cancel) {
        const job = this.jobs.get(id);
        this.send({ action: "cancel", id });
        this.forget(id);
        if (job) job.phase = "discard";
        changed = true;
      }
      const queued = result.queued.length ? new Set(result.queued.map(job => job.id)) : null;
      for (const [id, job] of this.jobs) {
        if (job.phase === "queued" && !job.busy && !job.retrying && !queued?.has(id) &&
            !result.start.some(item => item.id === id)) {
          job.phase = "discard";
          changed = true;
        }
      }
      for (const job of result.queued) {
        if (this.jobs.has(job.id)) continue;
        this.jobs.set(job.id, { id: job.id, fileName: jobLabel(job), written: 0, phase: "queued" });
        changed = true;
      }
      for (const job of result.start) {
        const previous = this.jobs.get(job.id);
        if (previous?.busy) continue;
        const transfer = { id: job.id, written: 0, size: 0, speed: 0, sampleAt: 0, fileName: jobLabel(job), phase: "preparing" };
        this.transfers.set(job.id, transfer);
        this.jobs.delete(job.id);
        this.jobs.set(job.id, transfer);
        changed = true;
        void this.submit({ id: job.id, locator: job.locator, action: "download" });
      }
      for (const [id, job] of this.jobs) {
        if (this.jobs.size <= 10) break;
        if (!this.transfers.has(id) && !job.busy && !job.confirm && ["complete", "discard"].includes(job.phase)) {
          this.jobs.delete(id);
          changed = true;
        }
      }
      if (changed) this.cx.notify();
    } catch {
      if (gen === this.generation && child === this.child && this.transfers.size) {
        if (!this.syncLost) {
          this.appendLog("与 FluxDown 的任务同步中断，正在重连…");
          this.syncLost = true;
          this.cx.notify();
        }
      }
    } finally {
      this.syncing = false;
    }
  }

  reset() {
    for (const id of this.transfers.keys()) this.forget(id);
    this.jobs.clear();
    this.historyPage = 0;
    this.clearPrompt();
    this.settingsRequest++;
    this.cacheDir = "";
    this.saveDir = "";
    this.cachePathField.set_value("");
    this.cacheStats = null;
    this.cacheBusy = false;
    this.syncLost = false;
    this.cleanupConfirm = "";
    this.cleanupResult = "";
    this.confirmReset = false;
    this.accountAction = "";
    this.signedIn = null;
    this.accountStatus = "未连接";
    this.port = 0;
    this.fallback = false;
    this.pendingRestart = 0;
    this.restartDeadline = 0;
  }

  failService(message) {
    const child = this.child;
    this.child = null;
    this.reset();
    this.status = "error";
    this.error = message;
    this.appendLog(message);
    child?.kill();
    void this.reportState();
    this.cx.notify();
  }

  async readSettings() {
    const request = ++this.settingsRequest;
    this.nextPathRefresh = Date.now() + 30000;
    try {
      const settings = await downloadSettings();
      if (request === this.settingsRequest) {
        this.saveDir = settings.saveDir;
        this.cacheDir = join(settings.saveDir, ".fluxdown-telegram-cache");
        this.cachePathField.set_value(this.cacheDir);
      }
      return settings;
    } catch (error) {
      if (request === this.settingsRequest) {
        this.saveDir = "";
        this.cacheDir = String(error.message || error);
        this.cachePathField.set_value(this.cacheDir);
      }
      throw error;
    }
  }

  requestCache(clear) {
    if (this.status !== "running" || this.cacheBusy) return;
    try {
      this.send({ action: "cache", id: "cache", clear, ...(this.saveDir ? { save_dir: this.saveDir } : {}) });
      this.nextCacheRefresh = Date.now() + 3000;
      this.cacheBusy = clear;
    } catch {
      this.cleanupResult = "无法读取缓存，请检查推流服务。";
      this.cx.notify();
    }
  }

  async refreshCache() {
    const previous = this.cacheDir;
    const gen = this.generation;
    // readSettings also puts directory errors inline, without interrupting login.
    try { await this.readSettings(); } catch { /* displayed in cacheDir */ }
    if (gen !== this.generation) return;
    this.requestCache(false);
    if (this.cacheDir !== previous) this.cx.notify();
  }

  downloadRoute() {
    if (!this.batchRoute) {
      const pending = proxyRoute().catch(error => {
        if (this.batchRoute === pending) this.batchRoute = null;
        throw error;
      });
      // Keep the promise, even after it resolves, until the last transfer leaves.
      this.batchRoute = pending;
    }
    return this.batchRoute;
  }

  async submit(command) {
    const gen = this.generation;
    const transfer = this.transfers.get(command.id);
    const isDownload = command.action === "download";
    try {
      if (isDownload) {
        const settings = await this.readSettings();
        if (this.transfers.get(command.id) !== transfer || transfer.busy) return;
        transfer.segments = settings.segments;
        command.parallelism = settings.parallelism;
        command.save_dir = settings.saveDir;
        if (settings.fallback) this.appendLog("无法读取桌面下载线程设置，本次使用自动模式。");
      }
      if (gen !== this.generation || this.status !== "running" ||
          (transfer && (this.transfers.get(command.id) !== transfer || transfer.busy))) return;
      this.route = "无法确定出口";
      const selected = await (isDownload ? this.downloadRoute() : proxyRoute());
      if (gen !== this.generation || this.status !== "running" ||
          (transfer && (this.transfers.get(command.id) !== transfer || transfer.busy))) return;
      this.route = selected.type === "direct" ? "直连（按桌面规则）" : `${selected.type.toUpperCase()} · ${selected.addr}:${selected.port}`;
      this.send({ ...command, route: selected });
    } catch (error) {
      if (gen !== this.generation || (transfer && this.transfers.get(command.id) !== transfer)) return;
      await this.handleClient({ id: command.id, type: "failed", message: String(error.message || error) });
    }
    this.cx.notify();
  }

  async handleClient(msg) {
    const { id, type, message } = msg;
    if (type === "listening") {
      this.port = msg.port;
      this.fallback = msg.port !== RELAY_PORT;
      this.status = "running";
      this.signedIn = msg.saved ? null : false;
      this.accountStatus = "未登录";
      if (msg.saved) this.accountCommand("check");
      this.appendLog(`Rust 服务已就绪 · 127.0.0.1:${this.port}`);
      void this.refreshCache();
      void this.reportState();
      return;
    }
    if (type === "cache") {
      const prev = this.cacheStats;
      if (!msg.cleared && prev && prev.bytes === msg.stats.bytes && prev.files === msg.stats.files &&
          prev.reclaimable === msg.stats.reclaimable) return false;
      this.cacheStats = msg.stats;
      if (msg.cleared) {
        this.cacheBusy = false;
        this.cleanupResult = msg.stats.removedFiles
          ? `已清理 ${msg.stats.removedFiles} 个缓存文件（${formatBytes(msg.stats.removed)}）。`
          : "没有可清理的缓存。";
      }
      return;
    }
    if (type === "error") return this.failService(message);
    if (message) {
      this.appendLog(message);
      if (id !== "check") toast("error", message);
    }
    if (id === "login" || id === "logout" || id === "reset" || id === "check") {
      if (id !== this.accountAction) return;
      if (["credentials", "qr", "password"].includes(type)) {
        this.prompt = type;
        this.matrix = msg.rows || "";
        this.accountStatus = { credentials: "填写应用信息", qr: "等待手机扫码", password: "等待两步验证" }[type];
        return;
      }
      this.clearPrompt();
      this.accountAction = "";
      if (type === "done") {
        this.signedIn = id === "login" || id === "check";
        this.accountStatus = this.signedIn ? "已登录" : id === "reset" ? "已重置，请重新登录" : "未登录";
      } else {
        if (id === "check") this.signedIn = msg.expired ? false : null;
        this.accountStatus = message || (this.signedIn ? "已登录" : "未登录");
      }
      return;
    }
    if (msg.expired) {
      this.signedIn = false;
      this.accountStatus = message || "登录已失效，请重新登录。";
    }
    const job = this.transfers.get(id);
    if (type === "cancelled") this.nextCacheRefresh = 0;
    if (!job || type === "cancelled") return false;
    if (type === "throttled") {
      // Several chunks can see the same deadline. Keep the job active and
      // the countdown local: the engine still owns the original task.
      const now = Date.now();
      const retryAt = now + msg.seconds * 1000;
      if (job.retryAt && retryAt < job.retryAt + 1000) return false;
      if (!job.throttleLoggedAt || now - job.throttleLoggedAt >= 60000) {
        this.appendLog(`Telegram 限流 · ${job.fileName} · 等待 ${msg.seconds} 秒后自动重试`);
        job.throttleLoggedAt = now;
      }
      job.retryAt = retryAt;
      job.waitSeconds = msg.seconds;
      return;
    }
    const child = this.child;
    if (type === "progress") {
      job.written = msg.written;
      // A resumed transfer's first report includes bytes already on disk.
      if (!job.sampleAt) sampleSpeed(job, Date.now());
      job.progressDirty = true;
      return false;
    }
    if (type === "ready") {
      job.retryAt = 0;
      job.waitSeconds = 0;
      Object.assign(job, { fileName: msg.fileName, size: msg.size, written: msg.written || 0, phase: "progress", parallelism: msg.parallelism });
      this.signedIn = true;
      this.accountStatus = "已登录";
      this.appendLog(job.written > 0
        ? `继续推流 ${job.fileName} · 已保存 ${formatBytes(job.written)} / ${formatBytes(job.size)}`
        : `开始推流 ${job.fileName} · ${formatBytes(job.size)}`);
    } else if (type === "link") {
      this.links.set(id, InputState.new({ placeholder: "https://t.me/…" }));
    } else {
      job.phase = type === "done" ? "sent" : type === "failed" ? "failed" : "discard";
      if (type === "done") this.appendLog(`推流完成 ${job.fileName} · ${formatBytes(job.written)}`);
    }
    try {
      const result = await invoke("updateMedia", { id, type, port: this.port, key: msg.key, size: msg.size, fileName: msg.fileName, segments: job.segments });
      if (child !== this.child || this.transfers.get(id) !== job || job.busy) return;
      if (result?.requeued) {
        job.phase = "queued";
        this.send({ action: "cancel", id });
        this.forget(id);
        this.appendLog("已达到 FluxDown 创建任务频率上限，稍后自动继续。");
        return;
      }
      if (type === "ready" && result?.error) {
        job.phase = "failed";
        this.send({ action: "cancel", id });
        this.forget(id);
        return;
      }
      if (type === "ready" || (type === "link" && result?.error)) {
        this.send({ action: result?.taskId ? "accept" : "cancel", id });
      }
    } catch {
      if (child === this.child && this.transfers.get(id) === job) this.failService("任务状态更新失败，请重启服务。");
    } finally {
      if (child === this.child && this.transfers.get(id) === job && type !== "ready" && type !== "link") {
        this.forget(id);
        this.requestCache(false);
      }
    }
  }

  accountCommand(action) {
    if (this.accountAction || this.transfers.size || this.status !== "running") {
      toast("warning", "请等待推流服务就绪且当前任务结束。");
      return;
    }
    this.confirmReset = false;
    this.accountAction = action;
    if (action === "reset") {
      this.accountStatus = "正在重置本地登录状态…";
      this.send({ action, id: action });
      return;
    }
    this.accountStatus = action === "check" ? "正在验证登录状态…" : action === "login" ? "正在连接…" : "正在退出…";
    void this.submit({ action, id: action });
  }

  submitLogin() {
    this.invalidField = null;
    if (this.prompt === "credentials") {
      const id = this.apiId.value().trim();
      const hash = this.secret.value().trim();
      if (!/^[1-9]\d{0,9}$/.test(id) || Number(id) > 2147483647) this.invalidField = this.apiId;
      else if (!/^[a-f0-9]{32}$/i.test(hash)) this.invalidField = this.secret;
      if (!this.invalidField) this.send({ action: "credentials", id: "login", api_id: Number(id), hash });
    } else if (this.prompt === "password") {
      const value = this.password.value();
      if (!value) this.invalidField = this.password;
      else this.send({ action: "password", id: "login", value });
    } else return;
    if (this.invalidField) {
      this.cx.notify();
      return;
    }
    this.clearPrompt();
    this.accountStatus = "等待 Telegram 响应…";
    this.cx.notify();
  }

  startRelay() {
    const gen = ++this.generation;
    this.status = "starting";
    this.error = "";
    void this.reportState();
    this.cx.spawn(async cx => {
      try {
        const source = helperPath();
        if (!(await exists(source))) throw new Error(`安装包缺少 bin/${HELPER_NAME}，请重新安装完整插件。`);
        this.workDir = process.dataDir ? join(process.dataDir, "telegram-relay") : join(homedir(), ".fluxdown-telegram-relay");
        await mkdir(this.workDir, { recursive: true });
        if (gen !== this.generation) return;
        let command, stateDir;
        try {
          [command, stateDir] = await Promise.all([
            stageHelper(source, this.workDir),
            resolveStateDir(source),
          ]);
        } catch (error) {
          throw new Error(`无法准备内置 Rust 服务：${error.message || error}`);
        }
        if (gen !== this.generation) return;
        try {
          const archived = await migrateLegacyState([
            join(this.workDir, "state"), this.workDir, join(homedir(), ".fluxdown-telegram-relay"),
          ], stateDir);
          if (archived && gen === this.generation) this.appendLog("不同的旧版状态已备份到插件工作区，现有登录未覆盖。");
        } catch (error) {
          throw new Error(`无法迁移本地会话数据：${error.message || error}`);
        }
        if (gen !== this.generation) return;
        this.stateDir = stateDir;
        const child = process.spawn(command, ["--state-dir", stateDir], { cwd: this.workDir, stdin: "pipe", lines: true });
        this.child = child;
        child.on("stdout", (line, eventCx) => {
          if (child !== this.child) return;
          let msg;
          try { msg = JSON.parse(line); } catch { return this.failService("Rust 服务返回了无效消息。"); }
          void this.handleClient(msg).then(changed => {
            if (changed !== false && child === this.child) eventCx.notify();
          }, () => {
            if (child === this.child) this.failService("处理推流服务消息失败，请重启服务。");
          });
        });
        child.on("exit", result => {
          if (child !== this.child) return;
          this.child = null;
          this.failService(`Rust 服务已退出（${result.error || result.code}），请重启服务。`);
        });
      } catch (error) {
        if (gen === this.generation) this.failService(String(error.message || error));
      }
      cx.notify();
    });
  }

  restartRelay() {
    const previous = this.child;
    this.child = null;
    this.reset();
    this.status = "starting";
    this.error = "";
    const gen = ++this.generation;
    void this.reportState();
    this.cx.notify();
    const begin = () => {
      if (this.pendingRestart !== gen) return;
      this.pendingRestart = 0;
      this.startRelay();
      this.cx.notify();
    };
    if (!previous) {
      begin();
      return;
    }
    // Let the old helper flush its saved progress before the replacement starts.
    this.pendingRestart = gen;
    this.restartDeadline = Date.now() + 3000;
    previous.on("exit", begin);
    try { previous.end(); } catch { begin(); }
  }

  statusBadge() {
    if (this.status === "running") return { tone: "success", text: "运行中" };
    if (this.status === "starting") return { tone: "primary", text: "启动中" };
    if (this.status === "error") return { tone: "destructive", text: "异常" };
    return { tone: "foreground", text: "已停止" };
  }

  infoRow(colors, name, value) {
    return h_flex()
      .gap(12)
      .items_center()
      .child(label(name).w(110).text_color(colors.muted_foreground))
      .child(label(value).flex_1().min_w_0());
  }

  async retryJob(job) {
    if (this.transfers.has(job.id) || job.phase !== "failed") return;
    job.phase = "queued";
    job.retrying = true;
    try {
      const result = await invoke("retryMedia", { id: job.id, port: this.port });
      if (this.jobs.get(job.id) !== job) return;
      if (result?.error === "limited") {
        job.phase = "failed";
        toast("warning", "推流队列已满，请稍后重试。");
      } else if (result?.state !== "queued") {
        job.phase = "discard";
        toast("warning", "任务记录已失效，请在 Telegram 网页重新选择媒体。");
      }
    } catch {
      if (this.jobs.get(job.id) !== job) return;
      job.phase = "failed";
      toast("error", "无法重新提交，请检查桌面连接后重试。");
    } finally {
      job.retrying = false;
    }
    this.cx.notify();
  }

  async stopJob(job, remove) {
    if (!job) return;
    const { id } = job;
    if (job.busy || this.jobs.get(id) !== job) return;
    job.busy = true;
    job.confirm = false;
    this.cx.notify();
    try {
      const result = await invoke("stopMedia", { id, remove, port: this.port });
      if (this.jobs.get(id) !== job) return;
      if (result?.error === "complete") {
        job.phase = "complete";
        return;
      }
      if (!result?.ok && !["expired", "remove"].includes(result?.error)) throw new Error();
      this.send({ action: "cancel", id });
      this.forget(id);
      job.phase = "discard";
      if (result?.error === "remove") return;
      if (remove) this.jobs.delete(id);
      this.appendLog(`${remove ? "已删除" : "已中止"} ${job.fileName} · 已请求清理缓存`);
    } catch {
      if (this.transfers.get(id) === job) {
        this.send({ action: "cancel", id });
        this.forget(id);
        job.phase = "discard";
      }
      toast("error", "无法同步任务操作，请检查桌面连接后重试删除。");
    } finally {
      job.busy = false;
      this.cx.notify();
    }
  }

  canClearRecord(job) {
    return !job.busy && !this.transfers.has(job.id) && ["complete", "failed", "discard"].includes(job.phase);
  }

  cleanupPanel(colors) {
    const stats = this.cacheStats;
    let ended = 0;
    for (const job of this.jobs.values()) if (this.canClearRecord(job)) ended++;
    const panel = v_flex().w_full().flex_shrink_0().gap(8).p(12).bg(colors.surface)
      .border_1().border_color(colors.border).rounded(8);
    const title = h_flex().w_full().items_center().gap(8)
      .child(label("下载清理").font_weight(600).text_size(15).flex_1());
    if (this.status === "running") title.child(button(colors, "cache-refresh", "刷新", "ghost")
      .on_click(() => void this.refreshCache()));
    panel.child(title);
    if (this.status !== "running") return panel.child(label("推流服务就绪后可查看缓存。").text_color(colors.muted_foreground));
    panel.child(h_flex().w_full().min_w_0().items_center().gap(8)
      .child(label("新任务缓存目录").text_size(13).text_color(colors.muted_foreground).flex_shrink_0())
      .child(Input.new(this.cachePathField).accessibility_label("新任务缓存目录")
        .flex_1().min_w_0().h(34).px(10).items_center().rounded(6)
        .border_1().border_color(colors.border).bg(colors.background)
        .text_color(colors.foreground).text_size(13)));
    const tags = h_flex().items_center().gap(6).flex_wrap().flex_1().min_w_0();
    if (stats) {
      tags.child(badge(colors, `缓存文件 ${stats.files}`, "foreground"))
        .child(badge(colors, `已缓存 ${formatBytes(stats.bytes)}`, "primary"))
        .child(badge(colors, `可清理 ${formatBytes(stats.reclaimable)}`, "foreground"));
    } else {
      tags.child(badge(colors, "正在统计缓存…", "foreground"));
    }
    const actions = h_flex().items_center().justify_end().gap(8).flex_shrink_0();
    if (this.cleanupConfirm) {
      const clear = this.cleanupConfirm === "cache";
      panel.child(label(clear ? "清理未占用的续传缓存和超过 30 分钟的孤儿分块？失败任务重试时可能需要重新下载。" :
        "清除已完成、失败和已中止的推流记录？保留 FluxDown 任务、缓存和下载文件。").text_size(13));
      actions.child(button(colors, "cleanup-cancel", "取消").on_click(() => {
        this.cleanupConfirm = "";
        this.cx.notify();
      })).child(button(colors, "cleanup-confirm", clear ? "确认清理缓存" : "确认清除记录", "danger").on_click(() => {
        this.cleanupConfirm = "";
        if (clear) this.requestCache(true);
        else {
          let count = 0;
          for (const job of this.jobs.values()) {
            if (this.canClearRecord(job)) {
              this.jobs.delete(job.id);
              count++;
            }
          }
          this.cleanupResult = `已清除 ${count} 条推流记录。`;
        }
        this.cx.notify();
      }));
    } else {
      const confirm = kind => {
        this.cleanupResult = "";
        this.cleanupConfirm = kind;
        this.cx.notify();
      };
      actions.child(button(colors, "clear-cache", this.cacheBusy ? "清理中…" : "清理缓存", "secondary", this.cacheBusy)
        .on_click(() => confirm("cache")))
        .child(button(colors, "clear-history", `清除已结束记录 (${ended})`, "secondary", this.cacheBusy || !ended)
          .on_click(() => confirm("history")));
    }
    panel.child(h_flex().w_full().items_center().justify_between().gap(8)
      .child(tags).child(actions));
    if (this.cleanupResult) {
      panel.child(label(this.cleanupResult).text_size(12).text_color(colors.muted_foreground));
    }
    return panel;
  }

  jobActions(colors, job) {
    const { id, phase } = job;
    const actions = h_flex().items_center().justify_end().gap(4).flex_shrink_0();
    if (job.busy) return actions.child(label("正在清理…").text_size(12));
    if (job.confirm) {
      return actions.child(button(colors, `keep-${id}`, "取消", "ghost").on_click(() => {
        job.confirm = false;
        this.cx.notify();
      })).child(button(colors, `confirm-${id}`, "确认删除", "danger").on_click(() => void this.stopJob(job, true)));
    }
    if (phase === "failed") {
      actions.child(button(colors, `retry-${id}`, "重试", "ghost").on_click(() => void this.retryJob(job)));
    } else if (!["complete", "discard"].includes(phase)) {
      actions.child(button(colors, `stop-${id}`, "中止", "ghost")
        .tooltip("中止推流并清理缓存").on_click(() => void this.stopJob(job, false)));
    }
    return actions.child(button(colors, `delete-${id}`, "删除", "ghost").on_click(() => {
      job.confirm = true;
      this.cx.notify();
    }));
  }

  jobHeader(colors) {
    const heading = text => label(text).text_size(12).text_color(colors.muted_foreground);
    return h_flex().w_full().items_center().px(12).h(32).gap(12).bg(colors.muted)
      .child(heading("文件名 / 大小").flex_1().min_w_0())
      .child(heading("推流进度").w(COLUMNS.progress))
      .child(heading("状态").w(COLUMNS.status))
      .child(h_flex().w(COLUMNS.speed).justify_end().child(heading("推流速度")))
      .child(h_flex().w(COLUMNS.actions).justify_end().child(heading("操作")));
  }

  jobProgress(colors, job, narrow) {
    const cell = h_flex().min_w_0().items_center().gap(8);
    if (narrow) cell.flex_1();
    else cell.w(COLUMNS.progress);
    if (!job.size || job.phase === "complete") return cell;
    const percent = Math.min(100, Math.floor(job.written * 100 / job.size));
    return cell.child(Progress.new(`progress-${job.id}`).value(percent).flex_1().min_w_0()
      .accessibility_label(`${job.fileName} 推流进度`)
      .child(ProgressTrack.new().w_full().h(6).rounded(3).bg(colors.border)
        .child(ProgressIndicator.new().w(`${percent}%`).h(6).rounded(3).bg(colors.primary))))
      .child(h_flex().w(38).justify_end().child(label(`${percent}%`).text_size(12).text_color(colors.muted_foreground)));
  }

  renderJobRow(colors, job, narrow) {
    const { id, phase } = job;
    const active = phase === "progress";
    const muted = colors.muted_foreground;
    const stateColor = phase === "failed" ? colors.destructive : active ? colors.primary :
      phase === "complete" ? colors.foreground : muted;
    const waiting = job.waitSeconds && (active || phase === "preparing");
    const statusText = waiting ? `限流 ${job.waitSeconds} 秒` : this.links.has(id) ? "等待链接" : JOB_STATUS[phase];
    const status = label(statusText).text_size(13).text_color(stateColor);
    const speed = label(active && job.speed > 0 ? `${formatBytes(job.speed)}/s` : "—")
      .text_size(12).text_color(active ? colors.foreground : muted);
    const row = v_flex().id(`job-${id}`).w_full().min_w_0().flex_shrink_0().gap(6).px(12).py(9)
      .border_t_1().border_color(colors.border).hover(el => el.bg(colors.muted));
    const file = v_flex().id(`file-${id}`).flex_1().min_w_0().gap(2).tooltip(job.fileName)
      .child(label(job.fileName).w_full().truncate().text_ellipsis_middle().text_size(14).text_color(colors.foreground));
    if (job.size) {
      const size = phase === "complete" ? formatBytes(job.size) : `${formatBytes(job.written)} / ${formatBytes(job.size)}`;
      const threads = active && job.parallelism ? `桌面 ${job.segments || "自动"} · 取数上限 ${job.parallelism}` : "";
      const meta = h_flex().w_full().flex_wrap().gap(8).child(label(size).text_size(12).text_color(muted));
      if (threads) meta.child(label(threads).text_size(12).text_color(muted));
      file.child(meta);
    }
    const line = h_flex().w_full().items_center().gap(12).child(file);
    const actions = this.jobActions(colors, job);
    const confirming = job.confirm && !job.busy;
    if (narrow) {
      row.child(line.child(status.flex_shrink_0()));
      const detail = h_flex().w_full().items_center().justify_end().gap(8);
      const hasProgress = job.size && phase !== "complete";
      if (hasProgress) detail.child(this.jobProgress(colors, job, true));
      if (active) detail.child(speed.flex_shrink_0());
      if (!confirming) detail.child(actions);
      if (hasProgress || !confirming) row.child(detail);
    } else {
      const tools = h_flex().w(COLUMNS.actions).justify_end();
      if (!confirming) tools.child(actions);
      row.child(line.child(this.jobProgress(colors, job, false)).child(status.w(COLUMNS.status))
        .child(h_flex().w(COLUMNS.speed).justify_end().child(speed)).child(tools));
    }
    if (confirming) {
      row.child(h_flex().w_full().flex_wrap().items_center().justify_between().gap(8)
        .child(label("删除推流和下载任务并清理缓存？已下载的文件会保留。").text_size(13))
        .child(actions));
    }
    return row;
  }

  inputBox(colors, field, label) {
    const border = this.invalidField === field ? colors.destructive :
      this.focusedField === field ? colors.ring : colors.muted_foreground;
    return Input.new(field).accessibility_label(label).w_full().min_w_0().h(44).flex_shrink_0()
      .px(12).items_center().rounded(7).border_2().border_color(border)
      .bg(colors.background).text_color(colors.foreground).text_size(15);
  }

  loginField(colors, field, name, error) {
    const heading = h_flex().w_full().items_center().justify_between().gap(8)
      .child(label(name).font_weight(600).text_color(colors.foreground));
    if (field === this.secret) {
      heading.child(button(colors, "telegram-show-hash", this.showHash ? "隐藏 Hash" : "显示 Hash")
        .on_click(() => {
          this.showHash = !this.showHash;
          this.secret.set_masked(!this.showHash);
          this.cx.notify();
        }));
    }
    const row = v_flex().w_full().flex_shrink_0().gap(6).child(heading)
      .child(this.inputBox(colors, field, name));
    if (this.invalidField === field) row.child(label(error).text_color(colors.destructive));
    return row;
  }

  loginPanel(colors) {
    const panel = v_flex().w_full().max_w(600).flex_shrink_0().gap(14).p(18)
      .bg(colors.surface).border_1().border_color(colors.border).rounded(10);
    const actions = h_flex().flex_wrap().gap(8);
    const title = { credentials: "填写应用信息", qr: "扫码登录", password: "两步验证" };
    panel.child(label(title[this.prompt]).font_weight(600).text_size(17));
    if (this.prompt === "qr") {
      panel.child(label("打开手机 Telegram 的「设置 → 设备」扫码。二维码会自动刷新，请勿分享。"))
        .child(qrCode(this.matrix));
    } else {
      const credentials = this.prompt === "credentials";
      if (credentials) {
        panel.child(label("在 my.telegram.org/apps 获取以下两项。"))
          .child(this.loginField(colors, this.apiId, "API ID", "请输入 1 到 2147483647 之间的整数。"))
          .child(this.loginField(colors, this.secret, "API Hash", "请输入 32 位字符，仅限数字和字母 A–F。"));
      } else {
        panel.child(this.loginField(colors, this.password, "两步验证密码", "请输入 Telegram 两步验证密码。"));
      }
      actions.child(button(colors, "telegram-submit", credentials ? "获取二维码" : "验证密码", "primary")
        .on_click(() => this.submitLogin()));
    }
    actions.child(button(colors, "telegram-cancel", "取消登录")
      .on_click(() => {
        this.clearPrompt();
        this.send({ action: "cancel", id: "login" });
        this.cx.notify();
      }));
    return panel.child(actions);
  }

  render(cx) {
    const theme = cx.theme();
    if (this.themeSnapshot !== theme) {
      this.themeSnapshot = theme;
      this.colors = relayColors(theme);
    }
    const colors = this.colors;
    const service = this.statusBadge();

    const root = v_flex()
      .size_full()
      .gap(14)
      .p(16)
      .bg(colors.background).text_color(colors.foreground)
      .overflow_y_scroll();

    root.child(
      h_flex()
        .w_full().flex_wrap().flex_shrink_0()
        .items_center()
        .justify_between()
        .gap(12)
        .child(label("Telegram 推流").text_size(19).font_weight(600).flex_1().min_w(130))
        .child(badge(colors, this.accountAction === "check" ? "验证登录中" : this.signedIn ? "Telegram 已登录" :
          this.signedIn === false ? "Telegram 未登录" : "Telegram 待验证", this.signedIn ? "success" : "foreground"))
        .child(badge(colors, `服务${service.text}`, service.tone))
    );

    if (this.prompt) return root.child(this.loginPanel(colors));

    const listenText =
      this.status === "running" && this.port > 0
        ? this.fallback
          ? `http://127.0.0.1:${this.port}（默认 ${RELAY_PORT} 不可用，已自动切换）`
          : `http://127.0.0.1:${this.port}`
        : this.status === "starting"
          ? `正在绑定 127.0.0.1:${RELAY_PORT}（占用时自动切换备用端口）…`
          : "未监听";

    const summary = v_flex().flex_shrink_0()
        .w_full()
        .gap(8)
        .p(14)
        .bg(colors.surface)
        .border_1()
        .border_color(colors.border)
        .rounded(8)
        .child(this.infoRow(colors, "最近出口", this.route));
    if (!this.signedIn || this.accountAction) summary.child(this.infoRow(colors, "登录状态", this.accountStatus));
    if (this.showDetails) {
      summary.child(this.infoRow(colors, "监听地址", listenText))
        .child(this.infoRow(colors, "当前运行时", this.runtime))
        .child(this.infoRow(colors, "数据目录", this.workDir || "准备中…"))
        .child(this.infoRow(colors, "状态目录", this.stateDir || "准备中…"));
    }
    const checking = this.accountAction === "login" || this.accountAction === "check";
    const accountButtons = h_flex().flex_wrap().gap(8)
      .child(button(colors, "telegram-login", checking ? "正在连接…" : this.signedIn ? "刷新登录状态" : "登录 Telegram", "primary", checking)
        .on_click(() => this.accountCommand(this.signedIn ? "check" : "login")));
    const loggingOut = this.accountAction === "logout";
    if (this.signedIn) accountButtons.child(button(colors, "telegram-logout", loggingOut ? "正在退出…" : "退出登录", "secondary", loggingOut)
      .on_click(() => this.accountCommand("logout")));
    accountButtons.child(button(colors, "telegram-details", this.showDetails ? "收起详情" : "服务详情")
      .on_click(() => {
        this.showDetails = !this.showDetails;
        this.confirmReset = false;
        this.cx.notify();
      }));
    if (this.showDetails) {
      accountButtons.child(button(colors, "telegram-reset", "重置本地登录状态", "secondary", this.accountAction === "reset")
        .on_click(() => {
          this.confirmReset = true;
          this.cx.notify();
        }));
    }
    accountButtons.child(button(colors, "restart-relay", this.status === "starting" ? "启动中…" : "重启服务", "secondary", this.status === "starting")
      .on_click(() => this.restartRelay()));
    root.child(summary.child(accountButtons));

    if (this.confirmReset) {
      root.child(v_flex().gap(8).p(14).bg(colors.surface).rounded(8)
        .child(label("仅删除本机登录文件，需要重新扫码。若要撤销旧会话，请在 Telegram 的「设备」中操作。"))
        .child(h_flex().gap(8)
          .child(button(colors, "reset-cancel", "取消").on_click(() => {
            this.confirmReset = false;
            this.cx.notify();
          }))
          .child(button(colors, "reset-confirm", "确认删除本机登录文件", "danger")
            .on_click(() => this.accountCommand("reset")))));
    }

    for (const [id, field] of this.links) {
      root.child(v_flex().w_full().flex_shrink_0().gap(10).p(14).bg(colors.surface).rounded(8)
        .child(label(`未能自动定位 ${this.transfers.get(id).fileName}，请粘贴原消息链接`))
        .child(this.inputBox(colors, field, "原消息链接"))
        .child(h_flex().gap(8)
          .child(button(colors, `link-${id}`, "继续下载", "primary").on_click(() => {
            const value = field.value().trim();
            if (!value || value.length > 512) return toast("warning", "请输入有效的 Telegram 消息链接。");
            this.send({ action: "link", id, value });
            field.release();
            this.links.delete(id);
          }))
          .child(button(colors, `cancel-${id}`, "取消").on_click(() => void this.stopJob(this.transfers.get(id), false)))));
    }

    if (this.error) {
      root.child(
        v_flex()
          .w_full()
          .p(12)
          .bg(colors.surface)
          .border_1()
          .border_color(colors.destructive)
          .rounded(8)
          .child(label(this.error).text_color(colors.destructive))
      );
    }

    const narrow = window.viewport_size().width < 820;
    const jobsCard = v_flex().w_full().min_w_0().flex_shrink_0().bg(colors.surface)
      .border_1().border_color(colors.border).rounded(8)
      .child(h_flex().w_full().flex_wrap().items_center().gap(10).px(12).py(8)
        .child(label("推流任务").font_weight(600).text_size(15))
        .child(label(`共 ${this.jobs.size} 项 · 活跃 ${this.transfers.size} 项`).text_size(12)
          .text_color(colors.muted_foreground).flex_1().min_w(110))
        .child(button(colors, "goto-downloads", "前往下载列表", "ghost").on_click(() => {
          try {
            navigate("downloads");
          } catch (e) {
            toast("error", String(e?.message || e));
          }
        })));
    if (!this.jobs.size) {
      jobsCard.child(v_flex().w_full().items_center().py(28).gap(6).border_t_1().border_color(colors.border)
        .child(label("暂无推流任务").font_weight(600))
        .child(label("在 Telegram 网页点击媒体下载按钮，任务会显示在这里。").text_size(13).text_color(colors.muted_foreground)));
    } else {
      const otherCount = this.jobs.size - this.transfers.size;
      const pages = Math.max(1, Math.ceil(otherCount / HISTORY_PAGE_SIZE));
      const page = Math.min(this.historyPage, pages - 1);
      this.historyPage = page;
      if (pages > 1) {
        const changePage = offset => {
          this.historyPage = page + offset;
          this.cx.notify();
        };
        jobsCard.child(h_flex().w_full().flex_wrap().items_center().gap(8).px(12).py(6)
          .border_t_1().border_color(colors.border)
          .child(label(`其他任务 · 第 ${page + 1} / ${pages} 页`).text_size(12)
            .text_color(colors.muted_foreground).flex_1())
          .child(button(colors, "jobs-newer", "上一页", "ghost", page === 0).on_click(() => changePage(-1)))
          .child(button(colors, "jobs-older", "下一页", "ghost", page === pages - 1).on_click(() => changePage(1))));
      }
      if (!narrow) jobsCard.child(this.jobHeader(colors));
      const ordered = Array.from(this.jobs.values());
      const start = page * HISTORY_PAGE_SIZE;
      const end = start + HISTORY_PAGE_SIZE;
      let index = 0;
      for (let i = ordered.length - 1; i >= 0; i--) {
        const job = ordered[i];
        if (!this.transfers.has(job.id)) {
          const position = index++;
          if (position < start || position >= end) continue;
        }
        jobsCard.child(this.renderJobRow(colors, job, narrow));
      }
    }
    root.child(jobsCard).child(this.cleanupPanel(colors));

    const logsCard = v_flex()
      .w_full().flex_shrink_0()
      .gap(4)
      .p(14)
      .bg(colors.surface)
      .border_1()
      .border_color(colors.border)
      .rounded(8)
      .child(h_flex().w_full().flex_wrap().items_center().justify_between().gap(8)
        .child(label("运行日志").font_weight(600))
        .child(button(colors, "copy-logs", "复制日志", "ghost", !this.logs.length).on_click((_, eventCx) => {
          try {
            eventCx.write_to_clipboard(this.logs.join("\n"));
          } catch (error) {
            toast("error", `无法复制日志：${error.message || error}`);
            return;
          }
          toast("success", "已复制运行日志");
        })));
    for (const line of this.logs) {
      logsCard.child(label(line).text_color(colors.muted_foreground).text_size(12));
    }
    root.child(logsCard);

    return root;
  }
}
