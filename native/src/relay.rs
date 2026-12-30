// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsStr,
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, ensure};
use tempfile::NamedTempFile;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::{self, JoinSet},
    time::{interval, timeout},
};

const MAX_SIZE: u64 = 4 * 1024 * 1024 * 1024;
// Match resolve.js. A bounded GET must be entirely readable before its 206.
pub(crate) const RANGE_WINDOW: u64 = 1024 * 1024;
const IDLE: Duration = Duration::from_secs(30 * 60);
const MAX_CACHE_ROOTS: usize = 32;
const MAX_WRITERS: usize = 16;
const LOCK: &str = ".relay-lock";
const CACHE_DIR: &str = ".fluxdown-telegram-cache";
const STATE_FILE: &str = "relay-state.json";
const STATE_VERSION: u32 = 1;
const PERSIST_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStats {
    bytes: u64,
    reclaimable: u64,
    removed: u64,
    removed_files: usize,
    files: usize,
}

struct CacheFile {
    path: PathBuf,
}

impl CacheFile {
    fn reopen(&self) -> io::Result<fs::File> {
        fs::OpenOptions::new().read(true).open(&self.path)
    }
}

fn random_cache_name() -> io::Result<String> {
    let mut bytes = [0; 12];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    let mut name = String::with_capacity(30);
    name.push_str("stream-");
    for byte in bytes {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".part");
    Ok(name)
}

fn valid_cache_name(name: &str) -> bool {
    let Some(hex) = name
        .strip_prefix("stream-")
        .and_then(|rest| rest.strip_suffix(".part"))
    else {
        return false;
    };
    hex.len() == 24
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn cache_root(root: &str) -> Option<PathBuf> {
    let path = PathBuf::from(root);
    (path.is_absolute() && path.file_name() == Some(OsStr::new(CACHE_DIR))).then_some(path)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().min(u64::MAX as u128) as u64
        })
}

fn create_cache_file(root: &Path) -> io::Result<(CacheFile, fs::File)> {
    fs::create_dir_all(root)?;
    for _ in 0..32 {
        let path = root.join(random_cache_name()?);
        #[cfg(windows)]
        let file = {
            use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
            use windows_sys::Win32::{
                Storage::FileSystem::FILE_ATTRIBUTE_TEMPORARY,
                System::{IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE},
            };
            match fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .custom_flags(FILE_ATTRIBUTE_TEMPORARY)
                .open(&path)
            {
                Ok(file) => {
                    // Avoid zero-filling gigabytes when a distant range arrives first.
                    // Unsupported volumes still work: Available alone controls reads.
                    let mut returned = 0;
                    // SAFETY: live synchronous file handle, no input/output buffers;
                    // the byte count stays valid for the duration of the call.
                    unsafe {
                        DeviceIoControl(
                            file.as_raw_handle(),
                            FSCTL_SET_SPARSE,
                            std::ptr::null(),
                            0,
                            std::ptr::null_mut(),
                            0,
                            &mut returned,
                            std::ptr::null_mut(),
                        );
                    }
                    file
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        #[cfg(not(windows))]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;
            match fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        return Ok((CacheFile { path }, file));
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "无法创建推流缓存文件",
    ))
}

fn open_cache_file(
    path: &Path,
    ranges: BTreeMap<u64, u64>,
) -> io::Result<(CacheFile, fs::File, Available)> {
    let max_end = ranges.last_key_value().map(|(_, &end)| end).unwrap_or(0);
    let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    if length < max_end {
        return Err(io::Error::other("incomplete cache file"));
    }
    if length > max_end {
        file.set_len(max_end)?;
    }
    Ok((
        CacheFile {
            path: path.to_path_buf(),
        },
        file,
        Available {
            ranges,
            ..Available::default()
        },
    ))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateFile {
    version: u32,
    #[serde(default)]
    roots: Vec<String>,
    partials: Vec<PartialRecord>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialRecord {
    key: MediaKey,
    root: String,
    file: String,
    ranges: Vec<(u64, u64)>,
    written: u64,
    saved_at: u64,
    owner: String,
    #[serde(default)]
    complete: bool,
}

fn write_state_file(path: &Path, state: &StateFile) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::other("invalid relay state path"));
    };
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, state).map_err(io::Error::other)?;
    file.as_file_mut().flush()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn validate_ranges(ranges: &[(u64, u64)], size: u64) -> Option<BTreeMap<u64, u64>> {
    if ranges.is_empty() || size == 0 || size > MAX_SIZE {
        return None;
    }
    let mut merged = BTreeMap::new();
    let mut previous_end = 0u64;
    for &(start, end) in ranges {
        if start >= end || end > size || start < previous_end {
            return None;
        }
        if start == previous_end
            && let Some((&prev_start, &prev_end)) = merged.last_key_value()
            && prev_end == start
        {
            merged.remove(&prev_start);
            merged.insert(prev_start, end);
        } else {
            merged.insert(start, end);
        }
        previous_end = end;
    }
    Some(merged)
}

#[derive(Clone)]
pub struct Relay {
    port: u16,
    state: Arc<State>,
    _shutdown: watch::Sender<()>,
}

// A thumbnail and a full document may have the same numeric ID.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaKey {
    pub id: i64,
    pub photo_size: Option<String>,
    pub size: u64,
}

struct Partial {
    owner: Arc<str>,
    file: Arc<CacheFile>,
    written: u64,
    ranges: BTreeMap<u64, u64>,
    saved: Instant,
    saved_ms: u64,
}

struct State {
    jobs: Mutex<HashMap<Arc<str>, Job>>,
    partials: Mutex<HashMap<MediaKey, Partial>>,
    opening: Mutex<BTreeSet<PathBuf>>,
    roots: Mutex<BTreeSet<PathBuf>>,
    state_path: PathBuf,
    persist_lock: Mutex<()>,
}

// A partial remains protected while it moves from the index to an active writer.
struct OpeningCache<'a> {
    state: &'a State,
    path: PathBuf,
}

impl Drop for OpeningCache<'_> {
    fn drop(&mut self) {
        self.state.opening.lock().unwrap().remove(&self.path);
    }
}

// Disjoint, merged byte ranges. A later range can be readable while the
// beginning is missing. The last write can fill a hole far from the tail.
#[derive(Default)]
struct Available {
    ranges: BTreeMap<u64, u64>,
    commit_byte: Option<u64>,
    cancelled: bool,
    complete: bool,
}

impl Available {
    fn bytes(&self) -> u64 {
        self.ranges.iter().map(|(start, end)| end - start).sum()
    }

    fn end_at(&self, pos: u64) -> u64 {
        self.ranges
            .range(..=pos)
            .next_back()
            .map_or(0, |(_, end)| *end)
    }

    fn readable_end(&self, pos: u64) -> u64 {
        let end = self.end_at(pos);
        match self.commit_byte {
            Some(byte) if pos <= byte => end.min(byte),
            _ => end,
        }
    }

    fn insert(&mut self, mut start: u64, mut end: u64) {
        if let Some((&prev, &until)) = self.ranges.range(..start).next_back() {
            if until == start {
                self.ranges.remove(&prev);
                start = prev;
            }
        }
        if let Some(next) = self.ranges.remove(&end) {
            end = next;
        }
        self.ranges.insert(start, end);
    }
}

#[derive(Clone)]
struct Job {
    owner: Arc<str>,
    file: Arc<CacheFile>,
    media: Option<MediaKey>,
    size: u64,
    available: watch::Sender<Available>,
    demand: Arc<crate::chunks::Demand>,
}

pub struct Writer {
    file: File,
    relay: Relay,
    key: Arc<str>,
    available: watch::Sender<Available>,
    demand: Arc<crate::chunks::Demand>,
    position: u64,
    size: u64,
    written: u64,
    finished: bool,
    media: Option<MediaKey>,
    last_persist: Option<Instant>,
}

