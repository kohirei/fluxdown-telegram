// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::HashMap,
    fmt,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::account::{ACCOUNT_GATE, WriteGate, write_json_file};
use anyhow::{Error, Result, bail, ensure};
use grammers_client::{
    Client, InvocationError,
    media::Downloadable,
    peer::Peer,
    session::types::{PeerId, PeerKind, PeerRef},
    tl::{self, enums::MessageMedia},
};

pub const PEER_CACHE: &str = "peer-cache.json";
const RECOVERY_SCAN_LIMIT: usize = 200;

#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Locator {
    pub peer: String,
    pub message_id: i32,
    pub media_id: String,
    pub kind: String,
    pub story: bool,
}

#[derive(Debug)]
pub struct NeedsLink;

impl fmt::Display for NeedsLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("无法定位匹配的 Telegram 消息或动态。")
    }
}

impl std::error::Error for NeedsLink {}

// Telegram rejected the peer capability itself (not merely the media inside
// it). Only this warrants evicting a cached PeerRef and resolving the peer again.
#[derive(Debug)]
struct StalePeerRef;

impl fmt::Display for StalePeerRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("无法访问此会话，请提供消息链接。")
    }
}

impl std::error::Error for StalePeerRef {}

pub struct PeerIndex {
    peers: Mutex<HashMap<PeerId, PeerRef>>,
    gate: &'static WriteGate,
    epoch: u64,
    dirty: AtomicBool,
}

impl Default for PeerIndex {
    fn default() -> Self {
        Self::with_gate(&ACCOUNT_GATE)
    }
}

impl PeerIndex {
    fn with_gate(gate: &'static WriteGate) -> Self {
        Self {
            peers: Mutex::new(HashMap::new()),
            gate,
            epoch: gate.epoch(),
            dirty: AtomicBool::new(false),
        }
    }

    fn remember(&self, peer: PeerRef) {
        let mut peers = self.peers.lock().unwrap();
        if peers.len() >= 4096 {
            peers.clear();
        }
        if peers.insert(peer.id, peer) != Some(peer) {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    fn get(&self, id: PeerId) -> Option<PeerRef> {
        self.peers.lock().unwrap().get(&id).copied()
    }

    fn forget(&self, id: PeerId) {
        if self.peers.lock().unwrap().remove(&id).is_some() {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn load(path: &Path) -> Self {
        let index = Self::default();
        let Ok(bytes) = std::fs::read(path) else {
            return index;
        };
        let Ok(entries) = serde_json::from_slice::<Vec<(PeerId, PeerRef)>>(&bytes) else {
            return index;
        };
        {
            let mut peers = index.peers.lock().unwrap();
            for (id, reference) in entries.into_iter().take(4096) {
                peers.insert(id, reference);
            }
        }
        index
    }

    // Fire-and-forget: snapshot and fsync run on blocking threads, coalesced by
    // dirty flag and serialized with account reset via the shared write gate.
    pub fn save(self: &Arc<Self>, path: &Path) {
        if self.dirty.load(Ordering::Relaxed) {
            drop(self.spawn_save(path));
        }
    }

    fn spawn_save(self: &Arc<Self>, path: &Path) -> tokio::task::JoinHandle<()> {
        let this = Arc::clone(self);
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            this.gate.write_if_current(this.epoch, || {
                let snapshot: Vec<(PeerId, PeerRef)> = {
                    let peers = this.peers.lock().unwrap();
                    if !this.dirty.load(Ordering::Relaxed) {
                        return;
                    }
                    this.dirty.store(false, Ordering::Relaxed);
                    peers
                        .iter()
                        .map(|(id, reference)| (*id, *reference))
                        .collect()
                };
                if write_json_file(&path, &snapshot).is_err() {
                    this.dirty.store(true, Ordering::Relaxed);
                }
            });
        })
    }
}

pub struct Media {
    pub id: i64,
    pub name: String,
    pub size: u64,
    pub location: tl::enums::InputFileLocation,
    dc_id: i32,
}

impl Media {
    pub fn key(&self) -> crate::relay::MediaKey {
        let photo_size = match &self.location {
            tl::enums::InputFileLocation::InputPhotoFileLocation(photo) => {
                Some(photo.thumb_size.clone())
            }
            _ => None,
        };
        crate::relay::MediaKey {
            id: self.id,
            size: self.size,
            photo_size,
        }
    }

    pub fn media_dc_id(&self) -> i32 {
        self.dc_id
    }
}

impl Downloadable for Media {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.location.clone())
    }

