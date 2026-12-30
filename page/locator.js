// Only stable media identifiers cross the page bridge. Never forward the virtual URL.
(() => {
  "use strict";
  const peerPattern = /^(?:-?[1-9]\d{0,15}|@[A-Za-z][A-Za-z0-9_]{0,31})$/;
  const mediaPattern = /^-?[1-9]\d{0,18}$/;
  const offset = 2 ** 32;
  const webK = location.hostname === "webk.telegram.org" || location.pathname.startsWith("/k/");
  const rowSelector = "[data-mid], [data-message-id], [id^='album-media-message-']";

  function viewerTarget() {
    let target;
    const receive = event => {
      if (typeof event.detail !== "string" || event.detail.length > 192) return;
      try {
        const value = JSON.parse(event.detail);
        if (typeof value?.peerId === "string" && /^-?[1-9]\d{0,15}$/.test(value.peerId) &&
            Number.isSafeInteger(value.mid) && value.mid > 0 && value.mid < offset * 2 &&
            typeof value.mediaId === "string" && (!value.mediaId || mediaPattern.test(value.mediaId))) target = value;
      } catch { /* Ignore malformed page events. */ }
    };
    document.addEventListener("fluxdown-telegram:viewer", receive);
    document.dispatchEvent(new Event("fluxdown-telegram:read-viewer"));
    document.removeEventListener("fluxdown-telegram:viewer", receive);
    return target;
  }

  function rowInfo(node) {
    const row = node?.closest(rowSelector);
    const album = /^album-media-message-(\d+)$/.exec(row?.id || "");
    const data = node?.closest("[data-doc-id], [data-photo-id]")?.dataset;
    return {
      mid: Number(album?.[1] || row?.dataset.mid || row?.dataset.messageId),
      peerId: node?.closest("[data-peer-id]")?.dataset.peerId || node?.closest("[data-chat-id]")?.dataset.chatId,
      mediaId: data?.docId || data?.photoId || "",
    };
  }

  // WebA often opens a blob in a separate slide with no message attributes.
  // Bind the opening click to that slide only, never to subsequent navigation.
  let opening;
  if (!webK) {
    document.addEventListener("click", event => {
      if (!event.isTrusted || !(event.target instanceof Element)) return;
      if (event.target.closest("#MediaViewer, #fluxdown-tg-panel")) return;
      opening = null;
      if (!event.target.closest("img, video, .media-inner, .media-content, .Photo, .Video, [id^='album-media-message-']")) return;
      const row = rowInfo(event.target);
      if (row.mid > 0) opening = { row, hash: location.hash, expires: performance.now() + 5000 };
    }, true);
    document.addEventListener("keydown", event => {
      if (event.isTrusted && ["ArrowLeft", "ArrowRight", "Escape"].includes(event.key)) opening = null;
    }, true);
  }

  function sourceRow(slide, url) {
    if (!opening) return;
    if (!slide || opening.hash !== location.hash || (opening.slide ?
      opening.slide !== slide || opening.url !== url : performance.now() > opening.expires)) {
      opening = null;
      return;
    }
    opening.slide = slide;
    opening.url = url;
    return opening.row;
  }

  globalThis.fluxdownTelegramLocate = (url, kind, context, selected, metadata) => {
    const story = context === "story";
    const pinned = context === "pinned";
    const chatContext = context === "chat";
    const root = chatContext ? null : document.querySelector(pinned ? ".pinned-audio" : story ? "#StoryViewer, #stories-viewer" : "#MediaViewer, .media-viewer-whole");
    const file = metadata.location;
    const id = ["inputDocumentFileLocation", "inputPhotoFileLocation"].includes(file?._) ? file.id : metadata.mediaId;
    let mediaId = typeof id === "string" && mediaPattern.test(id) ? id : "";
    let node = pinned ? root : selected;
    if (!node && root) {
      const matches = [...root.querySelectorAll("video, audio, img")].filter(el => (el.src || el.currentSrc) === url);
      if (matches.length === 1) node = matches[0];
    }
    let row = rowInfo(node || root);
    if (!story && !pinned && !chatContext) {
      const current = webK ? (row.mid ? undefined : viewerTarget()) : sourceRow(node?.closest(".MediaViewerSlide--active"), url);
      if (!row.mid && current && (!mediaId || !current.mediaId || current.mediaId === mediaId)) row = current;
      if (!row.mid && mediaPattern.test(mediaId)) {
        const rows = document.querySelectorAll(`[data-doc-id="${mediaId}"], [data-photo-id="${mediaId}"]`);
        if (rows.length === 1) row = rowInfo(rows[0]);
      }
    }
    const storyNode = story && (node?.closest("[data-story-id]") || root);
    const [hash, query] = location.hash.slice(1).split("?");
    const chat = hash === "/im" ? new URLSearchParams(query).get("p") : hash.split("_")[0];
    let peer = storyNode?.dataset?.peerId || row.peerId || root?.dataset.peerId || root?.dataset.chatId || (!story && !pinned ? chat : "");
    let mid = story ? Number(storyNode?.dataset?.storyId) : row.mid;
    if (webK && !story && mid >= offset && mid < offset * 2) {
      mid -= offset;
      if (/^-[1-9]\d{0,11}$/.test(peer)) peer = String(Number(peer) - 1e12);
    }
    mediaId ||= row.mediaId;
    return {
      peer: peerPattern.test(peer) ? peer : "",
      messageId: Number.isInteger(mid) && mid > 0 && mid <= 2147483647 ? mid : 0,
      mediaId: typeof mediaId === "string" && mediaPattern.test(mediaId) ? mediaId : "", kind, story,
    };
  };
})();