impl State {
    // Only older installations kept run directories under the private data directory.
    fn clean_legacy(root: &Path) {
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry.file_name().as_encoded_bytes().starts_with(b"run-")
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            // A second helper can share the root. Only reclaim unlocked runs;
            // older relays without a lease used a two-hour grace period.
            let stale = match fs::File::options()
                .write(true)
                .open(entry.path().join(LOCK))
            {
                Ok(file) => file.try_lock().is_ok(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| {
                        t.elapsed()
                            .is_ok_and(|age| age >= Duration::from_secs(7200))
                    })
                }
                Err(_) => false,
            };
            if stale {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    fn load(path: &Path) -> (HashMap<MediaKey, Partial>, BTreeSet<PathBuf>, bool) {
        let Ok(bytes) = fs::read(path) else {
            return (HashMap::new(), BTreeSet::new(), false);
        };
        let Ok(saved) = serde_json::from_slice::<StateFile>(&bytes) else {
            return (HashMap::new(), BTreeSet::new(), true);
        };
        if saved.version != STATE_VERSION {
            return (HashMap::new(), BTreeSet::new(), true);
        }
        let now_ms = unix_ms();
        let mut roots: BTreeSet<PathBuf> = saved
            .roots
            .into_iter()
            .filter_map(|root| cache_root(&root))
            .take(MAX_CACHE_ROOTS)
            .collect();
        let mut partials: HashMap<MediaKey, Partial> = HashMap::new();
        for record in saved.partials {
            let Some(root) = cache_root(&record.root) else {
                continue;
            };
            if roots.len() < MAX_CACHE_ROOTS || roots.contains(&root) {
                roots.insert(root.clone());
            }
            if !valid_cache_name(&record.file) || record.owner.len() > 256 {
                continue;
            }
            if record.key.size == 0
                || record.key.size > MAX_SIZE
                || record
                    .key
                    .photo_size
                    .as_ref()
                    .is_some_and(|size| size.len() > 64)
            {
                continue;
            }
            let file_path = root.join(&record.file);
            if !file_path.is_file() {
                continue;
            }
            if record.complete {
                let _ = fs::remove_file(&file_path);
                continue;
            }
            let Some(ranges) = validate_ranges(&record.ranges, record.key.size) else {
                let _ = fs::remove_file(&file_path);
                continue;
            };
            let written: u64 = ranges.iter().map(|(start, end)| end - start).sum();
            if record.written != written || written == 0 {
                let _ = fs::remove_file(&file_path);
                continue;
            }
            let age = now_ms.saturating_sub(record.saved_at);
            if age >= IDLE.as_millis() as u64 {
                let _ = fs::remove_file(&file_path);
                continue;
            }
            let Ok(handle) = fs::OpenOptions::new().write(true).open(&file_path) else {
                let _ = fs::remove_file(&file_path);
                continue;
            };
            let Ok(length) = handle.metadata().map(|meta| meta.len()) else {
                let _ = fs::remove_file(&file_path);
                continue;
            };
            let max_end = ranges.last_key_value().map(|(_, &end)| end).unwrap_or(0);
            if length < max_end || (length > max_end && handle.set_len(max_end).is_err()) {
                let _ = fs::remove_file(&file_path);
                continue;
            }
            drop(handle);
            let saved = Instant::now()
                .checked_sub(Duration::from_millis(age))
                .unwrap_or_else(Instant::now);
            let partial = Partial {
                owner: record.owner.into(),
                file: Arc::new(CacheFile { path: file_path }),
                written,
                ranges,
                saved,
                saved_ms: record.saved_at,
            };
            if let Some(previous) = partials.get(&record.key) {
                if (previous.written, previous.saved_ms) >= (partial.written, partial.saved_ms) {
                    let _ = fs::remove_file(&partial.file.path);
                    continue;
                }
                let previous_path = previous.file.path.clone();
                partials.insert(record.key, partial);
                let _ = fs::remove_file(previous_path);
            } else {
                partials.insert(record.key, partial);
            }
        }
        (partials, roots, true)
    }

    fn snapshot(
        &self,
        jobs: &HashMap<Arc<str>, Job>,
        partials: &HashMap<MediaKey, Partial>,
        roots: Vec<String>,
    ) -> StateFile {
        let now_ms = unix_ms();
        let mut records: HashMap<MediaKey, PartialRecord> = HashMap::new();
        for (key, partial) in partials {
            if partial.written == 0 || partial.ranges.is_empty() {
                continue;
            }
            let Some(root) = partial.file.path.parent() else {
                continue;
            };
            let Some(file) = partial.file.path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            records.insert(
                key.clone(),
                PartialRecord {
                    key: key.clone(),
                    root: root.to_string_lossy().into_owned(),
                    file: file.to_owned(),
                    ranges: partial
                        .ranges
                        .iter()
                        .map(|(&start, &end)| (start, end))
                        .collect(),
                    written: partial.written,
                    saved_at: partial.saved_ms,
                    owner: partial.owner.to_string(),
                    complete: false,
                },
            );
        }
        for job in jobs.values() {
            let Some(key) = &job.media else {
                continue;
            };
            let Some(root) = job.file.path.parent() else {
                continue;
            };
            let Some(file) = job.file.path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let available = job.available.borrow();
            let ranges: Vec<(u64, u64)> = available
                .ranges
                .iter()
                .map(|(&start, &end)| (start, end))
                .collect();
            let written = available.bytes();
            if available.complete {
                if records.contains_key(key) || written == 0 || ranges.is_empty() {
                    continue;
                }
                records.insert(
                    key.clone(),
                    PartialRecord {
                        key: key.clone(),
                        root: root.to_string_lossy().into_owned(),
                        file: file.to_owned(),
                        ranges,
                        written,
                        saved_at: now_ms,
                        owner: job.owner.to_string(),
                        complete: true,
                    },
                );
                continue;
            }
            if available.cancelled || written == 0 || ranges.is_empty() {
                continue;
            }
            if records
                .get(key)
                .is_some_and(|existing| existing.complete || existing.written >= written)
            {
                continue;
            }
            records.insert(
                key.clone(),
                PartialRecord {
                    key: key.clone(),
                    root: root.to_string_lossy().into_owned(),
                    file: file.to_owned(),
                    ranges,
                    written,
                    saved_at: now_ms,
                    owner: job.owner.to_string(),
                    complete: false,
                },
            );
        }
        let mut partials: Vec<PartialRecord> = records.into_values().collect();
        partials.sort_by(|left, right| {
            (left.key.id, left.key.size, left.saved_at, &left.file).cmp(&(
                right.key.id,
                right.key.size,
                right.saved_at,
                &right.file,
            ))
        });
        StateFile {
            version: STATE_VERSION,
            roots,
            partials,
        }
    }

    fn roots_snapshot(&self) -> Vec<String> {
        self.roots
            .lock()
            .unwrap()
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    fn remember_root(&self, root: PathBuf) -> bool {
        let mut roots = self.roots.lock().unwrap();
        roots.len() < MAX_CACHE_ROOTS && roots.insert(root)
    }

    // Hard-killed runs cannot drop active writers, leaving unindexed stream-*.part
    // files. Reclaim only old, untracked regular files of our exact name pattern.
    fn sweep_orphans(&self) -> CacheStats {
        let roots: Vec<PathBuf> = self.roots.lock().unwrap().iter().cloned().collect();
        let mut stats = CacheStats::default();
        for root in roots {
            let Ok(entries) = fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.take(4096).flatten() {
                let name = entry.file_name();
                if !name.to_str().is_some_and(valid_cache_name) {
                    continue;
                }
                // Do not follow symlinks; the age guard also protects fresh files
                // belonging to another helper sharing this download directory.
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.is_file()
                    || !meta
                        .modified()
                        .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age >= IDLE))
                {
                    continue;
                }
                let jobs = self.jobs.lock().unwrap();
                let partials = self.partials.lock().unwrap();
                let opening = self.opening.lock().unwrap();
                if jobs.values().any(|job| job.file.path == path)
                    || partials.values().any(|partial| partial.file.path == path)
                    || opening.contains(&path)
                {
                    continue;
                }
                if fs::remove_file(&path).is_ok() {
                    stats.removed += meta.len();
                    stats.removed_files += 1;
                    if stats.removed_files >= 256 {
                        return stats;
                    }
                }
            }
        }
        stats
    }

