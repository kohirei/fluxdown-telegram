// 改自 Nestor Qin 的 Telegram Media Downloader 2.0（GPL-3.0，见 LICENSE）。
// 2026-12-14：优先读取元素最新 src 属性，在网页环境提取 WebK 置顶语音/视频源。
// https://github.com/Neet-Nestor/Telegram-Media-Downloader
(() => {
  const getMediaSource = media =>
    media?.getAttribute("src") ? media.src :
      media?.currentSrc || media?.querySelector("source")?.src;

  // WebK keeps the selected message on the viewer, outside the isolated DOM.
  document.addEventListener("fluxdown-telegram:read-viewer", () => {
    const viewer = window.appMediaViewer;
    const target = viewer?.target;
    if (!target?.mid || !target.peerId || viewer.wholeDiv !== document.querySelector(".media-viewer-whole")) return;
    const media = target.message?.media;
    const id = media?.document?.id ?? media?.photo?.id;
    const mediaId = typeof id === "number" && !Number.isSafeInteger(id) ? "" : String(id ?? "");
    document.dispatchEvent(new CustomEvent("fluxdown-telegram:viewer", {
      detail: JSON.stringify({ mid: Number(target.mid), peerId: String(target.peerId), mediaId })
    }));
  });

  document.addEventListener("fluxdown-telegram:read-pinned", () => {
    const pinned = document.querySelector(".pinned-audio");
    const mid = pinned?.dataset.mid;
    if (!mid) return;
    const peer = pinned.dataset.peerId;
    const selector = `.bubble audio-element[data-mid="${CSS.escape(mid)}"]`;
    let first;
    let playing;
    let count = 0;
    for (const node of document.querySelectorAll(selector)) {
      if (peer && node.closest("[data-peer-id]")?.dataset.peerId !== peer) continue;
      if (!count) first = node;
      count++;
      if (!playing && node.audio && !node.audio.paused) playing = node;
    }
    const entry = count === 1 ? first : playing;
    const media = entry?.audio;
    const url = getMediaSource(media);
    if (!url) return;
    document.dispatchEvent(new CustomEvent("fluxdown-telegram:pinned", {
      detail: JSON.stringify({ url, kind: media.tagName === "AUDIO" ? "audio" : "video" })
    }));
  });
})();
