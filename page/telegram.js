// 改自 Nestor Qin 的 Telegram Media Downloader 2.0（GPL-3.0，见 LICENSE）。
// https://github.com/Neet-Nestor/Telegram-Media-Downloader/blob/main/src/tel_download.js
// 网页只选择媒体并显示任务状态。桌面端负责连接 Telegram 和下载。
(() => {
  "use strict";
  const UI_LANGUAGES = {
    en: "English", "zh-CN": "简体中文", "zh-TW": "繁體中文", ru: "Русский", my: "မြန်မာ",
  };
  const UI_MESSAGES = {
    en: {
      downloads: "Downloads", downloadsCount: "Downloads ({count})", mediaDownloads: "Media downloads",
      download: "Download to FluxDown", loadingMedia: "Media is loading", hide: "Hide", show: "Show",
      dismiss: "Dismiss download", progress: "Download progress", cancel: "Cancel", retry: "Retry",
      settings: "Settings", language: "Interface language", automatic: "Browser language",
      preparing: "Preparing", queued: "Queued on desktop", connecting: "Activating FluxDown stream",
      downloading: "Downloading on desktop", link: "Paste the message link on desktop",
      sending: "Creating FluxDown task", sent: "Sent to FluxDown",
      sentHint: "Check the task in FluxDown. You can close this page now.",
      waitingRelayHint: "Click \"Telegram 推流\" in FluxDown's left sidebar to activate streaming; download will resume automatically.",
      taskIdLabel: "Task {id}",
      failed: "Failed", cancelled: "Cancelled",
      rate: "{speed}/s", video: "video", audio: "audio", image: "image", unknownType: "an unknown file type",
      errorDesktop: "Check your Telegram login, proxy and activity log in FluxDown’s Telegram 推流 view, then retry.",
      errorPage: "Could not read this media. Reopen it in Telegram Web and retry.",
      errorProtected: "Saving is unavailable for this media in Telegram.",
      errorRelay: "Open Telegram 推流 in FluxDown and retry when the receiver is running.",
      errorBridge: "Did not receive a FluxDown task ID. Check the desktop task list and extension connection before retrying.",
      errorPermission: "Approve the desktop, pageScripts, and tasks permissions for Telegram Media Downloader in FluxDown, enable the page script in the extension, and refresh.",
      errorLimited: "Too many requests submitted. Please wait a moment and retry.",
      errorRejected: "FluxDown could not create the download task. Check the plugin audit log in FluxDown desktop.",
      errorInvalid: "Invalid media URL or filename. Please reopen the media and retry.",
    },
    "zh-CN": {
      downloads: "下载", downloadsCount: "下载（{count}）", mediaDownloads: "媒体下载",
      download: "用 FluxDown 下载", loadingMedia: "媒体正在加载", hide: "收起", show: "展开",
      dismiss: "移除下载卡片", progress: "推流进度", cancel: "取消", retry: "重试",
      settings: "设置", language: "界面语言", automatic: "跟随浏览器",
      preparing: "准备中", queued: "已在桌面端排队", connecting: "等待激活桌面推流",
      downloading: "桌面端正在下载", link: "请在桌面窗口粘贴消息链接",
      sending: "正在创建 FluxDown 任务", sent: "已交由 FluxDown 下载",
      sentHint: "请在 FluxDown 中查看任务，现在可以关闭网页。",
      waitingRelayHint: "请点击 FluxDown 左侧活动栏「Telegram 推流」激活内置服务，激活后将自动开始推流…",
      taskIdLabel: "任务编号 {id}",
      failed: "失败", cancelled: "已取消",
      rate: "{speed}/秒", video: "视频", audio: "音频", image: "图片", unknownType: "未知文件类型",
      errorDesktop: "请在 FluxDown「Telegram 推流」中检查登录、代理和运行日志后重试。",
      errorPage: "无法读取媒体，请在 Telegram 网页中重新打开后重试。",
      errorProtected: "Telegram 中的此媒体暂不可保存。",
      errorRelay: "请打开 FluxDown「Telegram 推流」，待服务运行后重试。",
      errorBridge: "未收到任务编号，请先检查桌面任务列表和扩展连接，再决定是否重试。",
      errorPermission: "请在 FluxDown 中为插件批准桌面视图、页面脚本与任务管理权限，并在浏览器扩展中启用页面脚本后刷新网页。",
      errorLimited: "提交过于频繁，请稍后重试。",
      errorRejected: "FluxDown 未能创建任务，请在桌面端查看插件审计记录。",
      errorInvalid: "媒体链接或文件名不符合要求，请重新打开媒体。",
    },
    "zh-TW": {
      downloads: "下載", downloadsCount: "下載（{count}）", mediaDownloads: "媒體下載",
      download: "用 FluxDown 下載", loadingMedia: "媒體正在載入", hide: "收合", show: "展開",
      dismiss: "移除下載卡片", progress: "推流進度", cancel: "取消", retry: "重試",
      settings: "設定", language: "介面語言", automatic: "跟隨瀏覽器",
      preparing: "準備中", queued: "已在桌面端排隊", connecting: "等待啟用桌面推流",
      downloading: "桌面端正在下載", link: "請在桌面視窗貼上訊息連結",
      sending: "正在建立 FluxDown 任務", sent: "已交由 FluxDown 下載",
      sentHint: "請在 FluxDown 中查看任務，現在可以關閉網頁。",
      waitingRelayHint: "請點擊 FluxDown 左側活動欄「Telegram 推流」啟用內建服務，啟用後將自動開始推流…",
      taskIdLabel: "任務編號 {id}",
      failed: "失敗", cancelled: "已取消",
      rate: "{speed}/秒", video: "影片", audio: "音訊", image: "圖片", unknownType: "未知檔案類型",
      errorDesktop: "請在 FluxDown「Telegram 推流」中檢查登入、代理和執行記錄後重試。",
      errorPage: "無法讀取媒體，請在 Telegram 網頁中重新開啟後重試。",
      errorProtected: "Telegram 中的此媒體暫不可儲存。",
      errorRelay: "請開啟 FluxDown「Telegram 推流」，待服務執行後重試。",
      errorBridge: "未收到任務編號，請先檢查桌面任務清單與擴充功能連線，再決定是否重試。",
      errorPermission: "請在 FluxDown 中為外掛批准桌面檢視、頁面腳本與任務管理權限，並在瀏覽器擴充功能中啟用頁面腳本後重新整理網頁。",
      errorLimited: "提交過於頻繁，請稍後重試。",
      errorRejected: "FluxDown 未能建立任務，請在桌面端查看外掛稽核記錄。",
      errorInvalid: "媒體連結或檔案名稱不符合要求，請重新開啟媒體。",
    },
    ru: {
      downloads: "Загрузки", downloadsCount: "Загрузки ({count})", mediaDownloads: "Загрузка медиа",
      download: "Отправить поток в FluxDown", loadingMedia: "Медиа загружается", hide: "Свернуть", show: "Развернуть",
      dismiss: "Убрать карточку загрузки", progress: "Ход передачи", cancel: "Отменить", retry: "Повторить",
      settings: "Настройки", language: "Язык интерфейса", automatic: "Язык браузера",
      preparing: "Подготовка", queued: "В очереди на компьютере", connecting: "Активация приёмника FluxDown",
      downloading: "Загрузка на компьютере", link: "Вставьте ссылку на сообщение в приложении",
      sending: "Создание задачи FluxDown", sent: "Передано в FluxDown",
      sentHint: "Проверьте задачу в FluxDown. Теперь страницу можно закрыть.",
      waitingRelayHint: "Нажмите «Telegram 推流» на боковой панели FluxDown, чтобы активировать встроенный приёмник…",
      taskIdLabel: "Задача {id}",
      failed: "Ошибка", cancelled: "Отменено",
      rate: "{speed}/с", video: "видео", audio: "аудио", image: "изображение", unknownType: "неизвестный тип файла",
      errorDesktop: "Проверьте вход, прокси и журнал в разделе Telegram 推流 приложения FluxDown.",
      errorPage: "Не удалось прочитать медиа. Откройте его снова в Telegram Web и повторите попытку.",
      errorProtected: "В Telegram сохранение этого медиа недоступно.",
      errorRelay: "Откройте Telegram 推流 в FluxDown и повторите после запуска службы.",
      errorBridge: "Не получен номер задачи. Проверьте список задач FluxDown и подключение расширения.",
      errorPermission: "Подтвердите разрешения desktop, pageScripts и tasks в FluxDown, включите скрипт в расширении и обновите страницу.",
      errorLimited: "Слишком много запросов. Подождите немного и повторите попытку.",
      errorRejected: "FluxDown не удалось создать задачу. Проверьте журнал аудита плагина в FluxDown.",
      errorInvalid: "Недопустимая ссылка или имя файла. Откройте медиа заново.",
    },
    my: {
      downloads: "ဒေါင်းလုဒ်များ", downloadsCount: "ဒေါင်းလုဒ်များ ({count})", mediaDownloads: "မီဒီယာဒေါင်းလုဒ်များ",
      download: "FluxDown သို့ တိုက်ရိုက်ပို့၍ ဒေါင်းလုဒ်လုပ်ရန်", loadingMedia: "မီဒီယာကို ဖွင့်နေသည်", hide: "ဖျောက်ရန်", show: "ပြရန်",
      dismiss: "ဒေါင်းလုဒ်ကတ်ကို ဖယ်ရှားရန်", progress: "ပို့ဆောင်မှုတိုးတက်မှု", cancel: "ပယ်ဖျက်ရန်", retry: "ထပ်စမ်းရန်",
      settings: "ဆက်တင်များ", language: "မျက်နှာပြင်ဘာသာစကား", automatic: "ဘရောက်ဇာဘာသာစကား",
      preparing: "ပြင်ဆင်နေသည်", queued: "ဒက်စ်တော့တွင် စောင့်ဆိုင်းနေသည်", connecting: "FluxDown စတင်ရန် စောင့်နေသည်",
      downloading: "ဒက်စ်တော့တွင် ဒေါင်းလုဒ်လုပ်နေသည်", link: "ဒက်စ်တော့တွင် မက်ဆေ့ချ်လင့်ခ်ကို ထည့်ပါ",
      sending: "FluxDown လုပ်ငန်း ဖန်တီးနေသည်", sent: "FluxDown သို့ ပို့ပြီး",
      sentHint: "FluxDown တွင် လုပ်ငန်းကို ကြည့်ပါ။ ယခု စာမျက်နှာကို ပိတ်နိုင်ပါပြီ။",
      waitingRelayHint: "FluxDown ဘေးဘားရှိ \"Telegram 推流\" ကို နှိပ်၍ ဖွင့်ပေးပါ၊ ဖွင့်ပြီးသည်နှင့် အလိုအလျောက် စတင်ပါမည်…",
      taskIdLabel: "လုပ်ငန်းအမှတ် {id}",
      failed: "မအောင်မြင်ပါ", cancelled: "ပယ်ဖျက်ပြီး",
      rate: "{speed}/စက္ကန့်", video: "ဗီဒီယို", audio: "အသံ", image: "ပုံ", unknownType: "အမည်မသိ ဖိုင်အမျိုးအစား",
      errorDesktop: "FluxDown ၏ Telegram 推流 တွင် အကောင့်၊ ပရောက်စီနှင့် မှတ်တမ်းကို စစ်ပြီး ထပ်စမ်းပါ။",
      errorPage: "မီဒီယာကို မဖတ်နိုင်ပါ။ Telegram Web တွင် ပြန်ဖွင့်ပြီး ထပ်စမ်းပါ။",
      errorProtected: "ဤမီဒီယာကို Telegram တွင် သိမ်း၍မရပါ။",
      errorRelay: "FluxDown ၏ Telegram 推流 ကိုဖွင့်ပြီး ဝန်ဆောင်မှုစတင်လျှင် ထပ်စမ်းပါ။",
      errorBridge: "လုပ်ငန်းအမှတ် မရရှိပါ။ FluxDown လုပ်ငန်းစာရင်းနှင့် ချိတ်ဆက်မှုကို စစ်ဆေးပြီး ထပ်စမ်းပါ။",
      errorPermission: "FluxDown တွင် desktop၊ pageScripts နှင့် tasks ခွင့်ပြုချက်များကို အတည်ပြုပြီး extension တွင် စခရစ်ကို ဖွင့်ကာ စာမျက်နှာကို ပြန်ဖွင့်ပါ။",
      errorLimited: "တောင်းဆိုမှု အလွန်များနေပါသည်။ ခဏစောင့်ပြီး ထပ်စမ်းပါ။",
      errorRejected: "FluxDown သည် လုပ်ငန်းမဖန်တီးနိုင်ပါ။ FluxDown ဒက်စ်တော့ရှိ ပလပ်အင်မှတ်တမ်းကို စစ်ဆေးပါ။",
      errorInvalid: "မီဒီယာလင့်ခ် သို့မဟုတ် ဖိုင်အမည် မမှန်ကန်ပါ။ မီဒီယာကို ပြန်ဖွင့်ပါ။",
    },
  };

  const isWebK = location.hostname === "webk.telegram.org" || location.pathname.startsWith("/k/");
  const isWebA = location.hostname === "webz.telegram.org" || location.pathname.startsWith("/a/");
  const LANGUAGE_STORAGE_KEY = "fluxdown-telegram-language";
  const BRIDGE_LANGUAGE_KEY = "language";
  const REFRESH_DELAY = 2000;

  const hasFluxStorage = () =>
    typeof fluxdown !== "undefined" &&
    fluxdown.storage &&
    typeof fluxdown.storage.get === "function" &&
    typeof fluxdown.storage.set === "function" &&
    typeof fluxdown.storage.remove === "function";

  const matchLanguage = (tag) => {
    const parts = String(tag || "").toLowerCase().replace(/_/g, "-").split("-");
    if (parts[0] === "zh") {
      if (parts.includes("hant")) return "zh-TW";
      if (parts.includes("hans")) return "zh-CN";
      return parts.some(part => ["tw", "hk", "mo"].includes(part)) ? "zh-TW" : "zh-CN";
    }
    return Object.hasOwn(UI_LANGUAGES, parts[0]) ? parts[0] : null;
  };
  const readLocalLanguage = () => {
    try {
      const value = localStorage.getItem(LANGUAGE_STORAGE_KEY);
      return Object.hasOwn(UI_LANGUAGES, value) ? value : "auto";
    } catch {
      return "auto";
    }
  };
  let languagePreference = hasFluxStorage() ? "auto" : readLocalLanguage();
  let languageDirty = false;
  const resolveLanguage = () => languagePreference !== "auto" ? languagePreference :
    (navigator.languages || [navigator.language]).map(matchLanguage).find(Boolean) || "en";
  let uiLanguage = resolveLanguage();

  const translate = (language, key, params = {}) =>
    (UI_MESSAGES[language]?.[key] ?? UI_MESSAGES.en[key] ?? key).replace(
      /\{(\w+)\}/g, (placeholder, name) => Object.hasOwn(params, name) ? String(params[name]) : placeholder
    );
  const t = (key, params) => translate(uiLanguage, key, params);
  let integerFormat = new Intl.NumberFormat(uiLanguage, { maximumFractionDigits: 0 });
  let decimalFormat = new Intl.NumberFormat(uiLanguage, { minimumFractionDigits: 1, maximumFractionDigits: 1 });

  const formatDownloadError = error => error ? t(error) : "";
  const localizeDownloadButton = (button, reason) => {
    const label = t(reason || "download");
    if (button.title !== label) button.title = label;
    if (button.getAttribute("aria-label") !== label) button.setAttribute("aria-label", label);
    if (button.lang !== uiLanguage) button.lang = uiLanguage;
  };
  const DOWNLOAD_ICON = '<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4"/></svg>';

  const hashCode = (s) => {
    let h = 0;
    for (let i = 0; i < s.length; i++) h = ((h << 5) - h + s.charCodeAt(i)) | 0;
    return h >>> 0;
  };

  const virtualPath = /\/(?:stream|progressive|download|d|video|audio|document|photo|hls|hls_stream)\/|\/(?:document|photo|video|audio)-?\d+$|%7b/i;
  const mimeType = value => String(value || "").split(";", 1)[0].trim().toLowerCase();
  const getMediaMetadata = source => {
    if (source.protocol === "data:") return { mimeType: source.pathname.slice(0, source.pathname.indexOf(",")) };
    if (source.protocol === "blob:") return {};
    // Some stream URLs leave the slash in video/mp4 unescaped inside the JSON.
    const start = source.pathname.search(/\/(?:%7b|\{)/i);
    const part = decodeURIComponent(source.pathname.slice((start < 0 ? source.pathname.lastIndexOf("/") : start) + 1));
    if (part.startsWith("{")) {
      // Preserve 64-bit media identifiers before JSON.parse rounds them.
      return JSON.parse(part.replace(/("id"\s*:\s*)(-?\d+)(?=\s*[,}])/g, '$1"$2"'));
    }
    // WebA 的 progressive 地址也可能将查询参数编码到最后一个路径段。
    const params = part.includes("?") ? new URLSearchParams(part.slice(part.indexOf("?") + 1)) : source.searchParams;
    return { mimeType: params.get("mimeType"), fileName: params.get("fileName"),
      mediaId: /^(?:document|photo|video|audio)(-?\d+)(?:\?|$)/.exec(part)?.[1] };
  };
  const getDownloadFileName = (url, mime, kind, metadata) => {
    const extensions = {
      "video/mp4": ["mp4", "m4v"], "video/webm": ["webm"],
      "video/quicktime": ["mov"], "video/x-matroska": ["mkv"],
      "audio/ogg": ["ogg", "oga", "opus"], "audio/mpeg": ["mp3"],
      "audio/mp4": ["m4a"], "audio/webm": ["webm"], "audio/aac": ["aac"],
      "audio/wav": ["wav"], "audio/x-wav": ["wav"],
      "image/jpeg": ["jpg", "jpeg"], "image/png": ["png"],
      "image/webp": ["webp"], "image/gif": ["gif"], "image/avif": ["avif"],
      "image/heic": ["heic"], "image/bmp": ["bmp"], "image/svg+xml": ["svg"],
    };
    let name = typeof metadata?.fileName === "string" ? metadata.fileName : "";
    if (!name && !url.startsWith("data:") && !url.startsWith("blob:") && !/%7b/i.test(url)) {
      try {
        const basename = decodeURIComponent(new URL(url, location.href).pathname.split("/").pop());
        if (/\.[a-z0-9]{2,5}$/i.test(basename)) name = basename;
      } catch {
        // 地址未提供可用的文件名。
      }
    }
    const clean = raw => raw
      .replace(/[\x00-\x1f\x7f<>:"/\\|?*\u202a-\u202e\u2066-\u2069]/g, "_")
      .replace(/\.{2,}/g, ".")
      .trim()
      .replace(/[. ]+$/g, "");
    name = clean(name);
    if (!name || !/[^.]/.test(name)) name = hashCode(url).toString(36);
    const normalizedMime = mime?.toLowerCase();
    const allowed = Object.hasOwn(extensions, normalizedMime) ? extensions[normalizedMime] : null;
    const fallback = kind === "video" ? "mp4" : kind === "audio" ? "ogg" : "jpg";
    const dot = name.lastIndexOf(".");
    let stem;
    let ext;
    if (!allowed) {
      if (dot > 0 && Object.entries(extensions).some(([type, suffixes]) =>
        type.startsWith(kind + "/") && suffixes.includes(name.slice(dot + 1).toLowerCase()))) {
        stem = name.slice(0, dot);
        ext = name.slice(dot + 1);
      } else {
        stem = dot > 0 ? name.slice(0, dot) : name;
        ext = mime ? "bin" : fallback;
      }
    } else if (dot > 0 && allowed.includes(name.slice(dot + 1).toLowerCase())) {
      stem = name.slice(0, dot);
      ext = name.slice(dot + 1);
    } else {
      stem = dot > 0 ? name.slice(0, dot) : name;
      ext = allowed[0];
    }
    stem = clean(stem);
    if (!stem || !/[^.]/.test(stem)) stem = hashCode(url).toString(36);
    const maxStemLen = Math.min(200, 240 - ext.length - 1);
    if (stem.length > maxStemLen) {
      stem = stem.slice(0, Math.max(1, maxStemLen)).replace(/[. ]+$/g, "");
      if (!stem || !/[^.]/.test(stem)) stem = hashCode(url).toString(36);
    }
    return `${stem}.${ext}`;
  };

  const downloadTasks = new Map();
  const activeDownloads = new Map();

  const formatBytes = (bytes) => {
    const units = ["B", "KB", "MB", "GB", "TB"];
    const index = Math.min(Math.floor(Math.log(Math.max(bytes, 1)) / Math.log(1024)), units.length - 1);
    return `${(index ? decimalFormat : integerFormat).format(bytes / (1024 ** index))} ${units[index]}`;
  };
  const updateTaskPanel = () => {
    const hasCards = list.childElementCount > 0;
    if (panel.hidden === hasCards) {
      panel.hidden = !hasCards;
      if (!hasCards) setSettingsOpen(false);
    }
    const text = activeDownloads.size
      ? t("downloadsCount", { count: integerFormat.format(activeDownloads.size) }) : t("downloads");
    if (panelTitle.textContent !== text) panelTitle.textContent = text;
  };
  const cancelTask = task => {
    if (task.finished || !task.requestId) return;
    task.controller.abort();
  };
  const dismissTask = (task) => {
    document.getElementById("tel-downloader-progress-" + task.id)?.remove();
    if (task.finished) downloadTasks.delete(task.id);
    updateTaskPanel();
  };
  const showTask = (task) => {
    list.hidden = false;
    toggle.textContent = t("hide");
    toggle.setAttribute("aria-expanded", "true");
    let card = document.getElementById("tel-downloader-progress-" + task.id);
    if (!card) {
      card = document.createElement("div");
      card.id = "tel-downloader-progress-" + task.id;
      card.className = "tel-task";
      card.tabIndex = -1;
      card.innerHTML = `
        <div class="tel-task-heading"><p class="filename" dir="auto"></p><button type="button" data-action="dismiss">&times;</button></div>
        <span class="tel-task-state" role="status" aria-live="polite"></span>
        <div class="progress" role="progressbar" aria-valuemin="0" aria-valuemax="100"><div></div><p></p></div>
        <p class="tel-task-details"></p><p class="tel-task-error" role="alert"></p>
        <div class="tel-task-actions"><button type="button" data-action="cancel"></button><button type="button" data-action="retry" hidden></button></div>`;
      card.querySelector('[data-action="dismiss"]').onclick = event => {
        if (!event.isTrusted) return;
        cancelTask(task);
        dismissTask(task);
      };
      card.querySelector('[data-action="cancel"]').onclick = event => {
        if (event.isTrusted) cancelTask(task);
      };
      card.querySelector('[data-action="retry"]').onclick = (event) => {
        if (!event.isTrusted || !["failed", "cancelled"].includes(task.state)) return;
        const media = hoverReaders.has(task.readMedia) ? getHoverSource(task.readMedia) : getSource(task.readMedia);
        if (!media || media.reason || media.url !== task.url || media.kind !== task.kind) {
          task.error = media?.reason || "errorPage";
          renderTask(task);
          return;
        }
        dismissTask(task);
        downloadMedia(media, task.readMedia, task.locator);
      };
      list.prepend(card);
      updateTaskPanel();
    }
    renderTask(task);
    return card;
  };
  const setText = (node, value) => { if (node.textContent !== value) node.textContent = value; };
  const setAttr = (node, name, value) => {
    if (node.getAttribute(name) !== String(value)) node.setAttribute(name, value);
  };
  const setHidden = (node, hidden) => { if (node.hidden !== hidden) node.hidden = hidden; };
  const renderTask = (task) => {
    const card = task.refs?.card?.isConnected
      ? task.refs.card
      : document.getElementById("tel-downloader-progress-" + task.id);
    if (!card) return;
    if (!task.refs || task.refs.card !== card) {
      const progress = card.querySelector(".progress");
      task.refs = {
        card,
        title: card.querySelector(".filename"),
        state: card.querySelector(".tel-task-state"),
        progress,
        bar: progress.querySelector("div"),
        progressText: progress.querySelector("p"),
        dismiss: card.querySelector('[data-action="dismiss"]'),
        details: card.querySelector(".tel-task-details"),
        error: card.querySelector(".tel-task-error"),
        cancel: card.querySelector('[data-action="cancel"]'),
        retry: card.querySelector('[data-action="retry"]'),
      };
    }
    const refs = task.refs;
    const label = t(task.state);
    if (card.dataset.state !== task.state) card.dataset.state = task.state;
    setText(refs.title, task.fileName);
    if (refs.title.title !== task.fileName) refs.title.title = task.fileName;
    setText(refs.state, label);
    setAttr(refs.progress, "aria-label", t("progress"));
    setAttr(refs.dismiss, "aria-label", t("dismiss"));
    const percent = task.state === "sent"
      ? 100
      : (task.total ? Math.min(100, Math.floor(task.received * 100 / task.total)) : null);
    refs.progress.classList.toggle(
      "tel-indeterminate",
      ["connecting", "preparing", "link"].includes(task.state) || (task.state === "downloading" && percent === null)
    );
    if (percent === null) {
      if (refs.progress.hasAttribute("aria-valuenow")) refs.progress.removeAttribute("aria-valuenow");
    } else {
      setAttr(refs.progress, "aria-valuenow", percent);
    }
    setAttr(refs.progress, "aria-valuetext", task.state === "downloading" && percent !== null ? `${label} ${percent}%` : label);
    const width = (percent ?? 0) + "%";
    if (refs.bar.style.width !== width) refs.bar.style.width = width;
    setText(refs.progressText, task.state === "downloading" && percent !== null
      ? `${integerFormat.format(percent)}%` : label);

    const speed = task.received / Math.max((performance.now() - task.startedAt) / 1000, 0.1);
    let detailsText = "";
    if (task.state === "connecting") {
      detailsText = t("waitingRelayHint");
    } else if (task.state === "sent") {
      detailsText = task.taskId
        ? `${t("taskIdLabel", { id: task.taskId })} · ${t("sentHint")}`
        : t("sentHint");
    } else if (task.received || task.total !== null) {
      detailsText =
        formatBytes(task.received) + (task.total !== null ? ` / ${formatBytes(task.total)}` : "") +
        (task.state === "downloading" && task.received ? ` · ${t("rate", { speed: formatBytes(speed) })}` : "");
      if (task.taskId) detailsText += ` · ${t("taskIdLabel", { id: task.taskId })}`;
    } else if (task.taskId) {
      detailsText = t("taskIdLabel", { id: task.taskId });
    }
    setText(refs.details, detailsText);
    setHidden(refs.details, !detailsText);

    setText(refs.error, formatDownloadError(task.error));
    setHidden(refs.error, !task.error);
    setText(refs.cancel, t("cancel"));
    setHidden(refs.cancel, task.finished || task.state === "sending");
    setText(refs.retry, t("retry"));
    setHidden(refs.retry, !["failed", "cancelled"].includes(task.state));
  };
  const finishTask = (task, state, error) => {
    if (task.finished) return;
    task.finished = true;
    task.state = state;
    task.error = error;
    if (activeDownloads.get(task.key) === task) activeDownloads.delete(task.key);
    delete task.key;
    if (state === "sent") delete task.url;
    renderTask(task);
    if (!document.getElementById("tel-downloader-progress-" + task.id)) downloadTasks.delete(task.id);
    updateTaskPanel();
  };

  const rpc = async (name, args) => {
    if (typeof fluxdown === "undefined" || typeof fluxdown.invoke !== "function") throw "errorPermission";
    let result;
    try {
      result = await fluxdown.invoke(name, args);
    } catch (error) {
      const message = String(error?.message || "");
      if (/rate limit/i.test(message)) throw "errorLimited";
      if (/not registered|not exposed|permission|disabled|not enabled|授权/i.test(message)) throw "errorPermission";
      throw "errorBridge";
    }
    const errors = { invalid: "errorInvalid", relay: "errorRelay", permission: "errorPermission",
      limited: "errorLimited", rejected: "errorRejected", desktop: "errorDesktop" };
    if (!result || result.error) throw errors[result?.error] || "errorBridge";
    return result;
  };

  const pause = signal => new Promise(resolve => {
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, 1000);
    signal.addEventListener("abort", done, { once: true });
  });

  const runTask = async task => {
    const { signal } = task.controller;
    const deadline = performance.now() + 30000;
    let submitted = false;
    try {
      while (true) {
        if (signal.aborted && !submitted) return finishTask(task, "cancelled");
        const result = submitted
          ? await rpc("mediaStatus", { id: task.requestId, cancel: signal.aborted })
          : await rpc("queueMedia", task.request);
        if (result.state === "connecting" && performance.now() >= deadline) throw "errorRelay";
        submitted = result.state !== "connecting";
        if (result.taskId) task.taskId = result.taskId;
        if (typeof result.fileName === "string" && result.fileName && result.fileName !== task.fileName) {
          task.fileName = result.fileName;
        }
        if (result.state === "sent" || result.state === "cancelled") return finishTask(task, result.state);
        if (result.state === "downloading" && task.state !== "downloading") task.startedAt = performance.now();
        task.state = result.state;
        task.total = result.size || null;
        task.received = result.written || 0;
        renderTask(task);
        if (!signal.aborted) await pause(signal);
      }
    } catch (error) {
      finishTask(task, "failed", typeof error === "string" ? error : "errorBridge");
    }
  };

  const hoverReaders = new WeakSet();
  const locateMedia = (url, kind, readMedia, node, metadata) => {
    const context = hoverReaders.has(readMedia) ? "chat" :
      readMedia === getPinnedMedia ? "pinned" : readMedia === storyA || readMedia === storyK ? "story" : "viewer";
    return globalThis.fluxdownTelegramLocate(url, kind, context, node, metadata);
  };

  const mediaTaskKey = (locator, kind, url) => {
    if (locator && typeof locator.peer === "string" && locator.peer) {
      const tag = locator.story ? "s" : "m";
      // An album locator can use the same message anchor for several media IDs.
      if (!locator.story && locator.mediaId) return `loc:${tag}:${kind}:${locator.peer}:d${locator.mediaId}`;
      if (locator.messageId > 0) return `loc:${tag}:${kind}:${locator.peer}:m${locator.messageId}`;
    }
    return `${kind}:${url}`;
  };
  const downloadMedia = ({ url, kind, metadata, locator: selected }, readMedia, locator) => {
    const key = mediaTaskKey(locator || selected, kind, url);
    const existing = activeDownloads.get(key);
    if (existing) {
      const card = showTask(existing);
      card.scrollIntoView({ block: "nearest" });
      card.focus({ preventScroll: true });
      return;
    }
    // 只保留最近的任务记录，不保留媒体缓冲区。
    for (const previous of downloadTasks.values()) {
      if (downloadTasks.size < 20) break;
      if (previous.finished) dismissTask(previous);
    }
    const task = {
      id: Math.random().toString(36).slice(2) + Date.now().toString(36),
      key, url, kind, readMedia,
      fileName: getDownloadFileName(url, mimeType(metadata.mimeType), kind, metadata),
      state: "preparing", received: 0, total: null, controller: new AbortController(),
      startedAt: performance.now(), finished: false,
    };
    downloadTasks.set(task.id, task);
    activeDownloads.set(key, task);
    showTask(task);
    if (!selected && !locator) {
      task.state = "sending";
      renderTask(task);
      rpc("createMediaTask", { url, fileName: task.fileName }).then(result => {
        task.taskId = result.taskId;
        finishTask(task, result.taskId ? "sent" : "failed", result.taskId ? null : "errorBridge");
      }, error => finishTask(task, "failed", error));
      return;
    }
    task.requestId = crypto.randomUUID().replaceAll("-", "");
    task.locator = locator || selected;
    task.request = { id: task.requestId, locator: task.locator };
    if (metadata.fileName) task.request.fileName = task.fileName;
    void runTask(task);
  };

  const getMediaSource = (media) =>
    media?.getAttribute("src") ? media.src :
      media?.currentSrc || media?.querySelector("source")?.src;

  const getPinnedMedia = () => {
    let media;
    const receive = event => {
      if (typeof event.detail !== "string" || event.detail.length > 32768) return;
      try {
        const value = JSON.parse(event.detail);
        if (value?.kind === "audio" || value?.kind === "video") media = value;
      } catch { /* 忽略格式错误的页面事件。 */ }
    };
    document.addEventListener("fluxdown-telegram:pinned", receive);
    document.dispatchEvent(new Event("fluxdown-telegram:read-pinned"));
    document.removeEventListener("fluxdown-telegram:pinned", receive);
    return media;
  };

  const findFirst = (root, selectors) => {
    if (!root) return null;
    for (const selector of selectors) {
      const match = root.querySelector(selector);
      if (match) return match;
    }
    return null;
  };
  const getViewerMedia = (root, videoSelectors, imageSelector) => {
    const video = Array.isArray(videoSelectors)
      ? findFirst(root, videoSelectors)
      : root?.querySelector(videoSelectors);
    if (video) return { kind: "video", url: getMediaSource(video), node: video, root };
    const images = root?.querySelectorAll(imageSelector);
    const node = images?.[images.length - 1];
    return { kind: "image", url: getMediaSource(node), node, root };
  };
  const viewerA = () => document.querySelector("#MediaViewer .MediaViewerSlide--active");
  const viewerK = () => {
    const movers = document.querySelector(".media-viewer-whole .media-viewer-movers");
    if (!movers) return null;
    const current = movers.querySelector(".media-viewer-mover.center") || movers.querySelector(".media-viewer-mover.active");
    if (current) return current.querySelector(".media-viewer-aspecter");
    const candidates = Array.from(movers.querySelectorAll(".media-viewer-aspecter"));
    if (candidates.length <= 1) return candidates[0] || null;
    const centerX = window.innerWidth / 2;
    let best = null;
    let bestDistance = Infinity;
    for (const candidate of candidates) {
      const rect = candidate.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) continue;
      const style = getComputedStyle(candidate);
      if (style.visibility === "hidden" || style.display === "none") continue;
      const distance = Math.abs(rect.left + rect.width / 2 - centerX);
      if (distance < bestDistance) {
        bestDistance = distance;
        best = candidate;
      }
    }
    return best || candidates[0];
  };
  const currentA = (root = viewerA()) => getViewerMedia(root, [".VideoPlayer video", "video"], ".MediaViewerContent > div > img");
  const currentK = (root = viewerK()) => getViewerMedia(root, "video", "img.thumbnail, img.media-photo");
  const storyRootA = () => document.getElementById("StoryViewer");
  const storyRootK = () => document.querySelector("#stories-viewer [class*='_ViewerStoryContainer']:not([role='button'])");
  const storyA = () => getViewerMedia(storyRootA(), "video", "img.PVZ8TOWS, [class*='mediaWrapper'] img, img[src^='blob:']:not(.Avatar img)");
  const storyK = () => getViewerMedia(storyRootK(), "video.media-video", "img.media-photo");

  const restrictedSelector = [
    ".no-forwards", ".noforwards", ".no-forward", ".is-protected", ".protected", ".protector", ".no-download", ".download-disabled",
    "[data-protected]:not([data-protected='false'])", "[data-no-forwards]:not([data-no-forwards='false'])",
    "[data-noforwards]:not([data-noforwards='false'])", "[data-can-download='false']", "[data-can-save='false']",
    "[data-download-disabled='true']", "[data-is-protected='true']",
  ].join(",");
  const ephemeralSelector = [
    ".is-ttl", ".ttl", ".view-once", ".is-ephemeral", ".self-destruct", ".is-self-destructing", ".is-view-once",
    "[data-ttl]:not([data-ttl='0'])", "[data-ttl-seconds]:not([data-ttl-seconds='0'])", "[data-view-once='true']",
  ].join(",");
  const marked = (node, selector) => node?.closest(selector) || node?.querySelector(selector);
  const restricted = node => marked(node, restrictedSelector);
  const ephemeral = node => marked(node, ephemeralSelector);
  const unavailable = action => (action?.closest("button, a, .MenuItem, .btn-menu-item, [role='button']") || action)
    ?.closest("[disabled], [aria-disabled='true'], [aria-hidden='true'], [hidden], .hide, .hidden, .disabled");
  const downloadAction = root => root?.querySelector(
    "[download], .icon-download, .tgico-download, .quality-download-options-button-menu, [data-action='download'], [aria-label='Download' i], .download-button"
  );
  // 故事仅在 Telegram 的菜单提供可用的保存操作时显示按钮。锁定的会员操作不算下载。
  const storyAction = () => {
    if (isWebA) return downloadAction(storyRootA()?.querySelector(".DropdownMenu"))?.closest(".MenuItem, [role='menuitem']");
    if (!storyRootK()?.querySelector(".btn-menu-toggle.menu-open[aria-expanded='true']")) return null;
    const menu = document.querySelector(".btn-menu.active");
    // WebK 的图标使用 tgico 字形，当前下载图标为 U+E973。
    const icon = downloadAction(menu) || Array.from(menu?.querySelectorAll(".btn-menu-item-icon") || [])
      .find(item => item.textContent === "\ue973");
    return icon?.closest(".btn-menu-item");
  };
  const savePolicy = (media, readMedia) => {
    if (readMedia === getPinnedMedia) {
      const pinned = document.querySelector(".pinned-audio");
      const mid = pinned?.dataset.mid;
      if (!mid || ephemeral(pinned)) return "blocked";
      const peer = pinned.dataset.peerId;
      let count = 0;
      let expiring = false;
      let limited = false;
      for (const node of document.querySelectorAll(`.bubble audio-element[data-mid="${CSS.escape(mid)}"]`)) {
        if (peer && node.closest("[data-peer-id]")?.dataset.peerId !== peer) continue;
        count++;
        const bubble = node.closest(".bubble");
        if (ephemeral(bubble)) { expiring = true; break; }
        if (restricted(bubble) || node.querySelector("[controlslist~='nodownload' i]") || unavailable(downloadAction(node))) {
          limited = true;
        }
      }
      if (!count || expiring) return "blocked";
      return restricted(pinned) || limited ? "lookup" : "normal";
    }
    if (ephemeral(media.root) || ephemeral(media.node)) return "blocked";
    const limited = restricted(media.root) || restricted(media.node);
    if (readMedia === storyA || readMedia === storyK) {
      const action = storyAction();
      return limited || !action || unavailable(action) || restricted(action) || ephemeral(action) ? "blocked" : "normal";
    }
    const viewer = media.root?.closest("#MediaViewer, .media-viewer-whole");
    const action = downloadAction(viewer?.querySelector(".MediaViewerActions, .media-viewer-buttons"));
    // WebA 的播放器始终隐藏浏览器原生下载按钮，以 Telegram 自身的下载权限为准。
    return limited || unavailable(action) || restricted(action) ||
      ((!isWebA || !action) && media.node?.matches("[controlslist~='nodownload' i]")) ? "lookup" : "normal";
  };
  const restrictedMetadata = info => info?.noforwards || info?.noForwards || info?.pFlags?.noforwards ||
    info?.isProtected || info?.protected || info?.canSave === false || info?.canDownload === false;
  const ephemeralMetadata = info => info?.ttl || info?.ttl_seconds || info?.ttlSeconds || info?.viewOnce || info?.isEphemeral;

  const getSource = (readMedia, media = readMedia()) => {
    if (typeof media?.url !== "string" || !media.url) return null;
    const policy = savePolicy(media, readMedia);
    if (policy === "blocked") return { reason: "errorProtected" };
    try {
      const source = new URL(media.url);
      const { href: url, protocol, origin, hostname, pathname } = source;
      const { kind } = media;
      if (source.username || source.password || source.port) return null;
      const web = /^web[kz]?\.telegram\.org$/i.test(hostname);
      const virtual = web && (virtualPath.test(pathname) || virtualPath.test(decodeURIComponent(pathname)));
      if (protocol === "blob:") {
        if (origin !== location.origin) return null;
      } else if (protocol === "data:") {
        if (!pathname.slice(0, kind.length + 1).toLowerCase().startsWith(kind + "/") || !pathname.includes(",")) return null;
      } else if (virtual) {
        if (origin !== location.origin || protocol !== "https:" || !virtualPath.test(pathname)) return null;
      } else if (!/^https?:$/.test(protocol) || !/(^|\.)(telegram\.org|telesco\.pe|telegram-cdn\.org|cdn-telegram\.org|t\.me)$/i.test(hostname)) {
        return null;
      }
      const metadata = getMediaMetadata(source);
      const flagged = name => /^(?:true|[1-9]\d*)$/i.test(source.searchParams.get(name));
      if (ephemeralMetadata(metadata) || ephemeralMetadata(metadata.location) || ephemeralMetadata(metadata.media) ||
          ["ttl", "ttl_seconds", "ttlSeconds", "viewOnce"].some(flagged)) {
        return { reason: "errorProtected" };
      }
      const mime = mimeType(metadata.mimeType);
      if (mime && !mime.startsWith(kind + "/")) return { reason: "errorInvalid" };
      // Restriction markers never authorize a direct URL. Resolve the message with the desktop account.
      const restrictedSource = policy === "lookup" || restrictedMetadata(metadata) || restrictedMetadata(metadata.location) ||
        restrictedMetadata(metadata.media) || flagged("noforwards") || flagged("protected");
      const locator = restrictedSource || virtual || protocol === "blob:" || protocol === "data:"
        ? locateMedia(url, kind, readMedia, media.node, metadata) : null;
      if (restrictedSource && (locator.story || /^[1-9]/.test(locator.peer))) return { reason: "errorProtected" };
      return { url, kind, metadata, locator };
    } catch { return { reason: "errorInvalid" }; }
  };

  const HOVER_MEDIA_SELECTOR = ".media-inner, .media-container, .attachment, .album-item-media";
  const HOVER_EXCLUDE_SELECTOR = "#MediaViewer, .media-viewer-whole, #StoryViewer, #stories-viewer, .pinned-audio, #fluxdown-tg-panel";
  const HOVER_LOCATOR_PREFIX = "fluxdown-telegram-locator://";
  const findHoverMedia = (target) => {
    if (!(target instanceof Element)) return null;
    const media = target.closest(HOVER_MEDIA_SELECTOR);
    if (!media || media.closest(HOVER_EXCLUDE_SELECTOR)) return null;
    if (isWebA) {
      if (!media.matches(".media-inner") || !media.closest(".Message")) return null;
      if (media.matches(".WebPage--stickers, .WebPage--emoji-grid, .WebPage--ai-tone-emoji")) return null;
    } else {
      if (!media.matches(".media-container, .attachment, .album-item-media") || !media.closest(".attachment")) return null;
      if (marked(media, ".audio, .audio-element, audio-element, .document, .document-container, .media-sticker-wrapper, .sticker, .webpage, .webpage-preview")) return null;
      if (!media.matches(".media-container") &&
          !media.querySelector("video, img.media-photo, img.media-poster, .media-round, .video-time, .video-play")) return null;
    }
    const rect = media.getBoundingClientRect();
    return rect.width >= 48 && rect.height >= 48 ? media : null;
  };
  const readHoverMedia = (target) => {
    if (!target.isConnected) return null;
    const video = target.querySelector("video.full-media, video");
    let kind;
    if (isWebA) {
      kind = (target.matches(".RoundVideo, [data-testid='message-video']") || video) ? "video" : "image";
    } else if (video || target.closest(".bubble.video, .bubble.round") || target.matches(".media-gif-wrapper") ||
               target.querySelector(".media-poster, .media-round, .video-time, .video-play")) {
      kind = "video";
    } else {
      kind = "image";
    }
    let node;
    let url;
    if (kind === "video") {
      node = video || target;
      url = video ? getMediaSource(video) || "" : "";
    } else if (isWebA) {
      const image = target.querySelector("img.full-media");
      node = image || target;
      url = image ? getMediaSource(image) || "" : "";
    } else {
      const images = target.querySelectorAll("img.media-photo");
      const image = images[images.length - 1];
      node = image || target;
      url = !image || (!target.classList.contains("no-background") && !image.classList.contains("fade-in") && images.length < 2)
        ? "" : getMediaSource(image) || "";
    }
    return {
      kind,
      url,
      node,
      root: target.closest(".Message, .bubble, .message, [data-mid], [data-message-id]") || target,
    };
  };
  const createHoverReader = (target) => {
    const readMedia = () => readHoverMedia(target);
    hoverReaders.add(readMedia);
    return readMedia;
  };
  const getHoverSource = (readMedia) => {
    const media = readMedia();
    if (!media) return null;
    const source = getSource(readMedia, media);
    if (source) return source;
    if (typeof media.url === "string" && media.url) return null;
    const policy = savePolicy(media, readMedia);
    if (policy === "blocked") return { reason: "errorProtected" };
    const locator = locateMedia("", media.kind, readMedia, media.node, {});
    if (!locator?.peer || (!locator.messageId && !locator.mediaId)) return null;
    if (policy === "lookup" && (locator.story || /^[1-9]/.test(locator.peer))) return { reason: "errorProtected" };
    return {
      url: `${HOVER_LOCATOR_PREFIX}${locator.kind}/${encodeURIComponent(locator.peer)}/${locator.messageId}/${locator.mediaId || "0"}`,
      kind: media.kind,
      metadata: {},
      locator,
    };
  };

  const hoverButton = document.createElement("button");
  hoverButton.type = "button";
  hoverButton.className = "fluxdown-tg-download fluxdown-tg-hover";
  hoverButton.hidden = true;
  hoverButton.innerHTML = DOWNLOAD_ICON;
  document.body.appendChild(hoverButton);
  let activeHover = null;
  let hoverFrame = 0;
  const hideHover = () => {
    activeHover = null;
    hoverButton.hidden = true;
  };
  const positionHoverButton = () => {
    if (!activeHover || hoverButton.hidden) return;
    const target = activeHover.target;
    if (!target.isConnected) {
      hideHover();
      return;
    }
    const rect = target.getBoundingClientRect();
    const viewportWidth = document.documentElement.clientWidth;
    const viewportHeight = document.documentElement.clientHeight;
    if (rect.width < 48 || rect.height < 48 || rect.bottom <= 0 || rect.top >= viewportHeight ||
        rect.right <= 0 || rect.left >= viewportWidth) {
      hideHover();
      return;
    }
    const width = 36;
    const height = 36;
    const margin = 8;
    const left = Math.min(rect.right, viewportWidth) - width - margin;
    const top = Math.max(rect.top, 0) + margin;
    const nextLeft = `${Math.max(margin, Math.min(left, viewportWidth - width - margin))}px`;
    const nextTop = `${Math.max(margin, Math.min(top, viewportHeight - height - margin))}px`;
    if (hoverButton.style.left !== nextLeft) hoverButton.style.left = nextLeft;
    if (hoverButton.style.top !== nextTop) hoverButton.style.top = nextTop;
  };
  const syncHoverButton = () => {
    if (!activeHover) return;
    if (!activeHover.target.isConnected) {
      hideHover();
      return;
    }
    const media = getHoverSource(activeHover.readMedia);
    const reason = media ? media.reason : "loadingMedia";
    if (hoverButton.disabled !== !!reason) hoverButton.disabled = !!reason;
    hoverButton.dataset.reason = reason || "";
    localizeDownloadButton(hoverButton, reason);
  };
  const showHover = (target) => {
    if (activeHover?.target !== target) activeHover = { target, readMedia: createHoverReader(target) };
    hoverButton.hidden = false;
    syncHoverButton();
    positionHoverButton();
  };
  const scheduleHoverPosition = () => {
    if (!activeHover || hoverFrame) return;
    hoverFrame = requestAnimationFrame(() => {
      hoverFrame = 0;
      positionHoverButton();
    });
  };
  hoverButton.addEventListener("pointerdown", event => event.stopPropagation());
  hoverButton.addEventListener("mousedown", event => event.stopPropagation());
  hoverButton.addEventListener("click", event => {
    event.stopPropagation();
    if (!event.isTrusted || !activeHover) return;
    const { readMedia } = activeHover;
    const media = getHoverSource(readMedia);
    if (!media || media.reason) return;
    downloadMedia(media, readMedia);
  });
  document.addEventListener("pointerover", event => {
    if (event.pointerType === "touch") {
      hideHover();
      return;
    }
    if (event.target instanceof Node && hoverButton.contains(event.target)) return;
    const target = findHoverMedia(event.target);
    if (!target) {
      hideHover();
      return;
    }
    if (activeHover?.target === target) {
      scheduleHoverPosition();
      return;
    }
    showHover(target);
  }, true);
  document.addEventListener("click", event => {
    if (activeHover && !(event.target instanceof Node && hoverButton.contains(event.target))) hideHover();
  }, true);
  document.documentElement.addEventListener("pointerleave", hideHover);
  document.addEventListener("pointercancel", hideHover, true);
  window.addEventListener("blur", hideHover);
  window.addEventListener("scroll", scheduleHoverPosition, true);
  window.addEventListener("resize", scheduleHoverPosition);

  const addButton = (container, readMedia, compact, media) => {
    if (!container) return;
    let button = container.querySelector(".fluxdown-tg-download");
    if (!button) {
      button = document.createElement("button");
      button.className = compact ? "fluxdown-tg-download fluxdown-tg-compact" : "fluxdown-tg-download";
      button.type = "button";
      button.innerHTML = DOWNLOAD_ICON;
      button.addEventListener("click", event => {
        event.stopPropagation();
        if (!event.isTrusted) return;
        const media = getSource(readMedia);
        if (media && !media.reason) downloadMedia(media, readMedia);
      });
      const spacer = container.querySelector(".spacer");
      if (spacer) spacer.after(button);
      else container.prepend(button);
    } else {
      button.classList.toggle("fluxdown-tg-compact", compact);
    }
    const reason = media ? media.reason : "loadingMedia";
    if (button.disabled !== !!reason) button.disabled = !!reason;
    if (button.dataset.reason !== (reason || "")) button.dataset.reason = reason || "";
    localizeDownloadButton(button, reason);
  };
  const refreshStory = readMedia => {
    const action = storyAction();
    const container = action?.parentElement;
    if (container && !unavailable(action)) addButton(container, readMedia, true, getSource(readMedia));
  };
  const refreshViewer = (topbar, root, controlsSelector, readMedia) => {
    const controls = root?.querySelector(controlsSelector);
    if (!topbar && !controls) return;
    const media = getSource(readMedia, readMedia(root));
    addButton(topbar, readMedia, false, media);
    addButton(controls, readMedia, true, media);
  };
  const refreshWebA = () => {
    refreshStory(storyA);
    refreshViewer(document.querySelector("#MediaViewer .MediaViewerActions"),
      viewerA(), ".VideoPlayerControls .buttons", currentA);
    syncHoverButton();
  };
  const refreshWebK = () => {
    const pinned = document.querySelector(".pinned-audio .pinned-container-wrapper-utils");
    if (pinned) addButton(pinned, getPinnedMedia, true, getSource(getPinnedMedia));
    refreshStory(storyK);
    refreshViewer(document.querySelector(".media-viewer-whole .media-viewer-topbar .media-viewer-buttons"),
      viewerK(), ".ckin__controls .bottom-controls .right-controls", currentK);
    syncHoverButton();
  };

  const panel = document.createElement("section");
  panel.id = "fluxdown-tg-panel";
  panel.dir = "ltr";
  panel.hidden = true;
  panel.innerHTML = `
    <div class="tel-panel-heading">
      <strong class="tel-panel-title"></strong>
      <div class="tel-panel-tools">
        <button class="tel-settings-toggle" type="button" aria-expanded="false" aria-controls="fluxdown-tg-settings">
          <svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M10 2h4l.6 3 2 1.2 2.9-.9 2 3.4-2.3 2v2.6l2.3 2-2 3.4-2.9-.9-2 1.2L14 22h-4l-.6-3-2-1.2-2.9.9-2-3.4 2.3-2v-2.6l-2.3-2 2-3.4 2.9.9 2-1.2Z"/><circle cx="12" cy="12" r="3"/></svg>
        </button>
        <button class="tel-panel-toggle" type="button" aria-expanded="true" aria-controls="fluxdown-tg-list"></button>
      </div>
    </div>
    <div id="fluxdown-tg-settings" class="tel-language-setting" hidden><label for="fluxdown-tg-language"></label><select id="fluxdown-tg-language"></select></div>
    <div id="fluxdown-tg-list" class="fluxdown-tg-list"></div>`;
  const toggle = panel.querySelector(".tel-panel-toggle");
  const panelTitle = panel.querySelector(".tel-panel-title");
  const list = panel.querySelector(".fluxdown-tg-list");
  const settings = panel.querySelector("#fluxdown-tg-settings");
  const settingsToggle = panel.querySelector(".tel-settings-toggle");
  const languageSelect = panel.querySelector("#fluxdown-tg-language");

  const setSettingsOpen = (open) => {
    const returnFocus = !open && settings.contains(document.activeElement);
    settings.hidden = !open;
    settingsToggle.setAttribute("aria-expanded", String(open));
    if (open) languageSelect.focus();
    else if (returnFocus && !panel.hidden) settingsToggle.focus();
  };
  settingsToggle.onclick = () => setSettingsOpen(settings.hidden);
  panel.addEventListener("keydown", event => {
    if (event.key === "Escape" && !settings.hidden) {
      event.preventDefault();
      event.stopPropagation();
      setSettingsOpen(false);
    }
  });
  document.addEventListener("click", event => {
    if (!settings.hidden && !settings.contains(event.target) && !settingsToggle.contains(event.target)) {
      setSettingsOpen(false);
    }
  });
  for (const [value, label] of [["auto", ""], ...Object.entries(UI_LANGUAGES)]) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = label;
    if (value !== "auto") option.lang = value;
    languageSelect.appendChild(option);
  }
  const refreshLanguage = () => {
    uiLanguage = resolveLanguage();
    integerFormat = new Intl.NumberFormat(uiLanguage, { maximumFractionDigits: 0 });
    decimalFormat = new Intl.NumberFormat(uiLanguage, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
    panel.lang = uiLanguage;
    panel.setAttribute("aria-label", t("mediaDownloads"));
    settingsToggle.title = t("settings");
    settingsToggle.setAttribute("aria-label", t("settings"));
    panel.querySelector("#fluxdown-tg-settings label").textContent = t("language");
    languageSelect.querySelector('[value="auto"]').textContent = t("automatic");
    languageSelect.value = languagePreference;
    toggle.textContent = t(list.hidden ? "show" : "hide");
    for (const task of downloadTasks.values()) renderTask(task);
    updateTaskPanel();
    document.querySelectorAll("button.fluxdown-tg-download").forEach(button => {
      localizeDownloadButton(button, button.dataset.reason);
    });
  };
  languageSelect.onchange = () => {
    languageDirty = true;
    languagePreference = Object.hasOwn(UI_LANGUAGES, languageSelect.value) ? languageSelect.value : "auto";
    if (hasFluxStorage()) {
      const op = languagePreference === "auto"
        ? fluxdown.storage.remove(BRIDGE_LANGUAGE_KEY)
        : fluxdown.storage.set(BRIDGE_LANGUAGE_KEY, languagePreference);
      op.catch(() => {
        try {
          if (languagePreference === "auto") localStorage.removeItem(LANGUAGE_STORAGE_KEY);
          else localStorage.setItem(LANGUAGE_STORAGE_KEY, languagePreference);
        } catch {
          // 存储被禁用时仅保留当前标签页内存生效。
        }
      });
    } else {
      try {
        if (languagePreference === "auto") localStorage.removeItem(LANGUAGE_STORAGE_KEY);
        else localStorage.setItem(LANGUAGE_STORAGE_KEY, languagePreference);
      } catch {
        // 存储被禁用时仅保留当前标签页内存生效。
      }
    }
    refreshLanguage();
  };
  window.addEventListener("languagechange", () => {
    if (languagePreference === "auto") refreshLanguage();
  });
  window.addEventListener("storage", event => {
    if (!hasFluxStorage() && (event.key === LANGUAGE_STORAGE_KEY || event.key === null)) {
      languagePreference = readLocalLanguage();
      refreshLanguage();
    }
  });
  toggle.onclick = () => {
    list.hidden = !list.hidden;
    if (list.hidden) setSettingsOpen(false);
    toggle.textContent = t(list.hidden ? "show" : "hide");
    toggle.setAttribute("aria-expanded", String(!list.hidden));
  };

  const style = document.createElement("style");
  style.textContent = `
    button.fluxdown-tg-download {
      display: inline-flex; align-items: center; justify-content: center; flex: 0 0 36px; align-self: center;
      width: 36px; height: 36px; margin: 0 4px; padding: 0; border: none; border-radius: 50%;
      color: white; background: #1768ae; cursor: pointer;
    }
    button.fluxdown-tg-download svg { width: 20px; height: 20px; display: block; }
    button.fluxdown-tg-download.fluxdown-tg-compact {
      flex: 0 0 32px; width: 32px; height: 32px; margin: 0 2px;
    }
    button.fluxdown-tg-download.fluxdown-tg-compact svg { width: 18px; height: 18px; }
    button.fluxdown-tg-download:hover { background: #10528c; }
    button.fluxdown-tg-download:focus-visible { outline: 2px solid white; outline-offset: -4px; }
    button.fluxdown-tg-download:disabled { opacity: .55; cursor: not-allowed; }
    button.fluxdown-tg-download[data-reason="loadingMedia"] { cursor: wait; }
    button.fluxdown-tg-download.fluxdown-tg-hover {
      position: fixed; z-index: 2147483645; flex: none; margin: 0;
      box-shadow: 0 2px 10px #0007;
    }
    button.fluxdown-tg-download.fluxdown-tg-hover[hidden] { display: none; }
    #fluxdown-tg-panel {
      --tel-bg: #fff; --tel-fg: #202b36; --tel-muted: #556472; --tel-line: #d9e1e8;
      --tel-track: #e9eef3; --tel-accent: #1967b3; --tel-error: #b42318;
      box-sizing: border-box; position: fixed; right: max(12px, env(safe-area-inset-right)); bottom: max(12px, env(safe-area-inset-bottom));
      width: min(340px, calc(100vw - 24px)); max-height: calc(100vh - 24px); z-index: 2147483646;
      background: var(--tel-bg); color: var(--tel-fg); border: 1px solid var(--tel-line); border-radius: 12px;
      box-shadow: 0 6px 28px #0003; font: 13px/1.4 system-ui, sans-serif; overflow: hidden;
      display: flex; flex-direction: column; text-align: start;
    }
    html.night #fluxdown-tg-panel, html.theme-dark #fluxdown-tg-panel {
      --tel-bg: #202a35; --tel-fg: #f2f5f8; --tel-muted: #b0bdca; --tel-line: #455361;
      --tel-track: #394754; --tel-accent: #73b7ff; --tel-error: #ff9f97;
    }
    #fluxdown-tg-panel [hidden], #fluxdown-tg-panel[hidden] { display: none !important; }
    #fluxdown-tg-panel * { box-sizing: border-box; }
    #fluxdown-tg-panel p { margin: 0; }
    #fluxdown-tg-panel .tel-panel-heading, #fluxdown-tg-panel .tel-task-heading {
      display: flex; align-items: center; justify-content: space-between; gap: 8px;
    }
    #fluxdown-tg-panel .tel-panel-heading { padding: 10px 12px; flex-shrink: 0; }
    #fluxdown-tg-panel .tel-panel-title { min-width: 0; overflow-wrap: anywhere; }
    #fluxdown-tg-panel .tel-panel-tools { display: flex; align-items: center; gap: 2px; flex-shrink: 0; }
    #fluxdown-tg-panel .tel-language-setting { display: flex; align-items: center; gap: 8px; padding: 0 12px 10px; flex-shrink: 0; }
    #fluxdown-tg-panel .tel-language-setting label { flex: 1; min-width: 0; color: var(--tel-muted); overflow-wrap: anywhere; }
    #fluxdown-tg-panel select { width: 150px; max-width: 55%; min-width: 0; min-height: 32px; font: inherit; color: var(--tel-fg); background: var(--tel-bg); border: 1px solid var(--tel-line); border-radius: 6px; padding: 4px; }
    #fluxdown-tg-panel .fluxdown-tg-list { min-height: 0; overflow-y: auto; max-height: 440px; overscroll-behavior: contain; }
    #fluxdown-tg-panel .tel-task { padding: 12px; border-top: 1px solid var(--tel-line); }
    #fluxdown-tg-panel .filename { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; }
    #fluxdown-tg-panel button {
      appearance: none; background: transparent; color: var(--tel-accent); border: 1px solid transparent;
      font: inherit; border-radius: 6px; padding: 5px 8px; min-height: 32px; cursor: pointer; flex-shrink: 0;
    }
    #fluxdown-tg-panel button:hover { background: var(--tel-track); }
    #fluxdown-tg-panel .tel-settings-toggle { display: inline-flex; align-items: center; justify-content: center; width: 32px; padding: 5px; color: var(--tel-muted); }
    #fluxdown-tg-panel .tel-settings-toggle:hover, #fluxdown-tg-panel .tel-settings-toggle[aria-expanded="true"] { color: var(--tel-fg); background: var(--tel-track); }
    #fluxdown-tg-panel button:focus-visible, #fluxdown-tg-panel select:focus-visible, #fluxdown-tg-panel .tel-task:focus-visible { outline: 2px solid var(--tel-accent); outline-offset: -2px; }
    #fluxdown-tg-panel button:disabled { opacity: .5; cursor: default; }
    #fluxdown-tg-panel [data-action="dismiss"] { color: var(--tel-muted); font-size: 20px; }
    #fluxdown-tg-panel .progress { position: relative; min-height: 24px; margin: 8px 0; background: var(--tel-track); border-radius: 6px; overflow: hidden; }
    #fluxdown-tg-panel .progress > div { position: absolute; height: 100%; background: var(--tel-accent); opacity: .35; }
    #fluxdown-tg-panel .progress > p { position: relative; text-align: center; line-height: 1.5; padding: 3px 8px; overflow-wrap: anywhere; color: var(--tel-fg); }
    #fluxdown-tg-panel .tel-task-details { color: var(--tel-muted); font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }
    #fluxdown-tg-panel .tel-task-error { color: var(--tel-error); margin-top: 8px; overflow-wrap: anywhere; }
    #fluxdown-tg-panel .tel-task-actions { display: flex; flex-wrap: wrap; justify-content: flex-end; gap: 4px; margin-top: 4px; }
    #fluxdown-tg-panel .tel-task-state { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
    #fluxdown-tg-panel [data-state="failed"] .progress > div { background: var(--tel-error); }
    #fluxdown-tg-panel .tel-indeterminate > div { width: 35% !important; left: 0; animation: tel-download-progress 1.4s infinite ease-in-out; }
    @keyframes tel-download-progress { from { transform: translateX(-100%); } to { transform: translateX(285.714%); } }
    @media (prefers-reduced-motion: reduce) { #fluxdown-tg-panel .tel-indeterminate > div { animation: none; transform: none; left: 32%; } }
  `;
  document.head.appendChild(style);
  document.body.appendChild(panel);
  refreshLanguage();

  if (hasFluxStorage()) {
    fluxdown.storage.get(BRIDGE_LANGUAGE_KEY).then(value => {
      if (languageDirty) return;
      languagePreference = Object.hasOwn(UI_LANGUAGES, value) ? value : "auto";
      refreshLanguage();
    }).catch(() => {});
  }

  const refreshApp = isWebK ? refreshWebK : isWebA ? refreshWebA : null;
  if (refreshApp) {
    const overlayRoots = isWebK
      ? ".media-viewer-whole, #stories-viewer, .btn-menu, .pinned-audio"
      : "#MediaViewer, #StoryViewer";
    const hoverRoots = isWebK
      ? ".attachment, .media-container, .media-inner, .Message, audio-element"
      : ".Message, .media-inner, .attachment, .media-container";
    const panelRoots = "#fluxdown-tg-panel, .fluxdown-tg-download";
    let refreshTimer = 0;
    let hoverTimer = 0;
    const scheduleRefresh = () => {
      clearTimeout(refreshTimer);
      refreshTimer = setTimeout(() => {
        refreshTimer = 0;
        refreshApp();
      }, 100);
    };
    const scheduleHoverSync = () => {
      if (!activeHover || hoverTimer) return;
      hoverTimer = setTimeout(() => {
        hoverTimer = 0;
        if (activeHover) syncHoverButton();
      }, 100);
    };
    const addedMatches = (record, selector) => {
      for (let i = 0; i < record.addedNodes.length; i++) {
        const node = record.addedNodes[i];
        if (node.nodeType === 1 && (node.matches(selector) || node.querySelector(selector))) return true;
      }
      return false;
    };
    const observer = new MutationObserver((records) => {
      let overlayDirty = false;
      let hoverDirty = false;
      for (const record of records) {
        const target = record.target instanceof Element ? record.target : record.target?.parentElement;
        if (target?.closest(panelRoots)) continue;
        if (!overlayDirty && (target?.closest(overlayRoots) || addedMatches(record, overlayRoots))) overlayDirty = true;
        if (!hoverDirty && activeHover && (target?.closest(hoverRoots) || addedMatches(record, hoverRoots))) hoverDirty = true;
        if (overlayDirty && (!activeHover || hoverDirty)) break;
      }
      if (overlayDirty) scheduleRefresh();
      if (hoverDirty) scheduleHoverSync();
    });
    observer.observe(document.body, {
      childList: true, subtree: true, attributes: true,
      attributeFilter: ["class", "src", "data-mid", "data-peer-id", "disabled", "aria-disabled", "hidden", "aria-expanded",
        "controlslist", "data-protected", "data-ttl", "data-ttl-seconds", "data-view-once", "data-no-forwards",
        "data-noforwards", "data-is-protected", "data-download-disabled", "data-can-save", "data-can-download"],
    });
    // 播放器属性的变化可能不会触发 DOM 事件。
    setInterval(() => { if (!document.hidden) refreshApp(); }, REFRESH_DELAY);
    document.addEventListener("visibilitychange", () => { if (!document.hidden) scheduleRefresh(); });
    refreshApp();
  }
})();