    fn persist(&self) -> io::Result<()> {
        let _guard = self.persist_lock.lock().unwrap();
        let roots = self.roots_snapshot();
        let snapshot = {
            let jobs = self.jobs.lock().unwrap();
            let partials = self.partials.lock().unwrap();
            self.snapshot(&jobs, &partials, roots)
        };
        // Serialize/write/rename without holding jobs or partials, so HTTP
        // lookups and cache queries never wait on disk I/O.
        write_state_file(&self.state_path, &snapshot)
    }

    async fn persist_async(self: &Arc<Self>) {
        let state = Arc::clone(self);
        let _ = task::spawn_blocking(move || state.persist()).await;
    }

    fn expire(&self, now: Instant) {
        let now_ms = unix_ms();
        let mut removed = Vec::new();
        {
            let mut partials = self.partials.lock().unwrap();
            partials.retain(|_, partial| {
                let expired = now.duration_since(partial.saved) >= IDLE
                    || now_ms.saturating_sub(partial.saved_ms) >= IDLE.as_millis() as u64;
                if expired {
                    removed.push(partial.file.path.clone());
                }
                !expired
            });
        }
        if !removed.is_empty() {
            for path in removed {
                let _ = fs::remove_file(path);
            }
            let _ = self.persist();
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let jobs = self.jobs.get_mut().unwrap();
        for job in jobs.values() {
            let _ = fs::remove_file(&job.file.path);
        }
    }
}

impl Relay {
    pub async fn start(legacy_root: &Path, state_dir: &Path) -> Result<Self> {
        let legacy_root = legacy_root.to_owned();
        task::spawn_blocking(move || State::clean_legacy(&legacy_root)).await?;
        let state_path = state_dir.join(STATE_FILE);
        let (partials, roots, existed) = State::load(&state_path);
        let state = Arc::new(State {
            jobs: Mutex::new(HashMap::new()),
            partials: Mutex::new(partials),
            opening: Mutex::default(),
            roots: Mutex::new(roots),
            state_path,
            persist_lock: Mutex::new(()),
        });
        let sweep_state = state.clone();
        let _ = task::spawn_blocking(move || sweep_state.sweep_orphans()).await;
        if existed {
            let _ = state.persist();
        }
        let listener = bind().await?;
        let port = listener.local_addr()?.port();
        let (shutdown, stop) = watch::channel(());
        tokio::spawn(listen(listener, state.clone(), stop));
        Ok(Self {
            port,
            state,
            _shutdown: shutdown,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn flush_state(&self) {
        let _ = self.state.persist();
    }

    pub fn register_cache_root(&self, save_dir: &Path) {
        if !save_dir.is_absolute() {
            return;
        }
        if self.state.remember_root(save_dir.join(CACHE_DIR)) {
            let state = self.state.clone();
            task::spawn_blocking(move || state.persist());
        }
    }

    pub fn clear_partials(&self) {
        let removed: Vec<PathBuf> = {
            let mut partials = self.state.partials.lock().unwrap();
            partials
                .drain()
                .map(|(_, partial)| partial.file.path.clone())
                .collect()
        };
        for path in removed {
            let _ = fs::remove_file(path);
        }
        let _ = self.state.persist();
    }

    pub fn discard(&self, owner: &str) {
        let mut removed = Vec::new();
        {
            let mut jobs = self.state.jobs.lock().unwrap();
            jobs.retain(|_, job| {
                if job.owner.as_ref() != owner {
                    return true;
                }
                job.available.send_modify(|state| state.cancelled = true);
                removed.push(job.file.path.clone());
                false
            });
        }
        {
            let mut partials = self.state.partials.lock().unwrap();
            partials.retain(|_, partial| {
                if partial.owner.as_ref() != owner {
                    return true;
                }
                removed.push(partial.file.path.clone());
                false
            });
        }
        for path in removed {
            let _ = fs::remove_file(path);
        }
        let _ = self.state.persist();
    }

    pub fn cache_stats(&self, clear: bool) -> CacheStats {
        let mut stats = CacheStats::default();
        let mut index_changed = false;
        // Finished writers may still be queued in FluxDown. Only failed transfers
        // with no live reader are disposable before the engine confirms delivery.
        {
            let jobs = self.state.jobs.lock().unwrap();
            for job in jobs.values() {
                stats.files += 1;
                stats.bytes += job.available.borrow().bytes();
            }
        }
        {
            let mut partials = self.state.partials.lock().unwrap();
            partials.retain(|_, partial| {
                let idle = Arc::strong_count(&partial.file) == 1;
                if clear && idle {
                    match fs::remove_file(&partial.file.path) {
                        Ok(()) => {
                            stats.removed += partial.written;
                            stats.removed_files += 1;
                            index_changed = true;
                            return false;
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            index_changed = true;
                            return false;
                        }
                        Err(_) => {}
                    }
                }
                stats.files += 1;
                stats.bytes += partial.written;
                if idle {
                    stats.reclaimable += partial.written;
                }
                true
            });
        }
        if index_changed {
            let _ = self.state.persist();
        }
        if clear {
            let orphans = self.state.sweep_orphans();
            stats.removed += orphans.removed;
            stats.removed_files += orphans.removed_files;
        }
        stats
    }

    pub async fn resume(&self, owner: &str, key: &MediaKey, save_dir: &Path) -> Result<Writer> {
        self.open_writer(owner, key.size, Some(key), save_dir).await
    }

    #[cfg(test)]
    pub async fn create(&self, size: u64, save_dir: &Path) -> Result<Writer> {
        self.open_writer("test", size, None, save_dir).await
    }

    async fn open_writer(
        &self,
        owner: &str,
        size: u64,
        media_key: Option<&MediaKey>,
        save_dir: &Path,
    ) -> Result<Writer> {
        ensure!(size <= MAX_SIZE, "媒体文件超过 4 GiB 上限");
        ensure!(
            save_dir.is_absolute(),
            "请在 FluxDown 设置中选择有效的默认下载目录。"
        );
        {
            let jobs = self.state.jobs.lock().unwrap();
            let active = jobs
                .values()
                .filter(|job| !job.available.borrow().complete)
                .count();
            ensure!(active < MAX_WRITERS, "中继任务已满，请稍后再试");
            // Only the engine can confirm completion. A full GET can still be
            // followed by verification or a retry, even after a long queue delay.
            ensure!(
                jobs.len() < 128,
                "等待 FluxDown 读取的文件过多，请先完成已有下载。"
            );
        }
        let root = save_dir.join(CACHE_DIR);
        self.state.remember_root(root.clone());
        let (partial, opening) = media_key.map_or((None, None), |key| {
            let mut partials = self.state.partials.lock().unwrap();
            let partial = partials.remove(key);
            let opening = partial.as_ref().map(|partial| {
                let path = partial.file.path.clone();
                self.state.opening.lock().unwrap().insert(path.clone());
                OpeningCache {
                    state: &self.state,
                    path,
                }
            });
            (partial, opening)
        });
        let media = media_key.cloned();
        let mut bytes = [0; 24];
        getrandom::fill(&mut bytes).map_err(|e| anyhow!("无法生成中继密钥：{e}"))?;
        let mut key = String::with_capacity(48);
        for byte in bytes {
            write!(key, "{byte:02x}")?;
        }
        let key: Arc<str> = key.into();
        let (cache, file, initial) = task::spawn_blocking(move || -> io::Result<_> {
            let mut stale = Vec::new();
            if let Some(partial) = partial {
                let path = partial.file.path.clone();
                if path.parent() == Some(root.as_path())
                    && partial.written > 0
                    && !partial.ranges.is_empty()
                {
                    match open_cache_file(&path, partial.ranges) {
                        Ok((cache, file, initial)) => {
                            return Ok((cache, file, initial));
                        }
                        Err(_) => stale.push(path),
                    }
                } else {
                    stale.push(path);
                }
            }
            let (cache, file) = create_cache_file(&root)?;
            for path in stale {
                let _ = fs::remove_file(path);
            }
            Ok((cache, file, Available::default()))
        })
        .await?
        .context("无法写入推流缓存，请检查 FluxDown 默认下载目录及其写入权限。")?;
        let written = initial.bytes();
        let (available, _) = watch::channel(initial);
        let demand = Arc::new(crate::chunks::Demand::default());
        {
            let mut jobs = self.state.jobs.lock().unwrap();
            jobs.insert(
                key.clone(),
                Job {
                    owner: owner.into(),
                    file: Arc::new(cache),
                    media: media.clone(),
                    size,
                    available: available.clone(),
                    demand: demand.clone(),
                },
            );
        }
        drop(opening);
        if media.is_some() {
            self.state.persist_async().await;
        }
        Ok(Writer {
            file: File::from_std(file),
            relay: self.clone(),
            key,
            available,
            demand,
            position: 0,
            size,
            written,
            finished: false,
            media,
            last_persist: None,
        })
    }
}

impl Writer {
    pub fn written(&self) -> u64 {
        self.written
    }

    pub fn plan(&self, parallelism: usize) -> Result<crate::chunks::Plan> {
        crate::chunks::Plan::new(self.size, &self.available.borrow().ranges, parallelism)
    }

    pub fn demand(&self) -> Arc<crate::chunks::Demand> {
        Arc::clone(&self.demand)
    }

    // Unfinished writers retain their completed ranges for a retry. Cancellation
    // deletes the cache through discard; never reuse the old HTTP key.
    pub fn suspend(mut self, key: MediaKey) {
        self.media = Some(key);
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    #[cfg(test)]
    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        self.write_at(self.written, data).await
    }

    pub async fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let limit = if self.size == 0 { MAX_SIZE } else { self.size };
        let len = data.len() as u64;
        ensure!(
            len > 0 && offset <= limit && len <= limit - offset,
            "媒体数据超出大小限制"
        );
        let end = offset + len;
        {
            let state = self.available.borrow();
            ensure!(!state.cancelled, "推流已中止");
            ensure!(
                state.end_at(offset) <= offset && state.ranges.range(offset..end).next().is_none(),
                "媒体分块重复"
            );
        }
        if self.position != offset {
            self.file.seek(io::SeekFrom::Start(offset)).await?;
        }
        self.file.write_all(data).await?;
        self.file.flush().await?;
        self.position = end;
        self.written += len;
        self.available.send_modify(|state| {
            state.insert(offset, end);
            // Gate the write completing coverage, not an unrelated tail reader.
            if self.written == self.size {
                state.commit_byte = Some(end - 1);
            }
        });
        if self.media.is_some() {
            let now = Instant::now();
            if self
                .last_persist
                .is_none_or(|last| now.duration_since(last) >= PERSIST_INTERVAL)
            {
                self.last_persist = Some(now);
                self.relay.state.persist_async().await;
            }
        }
        Ok(())
    }

    pub async fn finish(mut self) -> Result<()> {
        ensure!(
            self.written > 0
                && self.available.borrow().end_at(0) == self.written
                && (self.size == 0 || self.written == self.size),
            "媒体数据不完整"
        );
        {
            let mut jobs = self.relay.state.jobs.lock().unwrap();
            let job = jobs
                .get_mut(&self.key)
                .ok_or_else(|| anyhow!("推流已中止"))?;
            job.size = self.written;
            self.available.send_modify(|state| {
                state.commit_byte = None;
                state.complete = true;
            });
            self.finished = true;
        }
        if self.media.is_some() {
            self.relay.state.persist_async().await;
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let state = &self.relay.state;
        let mut jobs = state.jobs.lock().unwrap();
        let Some(job) = jobs.remove(&self.key) else {
            return;
        };
        let mut ranges = BTreeMap::new();
        job.available.send_modify(|available| {
            available.cancelled = true;
            ranges = std::mem::take(&mut available.ranges);
        });
        let mut delete_paths = Vec::new();
        let mut keep = false;
        if let Some(media) = self.media.clone() {
            let written = self.written;
            if media.size > 0 && written > 0 && written <= media.size && !ranges.is_empty() {
                let mut partials = state.partials.lock().unwrap();
                let replace = partials
                    .get(&media)
                    .is_none_or(|previous| previous.written < written);
                if replace {
                    if let Some(previous) = partials.remove(&media) {
                        delete_paths.push(previous.file.path.clone());
                    }
                    if partials.len() >= MAX_WRITERS
                        && let Some(oldest) = partials
                            .iter()
                            .min_by_key(|(_, partial)| partial.saved)
                            .map(|(key, _)| key.clone())
                        && let Some(previous) = partials.remove(&oldest)
                    {
                        delete_paths.push(previous.file.path.clone());
                    }
                    partials.insert(
                        media,
                        Partial {
                            owner: job.owner.clone(),
                            file: job.file.clone(),
                            written,
                            ranges,
                            saved: Instant::now(),
                            saved_ms: unix_ms(),
                        },
                    );
                    keep = true;
                }
            }
        }
        drop(jobs);
        if !keep {
            delete_paths.push(job.file.path.clone());
        }
        for path in delete_paths {
            let _ = fs::remove_file(path);
        }
        if self.media.is_some() {
            let _ = state.persist();
        }
    }
}

async fn bind() -> io::Result<TcpListener> {
    use io::ErrorKind::{AddrInUse, PermissionDenied};
    for port in 47836..=47846 {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Err(e) if matches!(e.kind(), AddrInUse | PermissionDenied) => continue,
            result => return result,
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await
}

async fn listen(listener: TcpListener, state: Arc<State>, mut stop: watch::Receiver<()>) {
    let host: Arc<str> = listener.local_addr().unwrap().to_string().into();
    let mut sweep = interval(Duration::from_secs(30));
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            _ = sweep.tick() => {
                state.expire(Instant::now());
                state.sweep_orphans();
            }
            _ = clients.join_next(), if !clients.is_empty() => {},
            incoming = listener.accept(), if clients.len() < 2 * 512 => {
                match incoming {
                    Ok((socket, _)) => {
                        clients.spawn(handle(socket, host.clone(), state.clone()));
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        }
    }
}

const BAD_REQUEST: &str = "400 Bad Request";
const NOT_FOUND: &str = "404 Not Found";

struct Request<'a> {
    head: bool,
    key: &'a str,
    range: Option<&'a str>,
}

impl<'a> Request<'a> {
    fn parse(input: &'a [u8], host: &str) -> Result<Self, &'static str> {
        let mut lines = std::str::from_utf8(input)
            .map_err(|_| BAD_REQUEST)?
            .split("\r\n");
        let mut parts = lines.next().ok_or(BAD_REQUEST)?.split(' ');
        let method = parts.next().ok_or(BAD_REQUEST)?;
        let target = parts.next().ok_or(BAD_REQUEST)?;
        if !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")) || parts.next().is_some() {
            return Err(BAD_REQUEST);
        }
        let mut valid_host = false;
        let mut range = None;
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(BAD_REQUEST)?;
            if name.is_empty()
                || name.bytes().any(|b| !b.is_ascii_graphic())
                || value.contains(['\r', '\n', '\0'])
            {
                return Err(BAD_REQUEST);
            }
            let value = value.trim_matches([' ', '\t']);
            if name.eq_ignore_ascii_case("host") {
                if valid_host || value != host {
                    return Err("403 Forbidden");
                }
                valid_host = true;
            } else if name.eq_ignore_ascii_case("origin")
                || name.eq_ignore_ascii_case("sec-fetch-site")
            {
                return Err("403 Forbidden");
            } else if name.eq_ignore_ascii_case("range") {
                if range.replace(value).is_some() {
                    return Err(BAD_REQUEST);
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                || (name.eq_ignore_ascii_case("content-length") && value != "0")
            {
                return Err(BAD_REQUEST);
            }
        }
        if !valid_host {
            return Err("403 Forbidden");
        }
        if !matches!(method, "GET" | "HEAD") {
            return Err("405 Method Not Allowed");
        }
        // Exact lookup in the generated key map also excludes suffixes and query strings.
        let key = target.strip_prefix("/media/").ok_or(NOT_FOUND)?;
        Ok(Self {
            head: method == "HEAD",
            key,
            range,
        })
    }
}

async fn read_headers(socket: &mut TcpStream, buf: &mut [u8]) -> io::Result<usize> {
    let mut used: usize = 0;
    while used < buf.len() {
        let start = used.saturating_sub(3);
        let n = socket.read(&mut buf[used..]).await?;
        if n == 0 {
            break;
        }
        used += n;
        if let Some(i) = buf[start..used].windows(4).position(|s| s == b"\r\n\r\n") {
            return Ok(start + i);
        }
    }
    Ok(0)
}

async fn handle(mut socket: TcpStream, host: Arc<str>, state: Arc<State>) -> Result<()> {
    let mut buf = vec![0; 16 * 1024];
    let len = timeout(Duration::from_secs(10), read_headers(&mut socket, &mut buf)).await??;
    let req = match Request::parse(&buf[..len], &host) {
        Ok(req) => req,
        Err(status) => return reply(&mut socket, status, 0, "").await,
    };
    let job = state
        .jobs
        .lock()
        .unwrap()
        .get(req.key)
        .filter(|j| j.size != 0)
        .cloned();
    let Some(job) = job else {
        return reply(&mut socket, NOT_FOUND, 0, "").await;
    };
    serve(&mut socket, &req, &job).await
}

async fn reply(socket: &mut TcpStream, status: &str, len: u64, extra: &str) -> Result<()> {
    let headers = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Content-Length: {len}\r\n{extra}\r\n"
    );
    socket.write_all(headers.as_bytes()).await?;
    Ok(())
}

fn byte_range(range: &str, size: u64) -> Option<(u64, u64)> {
    let (first, last) = range.strip_prefix("bytes=")?.split_once('-')?;
    if !first
        .bytes()
        .chain(last.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let end = size - 1;
    if first.is_empty() {
        let count = last.parse().ok()?;
        return (count != 0).then_some((size.saturating_sub(count), end));
    }
    let start = first.parse().ok()?;
    let end = if last.is_empty() {
        end
    } else {
        end.min(last.parse().ok()?)
    };
    (start <= end).then_some((start, end))
}

async fn serve(socket: &mut TcpStream, req: &Request<'_>, job: &Job) -> Result<()> {
    let size = job.size;
    let mut headers = String::from(
        "Accept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\n\
         Content-Disposition: attachment\r\nX-Content-Type-Options: nosniff\r\n",
    );
    let (status, mut pos, end) = if let Some(range) = req.range {
        let Some((start, end)) = byte_range(range, size) else {
            let extra = format!("Content-Range: bytes */{size}\r\n");
            return reply(socket, "416 Range Not Satisfiable", 0, &extra).await;
        };
        write!(headers, "Content-Range: bytes {start}-{end}/{size}\r\n")?;
        ("206 Partial Content", start, end + 1)
    } else {
        ("200 OK", 0, size)
    };
    if req.head {
        return reply(socket, status, end - pos, &headers).await;
    }
    let mut reader = job.demand.open(pos);
    let mut progress = job.available.subscribe();
    // The engine times each body read independently. Wait for a bounded
    // window before sending its headers, without buffering it in memory.
    if req.range.is_some() && end - pos <= RANGE_WINDOW {
        let mut probe = [0];
        let cancelled = tokio::select! {
            state = progress.wait_for(|s| s.cancelled || s.readable_end(pos) >= end) => state?.cancelled,
            _ = socket.read(&mut probe) => return Ok(()),
        };
        if cancelled {
            return reply(socket, NOT_FOUND, 0, "").await;
        }
    }
    let file = job.file.clone();
    let mut file = File::from_std(task::spawn_blocking(move || file.reopen()).await??);
    if pos != 0 {
        file.seek(io::SeekFrom::Start(pos)).await?;
    }
    reply(socket, status, end - pos, &headers).await?;
    let mut buf = Vec::new();
    while pos < end {
        let available = {
            let state = progress.borrow_and_update();
            if state.cancelled {
                break;
            }
            state.readable_end(pos)
        };
        if available <= pos {
            let mut probe = [0];
            tokio::select! {
                result = progress.changed() => result?,
                _ = socket.read(&mut probe) => break,
            }
            continue;
        }
        if buf.is_empty() {
            buf.resize((end - pos).min(64 * 1024) as usize, 0);
        }
        let len = (available.min(end) - pos).min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..len]).await?;
        timeout(Duration::from_secs(30), socket.write_all(&buf[..len])).await??;
        pos += len as u64;
        reader.update(pos);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    async fn request(
        relay: &Relay,
        method: &str,
        key: &str,
        extra: &str,
    ) -> Result<BufReader<TcpStream>> {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, relay.port())).await?;
        let request = format!(
            "{method} /media/{key} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{extra}\r\n",
            relay.port()
        );
        socket.write_all(request.as_bytes()).await?;
        Ok(BufReader::new(socket))
    }

    async fn response(relay: &Relay, method: &str, key: &str, extra: &str) -> Result<String> {
        let mut socket = request(relay, method, key, extra).await?;
        let mut response = String::new();
        timeout(Duration::from_secs(5), socket.read_to_string(&mut response)).await??;
        Ok(response)
    }

    async fn stream(relay: &Relay, key: &str) -> Result<BufReader<TcpStream>> {
        let mut socket = request(relay, "GET", key, "").await?;
        let mut headers = String::new();
        timeout(Duration::from_secs(5), async {
            while !headers.ends_with("\r\n\r\n") {
                ensure!(
                    socket.read_line(&mut headers).await? > 0,
                    "truncated headers"
                );
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        assert!(headers.starts_with("HTTP/1.1 200 "));
        Ok(socket)
    }

    #[tokio::test]
    async fn windows_wait_before_headers_and_release_the_tail_independently() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let size = 4 * RANGE_WINDOW + 17;
        let mut writer = relay.create(size, root.path()).await?;
        let key = writer.key().to_owned();
        let window = async |start| {
            let last = start + RANGE_WINDOW - 1;
            request(
                &relay,
                "GET",
                &key,
                &format!("Range: bytes={start}-{last}\r\n"),
            )
            .await
        };
        let mut first = window(0).await?;
        let middle = RANGE_WINDOW + 17;
        let mut blocked = window(middle).await?;
        let later = window(middle + RANGE_WINDOW).await?;
        let tail = window(size - RANGE_WINDOW).await?;
        let block = vec![b'x'; RANGE_WINDOW as usize];
        let half = &block[..block.len() / 2];
        writer.write_at(middle, half).await?;
        writer.write_at(size - RANGE_WINDOW, &block).await?;
        writer.write_at(middle + RANGE_WINDOW, &block).await?;

        let check = async |mut socket: BufReader<TcpStream>, start| -> Result<()> {
            let mut raw = Vec::new();
            timeout(Duration::from_secs(5), socket.read_to_end(&mut raw)).await??;
            let split = raw.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
            let headers = std::str::from_utf8(&raw[..split])?;
            let last = start + RANGE_WINDOW - 1;
            assert!(headers.starts_with("HTTP/1.1 206 "));
            assert!(headers.contains(&format!("Content-Range: bytes {start}-{last}/{size}\r\n")));
            assert_eq!(raw.len() - split, block.len());
            assert!(raw[split..] == block);
            Ok(())
        };
        check(tail, size - RANGE_WINDOW).await?;
        check(later, middle + RANGE_WINDOW).await?;
        // Both a cold start and a gap after a cached prefix exceed the old
        // body timeout. Neither may expose even a partial response header.
        let mut a = [0];
        let mut b = [0];
        let gap = Duration::from_millis(5100);
        let (cold, partial) = tokio::join!(
            timeout(gap, first.read(&mut a)),
            timeout(gap, blocked.read(&mut b))
        );
        assert!(cold.is_err() && partial.is_err());
        writer.write_at(0, &block).await?;
        check(first, 0).await?;
        writer.write_at(RANGE_WINDOW, &[b'-'; 17]).await?;
        writer.write_at(middle + half.len() as u64, half).await?;
        assert!(
            timeout(Duration::from_millis(50), blocked.read(&mut b))
                .await
                .is_err()
        );
        writer.finish().await?;
        check(blocked, middle).await?;
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_a_pending_window_never_promises_a_partial_body() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let mut writer = relay.create(9, root.path()).await?;
        let range = "Range: bytes=3-7\r\n";
        let mut socket = request(&relay, "GET", writer.key(), range).await?;
        writer.write_at(3, b"abc").await?;
        let head = response(&relay, "HEAD", writer.key(), range).await?;
        assert!(head.starts_with("HTTP/1.1 206 ") && head.ends_with("\r\n\r\n"));
        assert!(head.contains("Content-Range: bytes 3-7/9\r\n"));
        drop(writer);
        let mut reply = String::new();
        timeout(Duration::from_secs(2), socket.read_to_string(&mut reply)).await??;
        assert!(reply.starts_with("HTTP/1.1 404 ") && reply.ends_with("\r\n\r\n"));
        Ok(())
    }

    #[tokio::test]
    async fn streams_before_finish_and_supports_ranges() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let mut writer = relay.create(6, root.path()).await?;
        let key = writer.key().to_owned();
        let mut socket = stream(&relay, &key).await?;
        writer.write(b"abc").await?;
        let mut prefix = [0; 3];
        timeout(Duration::from_secs(5), socket.read_exact(&mut prefix)).await??;
        assert_eq!(&prefix, b"abc");
        writer.write(b"def").await?;
        writer.finish().await?;
        let mut rest = String::new();
        timeout(Duration::from_secs(5), socket.read_to_string(&mut rest)).await??;
        assert_eq!(rest, "def");
        let head = response(&relay, "HEAD", &key, "").await?;
        assert!(head.contains("Content-Length: 6\r\n"));
        assert!(head.ends_with("\r\n\r\n"));
        for (range, span, body) in [
            ("1-3", "1-3", "bcd"),
            ("-2", "4-5", "ef"),
            ("3-", "3-5", "def"),
            ("0-99", "0-5", "abcdef"),
            ("-10", "0-5", "abcdef"),
        ] {
            let res = response(&relay, "GET", &key, &format!("Range: bytes={range}\r\n")).await?;
            assert!(res.starts_with("HTTP/1.1 206 "));
            assert!(res.contains(&format!("Content-Range: bytes {span}/6\r\n")));
            assert!(res.ends_with(&format!("\r\n\r\n{body}")));
        }
        for range in ["-", "-0", "6-", "3-2", "+1-2", "0-1,4-5"] {
            let res = response(&relay, "GET", &key, &format!("Range: bytes={range}\r\n")).await?;
            assert!(res.starts_with("HTTP/1.1 416 "));
            assert!(res.contains("Content-Range: bytes */6\r\n"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn unknown_size_is_private_until_finished() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let mut writer = relay.create(0, root.path()).await?;
        let key = writer.key().to_owned();
        writer.write(b"abc").await?;
        assert!(
            response(&relay, "HEAD", &key, "")
                .await?
                .starts_with("HTTP/1.1 404 ")
        );
        writer.finish().await?;
        let res = response(&relay, "GET", &key, "").await?;
        assert!(res.contains("Content-Length: 3\r\n"));
        assert!(res.ends_with("\r\n\r\nabc"));
        assert!(relay.create(0, root.path()).await?.finish().await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_and_incomplete_finish_wake_readers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        for cancel in [true, false] {
            let mut writer = relay.create(3, root.path()).await?;
            let key = writer.key().to_owned();
            let mut socket = stream(&relay, &key).await?;
            writer.write(if cancel { b"abc" } else { b"ab" }).await?;
            let mut prefix = [0; 2];
            timeout(Duration::from_secs(5), socket.read_exact(&mut prefix)).await??;
            assert_eq!(&prefix, b"ab");
            if cancel {
                drop(writer);
            } else {
                assert!(writer.finish().await.is_err());
            }
            assert_eq!(
                timeout(Duration::from_secs(5), socket.read(&mut prefix)).await??,
                0
            );
            assert!(
                response(&relay, "GET", &key, "")
                    .await?
                    .starts_with("HTTP/1.1 404 ")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejects_browser_requests_uploads_and_oversize_data() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        assert!(relay.create(MAX_SIZE + 1, root.path()).await.is_err());
        let mut writer = relay.create(1, root.path()).await?;
        assert!(writer.write(b"ab").await.is_err());
        for header in ["oRiGin: null", "Sec-Fetch-Site: none", "Host: example.org"] {
            let res = response(&relay, "HEAD", writer.key(), &format!("{header}\r\n")).await?;
            assert!(res.starts_with("HTTP/1.1 403 "));
        }
        for method in ["POST", "PUT", "DELETE"] {
            let res = response(
                &relay,
                method,
                writer.key(),
                "X-Fluxdown-Telegram: desktop\r\n",
            )
            .await?;
            assert!(res.starts_with("HTTP/1.1 405 "));
        }
        let suffix = format!("{}/finish", writer.key());
        assert!(
            response(&relay, "HEAD", &suffix, "")
                .await?
                .starts_with("HTTP/1.1 404 ")
        );
        Ok(())
    }

    #[tokio::test]
    async fn retry_rotates_url_and_appends_only_matching_media() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let media = MediaKey {
            id: 7,
            photo_size: None,
            size: 6,
        };
        let mut first = relay.resume("first", &media, root.path()).await?;
        let old = first.key().to_owned();
        first.write(b"abc").await?;
        first.suspend(media.clone());
        assert!(
            response(&relay, "GET", &old, "")
                .await?
                .starts_with("HTTP/1.1 404")
        );
        for other in [
            MediaKey {
                id: 8,
                ..media.clone()
            },
            MediaKey {
                size: 9,
                ..media.clone()
            },
            MediaKey {
                photo_size: Some("y".into()),
                ..media.clone()
            },
        ] {
            assert_eq!(
                relay.resume("other", &other, root.path()).await?.written(),
                0
            );
        }
        let mut next = relay.resume("next", &media, root.path()).await?;
        assert_eq!(next.written(), 3);
        let key = next.key().to_owned();
        assert_ne!(key, old);
        next.write(b"def").await?;
        next.finish().await?;
        assert!(
            response(&relay, "GET", &key, "")
                .await?
                .ends_with("\r\n\r\nabcdef")
        );
        for reset in [false, true] {
            let mut interrupted = relay.resume("next", &media, root.path()).await?;
            interrupted.write(b"abc").await?;
            interrupted.suspend(media.clone());
            if reset {
                relay.clear_partials();
            } else {
                relay.state.expire(Instant::now() + IDLE);
            }
            assert_eq!(
                relay.resume("next", &media, root.path()).await?.written(),
                0
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn sparse_ranges_and_per_job_cleanup() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let media = MediaKey {
            id: 7,
            size: 9,
            photo_size: None,
        };
        let mut writer = relay.resume("a", &media, root.path()).await?;
        writer.write_at(3, b"def").await?;
        assert!(
            response(&relay, "GET", writer.key(), "Range: bytes=3-5\r\n")
                .await?
                .ends_with("\r\n\r\ndef")
        );
        assert!(writer.write_at(2, b"xx").await.is_err());
        let mut reader = stream(&relay, writer.key()).await?;
        writer.write_at(6, b"ghi").await?;
        writer.write_at(0, b"abc").await?;
        let key = writer.key().to_owned();
        writer.finish().await?;
        let mut contents = String::new();
        timeout(Duration::from_secs(5), reader.read_to_string(&mut contents)).await??;
        assert_eq!(contents, "abcdefghi");
        let mut partial = relay.resume("b", &media, root.path()).await?;
        partial.write(b"abc").await?;
        partial.write_at(6, b"ghi").await?;
        partial.suspend(media.clone());
        relay.discard("a");
        assert!(
            response(&relay, "GET", &key, "")
                .await?
                .starts_with("HTTP/1.1 404")
        );
        let mut resumed = relay.resume("b", &media, root.path()).await?;
        assert_eq!(resumed.written(), 6);
        assert_eq!(relay.cache_stats(false).bytes, 6);
        assert!(resumed.write_at(6, b"xxx").await.is_err());
        resumed.write_at(3, b"def").await?;
        let url = resumed.key().to_owned();
        resumed.finish().await?;
        assert!(
            response(&relay, "GET", &url, "")
                .await?
                .ends_with("\r\n\r\nabcdefghi")
        );
        relay.discard("b");
        let mut tail = relay.resume("b", &media, root.path()).await?;
        tail.write_at(6, b"ghi").await?;
        tail.suspend(media.clone());
        assert_eq!(relay.cache_stats(false).reclaimable, 3);
        relay.discard("b");
        let fresh = relay.resume("b", &media, root.path()).await?;
        assert_eq!(fresh.written(), 0);
        drop(fresh);
        assert_eq!(fs::read_dir(root.path().join(CACHE_DIR))?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn sequential_downloads_preserve_unread_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(root.path(), root.path()).await?;
        let mut pending = relay.create(1, root.path()).await?;
        let pending_key = pending.key().to_owned();
        pending.write(b"p").await?;
        pending.finish().await?;
        for i in 0..40 {
            let owner = i.to_string();
            let mut writer = relay.open_writer(&owner, 1, None, root.path()).await?;
            let key = writer.key().to_owned();
            writer.write(b"x").await?;
            writer.finish().await?;
            assert!(
                response(&relay, "GET", &key, "")
                    .await?
                    .ends_with("\r\n\r\nx")
            );
            relay.discard(&owner);
        }
        assert_eq!(relay.state.jobs.lock().unwrap().len(), 1);
        assert!(
            response(&relay, "GET", &pending_key, "")
                .await?
                .ends_with("\r\n\r\np")
        );
        Ok(())
    }

    #[tokio::test]
    async fn reclaims_stale_runs_but_keeps_queued_jobs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let live = root.path().join("run-live");
        fs::create_dir(&live)?;
        let lease = fs::File::create(live.join(LOCK))?;
        lease.try_lock()?;
        let stale = root.path().join("run-stale");
        fs::create_dir(&stale)?;
        fs::File::create(stale.join(LOCK))?;
        let relay = Relay::start(root.path(), root.path()).await?;
        assert!(!stale.exists());
        assert!(live.is_dir());
        let mut writer = relay.create(1, root.path()).await?;
        let key = writer.key().to_owned();
        writer.write(b"x").await?;
        writer.finish().await?;
        let mut active = Vec::new();
        for _ in 0..MAX_WRITERS {
            active.push(relay.create(1, root.path()).await?);
        }
        assert!(relay.create(1, root.path()).await.is_err());
        relay.state.expire(Instant::now() + IDLE);
        assert!(
            response(&relay, "GET", &key, "")
                .await?
                .ends_with("\r\n\r\nx")
        );
        assert!(relay.create(1, root.path()).await.is_err());
        drop(active);
        relay.discard("test");
        assert_eq!(fs::read_dir(root.path().join(CACHE_DIR))?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn changing_download_directory_preserves_live_and_queued_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(&root.path().join("legacy"), root.path()).await?;
        let a = root.path().join("下载 甲");
        let b = root.path().join("下载 乙");
        let key = MediaKey {
            id: 10,
            size: 6,
            photo_size: None,
        };
        let mut pending = relay.create(2, &a).await?;
        pending.write(b"ok").await?;
        let url = pending.key().to_owned();
        pending.finish().await?;
        let mut failed = relay.resume("a", &key, &a).await?;
        failed.write(b"abc").await?;
        failed.suspend(key.clone());
        let mut active = relay.resume("b", &key, &b).await?;
        assert_eq!(active.written(), 0);
        active.write(b"new").await?;
        assert_eq!(fs::read_dir(a.join(CACHE_DIR))?.count(), 1);
        assert_eq!(fs::read_dir(b.join(CACHE_DIR))?.count(), 1);
        let mut interrupted = relay.resume("c", &key, &a).await?;
        interrupted.write(b"ab").await?;
        let reader = relay.state.jobs.lock().unwrap()[interrupted.key()].clone();
        interrupted.suspend(key);
        assert_eq!(relay.cache_stats(true).removed, 0);
        drop(reader);
        let unrelated = a.join(CACHE_DIR).join("keep.txt");
        fs::write(&unrelated, b"keep")?;
        let stats = relay.cache_stats(false);
        assert_eq!((stats.files, stats.bytes, stats.reclaimable), (3, 7, 2));
        let cleared = relay.cache_stats(true);
        assert_eq!((cleared.files, cleared.bytes, cleared.removed), (2, 5, 2));
        assert_eq!(relay.cache_stats(true).removed, 0);
        assert_eq!(fs::read(&unrelated)?, b"keep");
        assert!(
            response(&relay, "GET", &url, "")
                .await?
                .ends_with("\r\n\r\nok")
        );
        active.write(b"end").await?;
        active.finish().await?;
        assert!(relay.create(1, &unrelated).await.is_err());
        assert!(relay.create(1, Path::new("relative")).await.is_err());
        assert!(!root.path().join("legacy").exists());
        Ok(())
    }

    #[tokio::test]
    async fn persisted_progress_resumes_after_relay_restart() -> Result<()> {
        let root = tempfile::tempdir()?;
        let save = root.path().join("downloads");
        fs::create_dir(&save)?;
        let media = MediaKey {
            id: 77,
            photo_size: None,
            size: 9,
        };
        {
            let relay = Relay::start(&root.path().join("legacy-1"), root.path()).await?;
            let mut writer = relay.resume("first", &media, &save).await?;
            writer.write_at(3, b"def").await?;
            // Active writes checkpoint progress while the service is running.
            let state: serde_json::Value =
                serde_json::from_slice(&fs::read(root.path().join(STATE_FILE))?)?;
            assert_eq!(state["partials"][0]["key"]["id"], 77);
            assert_eq!(state["partials"][0]["written"], 3);
            assert_eq!(state["partials"][0]["ranges"], serde_json::json!([[3, 6]]));
        }
        let cache = save.join(CACHE_DIR);
        assert_eq!(fs::read_dir(&cache)?.count(), 1);
        {
            let relay = Relay::start(&root.path().join("legacy-2"), root.path()).await?;
            let stats = relay.cache_stats(false);
            assert_eq!((stats.files, stats.bytes, stats.reclaimable), (1, 3, 3));
            let mut writer = relay.resume("second", &media, &save).await?;
            assert_eq!(writer.written(), 3);
            writer.write_at(0, b"abc").await?;
            writer.write_at(6, b"ghi").await?;
            let key = writer.key().to_owned();
            writer.finish().await?;
            assert!(
                response(&relay, "GET", &key, "")
                    .await?
                    .ends_with("\r\n\r\nabcdefghi")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn expired_persisted_partial_is_discarded_on_restart() -> Result<()> {
        let root = tempfile::tempdir()?;
        let save = root.path().join("downloads");
        fs::create_dir(&save)?;
        let media = MediaKey {
            id: 78,
            photo_size: None,
            size: 9,
        };
        {
            let relay = Relay::start(&root.path().join("legacy-1"), root.path()).await?;
            let mut writer = relay.resume("old", &media, &save).await?;
            writer.write(b"abc").await?;
            writer.suspend(media.clone());
        }
        let state_path = root.path().join(STATE_FILE);
        let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&state_path)?)?;
        let expired = unix_ms().saturating_sub(IDLE.as_millis() as u64 + 1000);
        state["partials"][0]["savedAt"] = serde_json::json!(expired);
        fs::write(&state_path, serde_json::to_vec(&state)?)?;
        let cache = save.join(CACHE_DIR);
        assert_eq!(fs::read_dir(&cache)?.count(), 1);
        let relay = Relay::start(&root.path().join("legacy-2"), root.path()).await?;
        assert_eq!(fs::read_dir(&cache)?.count(), 0);
        assert_eq!(relay.cache_stats(false).files, 0);
        let writer = relay.resume("new", &media, &save).await?;
        assert_eq!(writer.written(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn persisted_partials_follow_discard_and_cache_clear() -> Result<()> {
        let root = tempfile::tempdir()?;
        let save = root.path().join("downloads");
        fs::create_dir(&save)?;
        let cache = save.join(CACHE_DIR);
        let media = MediaKey {
            id: 79,
            photo_size: None,
            size: 9,
        };
        {
            let relay = Relay::start(&root.path().join("legacy-1"), root.path()).await?;
            let mut writer = relay.resume("owner-a", &media, &save).await?;
            writer.write(b"abc").await?;
            writer.suspend(media.clone());
        }
        {
            let relay = Relay::start(&root.path().join("legacy-2"), root.path()).await?;
            assert_eq!(relay.cache_stats(false).bytes, 3);
            relay.discard("owner-a");
            assert_eq!(relay.cache_stats(false).files, 0);
            assert_eq!(fs::read_dir(&cache)?.count(), 0);
        }
        {
            let relay = Relay::start(&root.path().join("legacy-3"), root.path()).await?;
            let mut writer = relay.resume("owner-b", &media, &save).await?;
            writer.write(b"abcd").await?;
            writer.suspend(media.clone());
        }
        {
            let relay = Relay::start(&root.path().join("legacy-4"), root.path()).await?;
            assert_eq!(relay.cache_stats(false).bytes, 4);
            assert_eq!(relay.cache_stats(true).removed, 4);
            assert_eq!(relay.cache_stats(false).files, 0);
            assert_eq!(fs::read_dir(&cache)?.count(), 0);
        }
        Ok(())
    }

    #[tokio::test]
    async fn orphan_partial_sweep_skips_tracked_and_recent_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state_dir = root.path().join("state");
        fs::create_dir(&state_dir)?;
        let save = root.path().join("downloads");
        fs::create_dir(&save)?;
        let cache = save.join(CACHE_DIR);
        fs::create_dir(&cache)?;

        let media = MediaKey {
            id: 81,
            photo_size: None,
            size: 9,
        };
        let old_time = std::time::SystemTime::now() - IDLE - Duration::from_secs(60);
        let make_stale = |path: &Path| -> io::Result<()> {
            fs::write(path, b"old")?;
            fs::OpenOptions::new()
                .write(true)
                .open(path)?
                .set_times(fs::FileTimes::new().set_modified(old_time))
        };

        let relay = Relay::start(&root.path().join("legacy"), &state_dir).await?;
        let mut writer = relay.resume("keep", &media, &save).await?;
        writer.write(b"abc").await?;
        writer.suspend(media);
        let tracked_path = fs::read_dir(&cache)?
            .flatten()
            .next()
            .map(|entry| entry.path())
            .context("tracked partial missing")?;

        let stale_part = cache.join("stream-0123456789abcdef01234567.part");
        make_stale(&stale_part)?;
        let fresh_part = cache.join("stream-fedcba9876543210fedcba98.part");
        fs::write(&fresh_part, b"fresh")?;
        let odd_part = cache.join("stream-nothex.part");
        make_stale(&odd_part)?;
        let unrelated = cache.join("keep.txt");
        fs::write(&unrelated, b"user")?;

        relay.state.sweep_orphans();
        assert!(!stale_part.exists());
        assert!(tracked_path.exists());
        assert!(fresh_part.exists());
        assert!(odd_part.exists());
        assert!(unrelated.exists());
        assert_eq!(relay.cache_stats(false).files, 1);

        // Roots remembered from writers also persist so a later process cleans them.
        assert!(
            relay
                .state
                .roots_snapshot()
                .contains(&cache.to_string_lossy().into_owned())
        );
        Ok(())
    }

    #[tokio::test]
    async fn manual_clear_counts_orphans_without_removing_active_or_fresh_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let relay = Relay::start(&root.path().join("legacy"), root.path()).await?;
        let mut writer = relay.create(10, root.path()).await?;
        writer.write(b"open").await?;
        let active_path = relay.state.jobs.lock().unwrap()[writer.key()]
            .file
            .path
            .clone();
        let cache = root.path().join(CACHE_DIR);
        let orphan = cache.join("stream-0123456789abcdef01234567.part");
        let empty = cache.join("stream-111111111111111111111111.part");
        let recent = cache.join("stream-fedcba9876543210fedcba98.part");
        let unrelated = cache.join("keep.txt");
        fs::write(&orphan, b"orphan")?;
        fs::write(&empty, b"")?;
        fs::write(&recent, b"recent")?;
        fs::write(&unrelated, b"keep")?;
        let old_time = SystemTime::now() - IDLE - Duration::from_secs(60);
        for path in [&active_path, &orphan, &empty, &unrelated] {
            fs::OpenOptions::new()
                .write(true)
                .open(path)?
                .set_times(fs::FileTimes::new().set_modified(old_time))?;
        }

        let stats = relay.cache_stats(true);
        assert_eq!((stats.removed_files, stats.removed), (2, 6));
        assert!(!orphan.exists());
        assert!(!empty.exists());
        assert!(active_path.exists());
        assert!(recent.exists());
        assert!(unrelated.exists());
        assert_eq!(relay.cache_stats(true).removed_files, 0);
        Ok(())
    }

    #[tokio::test]
    async fn completed_relay_files_are_cleaned_after_restart() -> Result<()> {
        let root = tempfile::tempdir()?;
        let save = root.path().join("downloads");
        fs::create_dir(&save)?;
        let cache = save.join(CACHE_DIR);
        let media = MediaKey {
            id: 80,
            photo_size: None,
            size: 3,
        };
        {
            let relay = Relay::start(&root.path().join("legacy-1"), root.path()).await?;
            let mut writer = relay.resume("done", &media, &save).await?;
            writer.write(b"abc").await?;
            writer.finish().await?;
            assert_eq!(fs::read_dir(&cache)?.count(), 1);
        }
        {
            let relay = Relay::start(&root.path().join("legacy-2"), root.path()).await?;
            assert_eq!(fs::read_dir(&cache)?.count(), 0);
            assert_eq!(relay.cache_stats(false).files, 0);
            let writer = relay.resume("next", &media, &save).await?;
            assert_eq!(writer.written(), 0);
        }
        Ok(())
    }
}