    fn size(&self) -> Option<usize> {
        self.size.try_into().ok()
    }

    fn dc_id(&self) -> Option<i32> {
        Some(self.dc_id)
    }
}

fn username(text: &str) -> bool {
    text.len() <= 32
        && text.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn positive(text: &str, digits: usize) -> bool {
    !text.is_empty()
        && text.len() <= digits
        && !text.starts_with('0')
        && text.bytes().all(|b| b.is_ascii_digit())
}

fn signed_id(text: &str) -> Result<i64> {
    ensure!(
        positive(text.strip_prefix('-').unwrap_or(text), 19),
        NeedsLink
    );
    Ok(text.parse().map_err(|_| NeedsLink)?)
}

pub fn with_link(original: &Locator, text: &str) -> Result<Locator> {
    let text = text.trim();
    let path = text
        .strip_prefix("https://")
        .unwrap_or(text)
        .strip_prefix("t.me/")
        .ok_or(NeedsLink)?;
    let path = path.strip_suffix("?single").unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let (name, rest) = path.split_once('/').ok_or(NeedsLink)?;
    let (peer, rest) = if name == "c" {
        let (channel, rest) = rest.split_once('/').ok_or(NeedsLink)?;
        ensure!(positive(channel, 12), NeedsLink);
        let peer = PeerId::channel(signed_id(channel)?).ok_or(NeedsLink)?;
        (peer.to_string(), rest)
    } else {
        ensure!(username(name), NeedsLink);
        (format!("@{name}"), rest)
    };
    let (story, id) = match rest.split_once('/') {
        Some(("s", id)) => (true, id),
        Some((topic, id)) if positive(topic, 10) => (false, id),
        Some(_) => bail!(NeedsLink),
        None => (false, rest),
    };
    ensure!(positive(id, 10), NeedsLink);
    Ok(Locator {
        peer,
        message_id: id.parse().map_err(|_| NeedsLink)?,
        media_id: original.media_id.clone(),
        kind: original.kind.clone(),
        story,
    })
}

// A new link can fix these lookup failures. Keep permission, session, network and flood errors intact.
fn lookup_error(error: InvocationError) -> Error {
    if let InvocationError::Rpc(rpc) = &error
        && matches!(
            rpc.name.as_str(),
            "USERNAME_INVALID"
                | "USERNAME_NOT_OCCUPIED"
                | "PEER_ID_INVALID"
                | "USER_ID_INVALID"
                | "CHANNEL_INVALID"
                | "CHANNEL_PRIVATE"
                | "CHAT_ID_INVALID"
                | "MSG_ID_INVALID"
                | "MESSAGE_ID_INVALID"
                | "STORIES_NEVER_CREATED"
                | "STORY_ID_EMPTY"
                | "STORY_ID_INVALID"
        )
    {
        return Error::new(NeedsLink);
    }
    error.into()
}

fn peer_rpc_error(error: InvocationError) -> Error {
    if let InvocationError::Rpc(rpc) = &error
        && matches!(
            rpc.name.as_str(),
            "PEER_ID_INVALID"
                | "USER_ID_INVALID"
                | "CHANNEL_INVALID"
                | "CHANNEL_PRIVATE"
                | "CHAT_ID_INVALID"
        )
    {
        return Error::new(StalePeerRef);
    }
    lookup_error(error)
}

async fn find_peer(client: &Client, index: &PeerIndex, target: &str) -> Result<Peer> {
    if let Some(name) = target.strip_prefix('@') {
        ensure!(username(name), NeedsLink);
        return Ok(client
            .resolve_username(name)
            .await
            .map_err(lookup_error)?
            .ok_or(NeedsLink)?);
    }

    // Numeric IDs are already marked by the web client. Never guess the peer kind from a bare ID.
    let id = PeerId::from_bot_api_dialog_id(signed_id(target)?).ok_or(NeedsLink)?;
    let cached = index.get(id);
    if let Some(reference) = cached {
        // Refresh the peer so an old cache entry never decides current save permissions.
        match client.resolve_peer(reference).await {
            Ok(peer) => return Ok(peer),
            Err(error) => {
                let error = lookup_error(error);
                if !error.is::<NeedsLink>() {
                    return Err(error);
                }
                index.forget(id);
            }
        }
    }
    let mut dialogs = client.iter_dialogs();
    while let Some(dialog) = dialogs.next().await? {
        index.remember(dialog.peer_ref());
        if dialog.peer_id() == id {
            return Ok(dialog.peer);
        }
    }
    bail!(NeedsLink)
}

async fn peer_reference(
    client: &Client,
    index: &PeerIndex,
    locator: &Locator,
) -> Result<(PeerRef, bool)> {
    let peer = find_peer(client, index, &locator.peer).await?;
    let protected = match &peer {
        Peer::Channel(channel) => channel.raw.noforwards,
        Peer::Group(group) => match &group.raw {
            tl::enums::Chat::Chat(chat) => chat.noforwards,
            tl::enums::Chat::Channel(channel) => channel.noforwards,
            _ => bail!(NeedsLink),
        },
        Peer::User(_) => false,
        Peer::Community(_) => bail!(NeedsLink),
    };
    ensure!(!locator.story || !protected, "此聊天限制保存动态。");
    let reference = peer
        .to_ref()
        .await
        .map_err(Error::from_boxed)?
        .ok_or(NeedsLink)?;
    Ok((reference, matches!(peer, Peer::User(_))))
}

async fn check_user(client: &Client, reference: PeerRef) -> Result<()> {
    let tl::enums::users::UserFull::Full(result) = client
        .invoke(&tl::functions::users::GetFullUser {
            id: reference.into(),
        })
        .await
        .map_err(peer_rpc_error)?;
    let tl::enums::UserFull::Full(user) = result.full_user;
    ensure!(
        !user.noforwards_my_enabled && !user.noforwards_peer_enabled,
        "此聊天限制保存媒体。"
    );
    ensure!(PeerId::user(user.id) == Some(reference.id), StalePeerRef);
    Ok(())
}

async fn fetch_media(
    client: &Client,
    peer: PeerRef,
    locator: &Locator,
    mid: i32,
    expected: Option<i64>,
    kind: &str,
) -> Result<Media> {
    if locator.story {
        let tl::enums::stories::Stories::Stories(result) = client
            .invoke(&tl::functions::stories::GetStoriesById {
                peer: peer.into(),
                id: vec![mid],
            })
            .await
            .map_err(peer_rpc_error)?;
        for story in result.stories {
            if let tl::enums::StoryItem::Item(item) = story
                && item.id == mid
            {
                ensure!(!item.noforwards, "这条动态限制保存媒体。");
                ensure!(!item.min, NeedsLink);
                return media_info(item.media, expected, kind);
            }
        }
        bail!(NeedsLink);
    }

    let direct = if mid > 0 {
        match client.get_messages_by_id(peer, &[mid]).await {
            Ok(mut messages) => messages.pop().flatten(),
            Err(InvocationError::Rpc(e))
                if expected.is_some()
                    && matches!(e.name.as_str(), "MSG_ID_INVALID" | "MESSAGE_ID_INVALID") =>
            {
                None
            }
            Err(error) => return Err(peer_rpc_error(error)),
        }
    } else {
        None
    };
    if let Some(message) = direct
        && let tl::enums::Message::Message(item) = message.raw
    {
        ensure!(
            PeerId::from(&item.peer_id) == peer.id && item.id == mid,
            NeedsLink
        );
        check_message(peer.id, item.noforwards, item.ttl_period)?;
        if expected.is_none() || item.media.as_ref().and_then(media_id) == expected {
            return media_info(item.media.ok_or(NeedsLink)?, expected, kind);
        }
    }

    // Album items share consecutive message IDs near the anchor. Fetch one
    // bounded neighborhood in a single RPC, then a bounded recent window
    // (covering media-only locators with mid == 0 or non-adjacent grouping).
    let wanted = expected.ok_or(NeedsLink)?;
    if mid > 0 {
        let ids: Vec<i32> = (-10..=10)
            .filter_map(|delta| mid.checked_add(delta).filter(|&id| id > 0))
            .collect();
        for candidate in client
            .get_messages_by_id(peer, &ids)
            .await
            .map_err(peer_rpc_error)?
            .into_iter()
            .flatten()
        {
            if let Some(media) =
                match_media_candidate(&candidate.raw, peer.id, wanted, expected, kind)?
            {
                return Ok(media);
            }
        }
    }
    let mut recent = client.iter_messages(peer).limit(RECOVERY_SCAN_LIMIT);
    while let Some(candidate) = recent.next().await.map_err(peer_rpc_error)? {
        if let Some(media) = match_media_candidate(&candidate.raw, peer.id, wanted, expected, kind)?
        {
            return Ok(media);
        }
    }
    bail!(NeedsLink)
}

fn match_media_candidate(
    raw: &tl::enums::Message,
    peer_id: PeerId,
    wanted: i64,
    expected: Option<i64>,
    kind: &str,
) -> Result<Option<Media>> {
    let tl::enums::Message::Message(item) = raw else {
        return Ok(None);
    };
    if PeerId::from(&item.peer_id) != peer_id
        || item.media.as_ref().and_then(media_id) != Some(wanted)
    {
        return Ok(None);
    }
    check_message(peer_id, item.noforwards, item.ttl_period)?;
    Ok(Some(media_info(
        item.media.clone().ok_or(NeedsLink)?,
        expected,
        kind,
    )?))
}

fn media_id(media: &MessageMedia) -> Option<i64> {
    match media {
        MessageMedia::Document(item) => Some(item.document.as_ref()?.id()),
        MessageMedia::Photo(item) => Some(item.photo.as_ref()?.id()),
        _ => None,
    }
}

fn check_message(peer: PeerId, noforwards: bool, ttl_period: Option<i32>) -> Result<()> {
    ensure!(ttl_period.is_none(), "这条消息会自动销毁。");
    // Use the peer resolved by Telegram, including for usernames and pasted links.
    ensure!(
        !noforwards || matches!(peer.kind(), PeerKind::Chat | PeerKind::Channel),
        "这条消息限制保存媒体。"
    );
    Ok(())
}

pub async fn resolve(client: &Client, index: &PeerIndex, locator: &Locator) -> Result<Media> {
    let mid = locator.message_id;
    let expected = (!locator.media_id.is_empty())
        .then(|| signed_id(&locator.media_id))
        .transpose()?;
    ensure!(
        mid > 0 || (mid == 0 && !locator.story && expected.is_some()),
        NeedsLink
    );
    let kind = locator.kind.as_str();
    ensure!(matches!(kind, "video" | "audio" | "image"), NeedsLink);
    // Web locators carry numeric peer IDs. A cached peer reference saves one
    // RPC round-trip; stale entries fall back to the full lookup path.
    if !locator.story && !locator.peer.starts_with('@') {
        let id = PeerId::from_bot_api_dialog_id(signed_id(&locator.peer)?).ok_or(NeedsLink)?;
        if let Some(reference) = index.get(id) {
            let is_user = reference.id.kind() == PeerKind::User;
            let check = async {
                if is_user {
                    check_user(client, reference).await
                } else {
                    Ok(())
                }
            };
            let fetch = fetch_media(client, reference, locator, mid, expected, kind);
            let (checked, fetched) = tokio::join!(check, fetch);
            match checked.and_then(|_| fetched) {
                Ok(media) => return Ok(media),
                Err(error) if error.is::<StalePeerRef>() => index.forget(id),
                // Plain NeedsLink is a media/message mismatch at a valid peer;
                // never forget the peer or repeat the media search for it.
                Err(error) => return Err(error),
            }
        }
    }
    let slow: Result<Media> = async {
        let (peer, is_user) = peer_reference(client, index, locator).await?;
        let check = async {
            if is_user {
                check_user(client, peer).await
            } else {
                Ok(())
            }
        };
        let fetch = fetch_media(client, peer, locator, mid, expected, kind);
        let (checked, fetched) = tokio::join!(check, fetch);
        checked?;
        fetched
    }
    .await;
    match slow {
        Err(error) if error.is::<StalePeerRef>() => Err(NeedsLink.into()),
        other => other,
    }
}

fn media_info(content: MessageMedia, expected: Option<i64>, kind: &str) -> Result<Media> {
    let (id, name, mime, bytes, dc_id, location) = match content {
        MessageMedia::Document(item) => {
            ensure!(item.ttl_seconds.is_none(), "不支持阅后即焚媒体。");
            let Some(tl::enums::Document::Document(mut doc)) = item.document else {
                bail!(NeedsLink)
            };
            doc.mime_type.make_ascii_lowercase();
            let name = doc
                .attributes
                .into_iter()
                .find_map(|attr| match attr {
                    tl::enums::DocumentAttribute::Filename(attr) => Some(attr.file_name),
                    _ => None,
                })
                .unwrap_or_default();
            let location = tl::types::InputDocumentFileLocation {
                id: doc.id,
                access_hash: doc.access_hash,
                file_reference: doc.file_reference,
                thumb_size: String::new(),
            };
            (
                doc.id,
                name,
                doc.mime_type,
                doc.size,
                doc.dc_id,
                location.into(),
            )
        }
        MessageMedia::Photo(item) => {
            ensure!(item.ttl_seconds.is_none(), "不支持阅后即焚媒体。");
            let Some(tl::enums::Photo::Photo(photo)) = item.photo else {
                bail!(NeedsLink)
            };
            let (_, thumb_size, size) = photo
                .sizes
                .into_iter()
                .filter_map(|size| {
                    let (w, h, tag, bytes) = match size {
                        tl::enums::PhotoSize::Size(s) => (s.w, s.h, s.r#type, s.size),
                        tl::enums::PhotoSize::Progressive(s) => {
                            (s.w, s.h, s.r#type, s.sizes.into_iter().max()?)
                        }
                        _ => return None,
                    };
                    (w > 0 && h > 0).then_some((i64::from(w) * i64::from(h), tag, bytes))
                })
                .max_by_key(|size| size.0)
                .ok_or(NeedsLink)?;
            let location = tl::types::InputPhotoFileLocation {
                id: photo.id,
                access_hash: photo.access_hash,
                file_reference: photo.file_reference,
                thumb_size,
            };
            (
                photo.id,
                String::new(),
                "image/jpeg".into(),
                i64::from(size),
                photo.dc_id,
                location.into(),
            )
        }
        _ => bail!(NeedsLink),
    };
    ensure!(expected.is_none_or(|wanted| wanted == id), NeedsLink);
    let (family, subtype) = mime.split_once('/').ok_or(NeedsLink)?;
    ensure!(
        family == kind
            && !subtype.is_empty()
            && subtype
                .bytes()
                .all(|b| { b.is_ascii_lowercase() || b.is_ascii_digit() || b".+-".contains(&b) }),
        NeedsLink
    );
    ensure!(
        (1..=4_i64 << 30).contains(&bytes),
        "媒体大小未知或超过 4 GiB。"
    );
    Ok(Media {
        id,
        name: filename(&name, id, &mime),
        size: bytes as u64,
        location,
        dc_id,
    })
}

fn filename(name: &str, id: i64, mime: &str) -> String {
    let ext = match mime {
        "video/mp4" => "mp4",
        "video/webm" | "audio/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/mp4" => "m4a",
        "audio/aac" => "aac",
        "audio/wav" => "wav",
        "audio/opus" => "opus",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/heic" => "heic",
        "image/bmp" => "bmp",
        _ => "bin",
    };
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let clean: String = stem
        .chars()
        .take(110)
        .map(|c| match c {
            '\0'..='\x1f'
            | '\x7f'
            | '<'
            | '>'
            | ':'
            | '"'
            | '/'
            | '\\'
            | '|'
            | '?'
            | '*'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => '_',
            _ => c,
        })
        .collect();
    let stem = clean.trim_matches([' ', '.']);
    if stem.is_empty() {
        format!("telegram-{id}.{ext}")
    } else {
        format!("{stem}.{ext}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locator() -> Locator {
        Locator {
            peer: "@old".into(),
            message_id: 1,
            media_id: "-9007199254740993".into(),
            kind: "image".into(),
            story: false,
        }
    }

    #[tokio::test]
    async fn peer_index_saves_only_dirty_changes_and_coalesces() -> Result<()> {
        static GATE: WriteGate = WriteGate::new();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("peer-cache.json");
        let index = Arc::new(PeerIndex::with_gate(&GATE));
        index.spawn_save(&path).await.unwrap();
        assert!(!path.exists());

        let peer = PeerId::channel(123).unwrap().to_ambient_ref();
        index.remember(peer);
        assert!(index.dirty.load(Ordering::Relaxed));
        index.save(&path);
        index.save(&path); // queued duplicates coalesce under gate lock
        index.spawn_save(&path).await.unwrap();
        assert_eq!(PeerIndex::load(&path).get(peer.id), Some(peer));

        index.remember(peer);
        assert!(
            !index.dirty.load(Ordering::Relaxed),
            "unchanged insert is clean"
        );
        index.forget(PeerId::channel(999).unwrap());
        assert!(
            !index.dirty.load(Ordering::Relaxed),
            "missing removal is clean"
        );
        index.forget(peer.id);
        assert!(index.dirty.load(Ordering::Relaxed));
        index.spawn_save(&path).await.unwrap();
        assert_eq!(PeerIndex::load(&path).get(peer.id), None);
        Ok(())
    }

    #[tokio::test]
    async fn peer_index_invalidate_prevents_stale_resurrection() -> Result<()> {
        static GATE: WriteGate = WriteGate::new();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("peer-cache.json");
        let peer = PeerId::channel(321).unwrap().to_ambient_ref();

        // Interleave live saves and invalidation; once both finish the file must
        // stay deleted regardless of which side acquired the gate lock first.
        for _ in 0..15 {
            let index = Arc::new(PeerIndex::with_gate(&GATE));
            index.remember(peer);
            let h1 = index.spawn_save(&path);
            let h2 = index.spawn_save(&path);
            GATE.invalidate_with(|| {
                let _ = std::fs::remove_file(&path);
            });
            let _ = tokio::join!(h1, h2);
            assert!(!path.exists(), "stale save resurrected peer cache");
        }

        // An old PeerIndex handle still alive after logout/reset can never write.
        let stale = Arc::new(PeerIndex::with_gate(&GATE));
        stale.remember(peer);
        GATE.invalidate_with(|| {
            let _ = std::fs::remove_file(&path);
        });
        stale.spawn_save(&path).await.unwrap();
        assert!(!path.exists());

        // A fresh PeerIndex on the current epoch still saves normally.
        let fresh = Arc::new(PeerIndex::with_gate(&GATE));
        fresh.remember(peer);
        fresh.spawn_save(&path).await.unwrap();
        assert_eq!(PeerIndex::load(&path).get(peer.id), Some(peer));
        Ok(())
    }

    #[test]
    fn peer_rpc_errors_are_distinguished_from_media_mismatches() {
        let rpc = |code: i32, name: &str| {
            InvocationError::Rpc(grammers_client::sender::RpcError {
                code,
                name: name.into(),
                value: None,
                caused_by: None,
            })
        };
        let peer_err = peer_rpc_error(rpc(400, "CHANNEL_INVALID"));
        assert!(peer_err.is::<StalePeerRef>() && !peer_err.is::<NeedsLink>());
        let msg_err = lookup_error(rpc(400, "MSG_ID_INVALID"));
        assert!(msg_err.is::<NeedsLink>() && !msg_err.is::<StalePeerRef>());
        assert_eq!(RECOVERY_SCAN_LIMIT, 200);
    }

    #[test]
    fn links_replace_only_the_address_and_keep_the_marked_peer_kind() {
        let original = locator();
        let link = with_link(&original, " https://t.me/c/123/8/2147483647/?single ").unwrap();
        assert_eq!(link.peer, "-1000000000123");
        assert_eq!(link.message_id, i32::MAX);
        assert!(!link.story);
        let story = with_link(&link, "t.me/Test_name/s/43").unwrap();
        assert_eq!(story.peer, "@Test_name");
        assert!(story.story);
        assert_eq!(story.message_id, 43);
        assert_eq!(story.kind, original.kind);
        assert_eq!(signed_id(&story.media_id).unwrap(), -9007199254740993);
    }

    #[test]
    fn invalid_links_cannot_redirect_or_guess_a_peer() {
        for text in [
            "t.me/42/1",
            "t.me/c/42",
            "t.me/c/0/2",
            "t.me/c/12/s/0",
            "t.me/a/01",
            "t.me/name/2147483648",
            "t.me/name/1?other",
            "https://t.me.example/a/1",
            "https://t.me/a//1",
            "t.me/name/s/4/5",
            "t.me/@name/1",
        ] {
            assert!(
                with_link(&locator(), text).is_err_and(|e| e.is::<NeedsLink>()),
                "{text}"
            );
        }
    }

    fn photo(ttl_seconds: Option<i32>) -> MessageMedia {
        tl::types::MessageMediaPhoto {
            spoiler: false,
            live_photo: false,
            video: None,
            ttl_seconds,
            photo: Some(
                tl::types::Photo {
                    id: -9007199254740993,
                    access_hash: 5,
                    file_reference: vec![9],
                    dc_id: 4,
                    has_stickers: false,
                    date: 0,
                    video_sizes: None,
                    sizes: vec![
                        tl::types::PhotoSize {
                            r#type: "x".into(),
                            w: 100,
                            h: 100,
                            size: 800,
                        }
                        .into(),
                        tl::types::PhotoSizeProgressive {
                            r#type: "y".into(),
                            w: 200,
                            h: 100,
                            sizes: vec![10, 700, 20],
                        }
                        .into(),
                    ],
                }
                .into(),
            ),
        }
        .into()
    }

    #[test]
    fn photo_uses_largest_resolution_and_complete_progressive_length() {
        let media = media_info(photo(None), Some(-9007199254740993), "image").unwrap();
        assert_eq!(media.size(), Some(700));
        assert_eq!(media.dc_id(), Some(4));
        assert_eq!(media.name, "telegram--9007199254740993.jpg");
        let tl::enums::InputFileLocation::InputPhotoFileLocation(location) = media.location else {
            panic!()
        };
        assert_eq!(location.thumb_size, "y");
        assert_eq!(location.file_reference, [9]);
    }

    #[test]
    fn restricted_messages_are_supported_only_for_non_expiring_group_and_channel_media() {
        for peer in [PeerId::chat(42).unwrap(), PeerId::channel(42).unwrap()] {
            check_message(peer, true, None).unwrap();
            assert!(check_message(peer, true, Some(60)).is_err());
            assert!(check_message(peer, false, Some(60)).is_err());
        }
        let user = PeerId::user(42).unwrap();
        assert!(check_message(user, true, None).is_err());
        check_message(user, false, None).unwrap();
    }

    #[test]
    fn self_destruct_rejection_precedes_link_fallback() {
        assert!(media_info(photo(Some(1)), Some(1), "image").is_err_and(|e| !e.is::<NeedsLink>()));
        assert!(media_info(photo(None), Some(1), "image").is_err_and(|e| e.is::<NeedsLink>()));
        assert!(media_info(photo(None), None, "audio").is_err_and(|e| e.is::<NeedsLink>()));
    }

    #[test]
    fn document_name_uses_the_verified_mime_and_removes_path_and_direction_controls() {
        assert_eq!(
            filename(" ../x:\u{202e}a\\b.exe", 4, "audio/mp4"),
            "_x__a_b.m4a"
        );
        assert_eq!(filename(".exe", 4, "video/unknown"), "telegram-4.bin");
    }
}
