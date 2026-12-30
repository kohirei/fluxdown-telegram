// SPDX-License-Identifier: GPL-3.0-only
use crate::{
    Answer, Inbox,
    pacing::Cooldown,
    proxy::{Route, Transport},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use grammers_client::{
    Client, SenderPool,
    client::PasswordToken,
    sender::{ConnectionParams, NoRetries},
    tl,
};
use grammers_session::{Session, storages::MemorySession, types::DcOption, updates::UpdatesLike};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};

const ACCOUNT: &str = "account-rust.json";
const POOL: &str = "dc-pool.json";
static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn set_state_dir(dir: PathBuf) {
    let _ = STATE_DIR.set(dir);
}

pub(crate) fn state_file(name: &str) -> PathBuf {
    match STATE_DIR.get() {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

// A single MTProto connection is capped by its TCP window and server pacing.
// Spread chunks over a few independent connections to the media DC instead.
const MAX_DOWNLOAD_CONNECTIONS: usize = 4;
// Originals and speculative attempts share one budget per connection.
const MAX_PER_CONNECTION: usize = 8;

#[derive(Deserialize, Serialize)]
struct Account {
    api_id: i32,
    home: DcOption,
}

fn connection_params(proxy_url: Option<String>) -> ConnectionParams {
    ConnectionParams {
        proxy_url,
        device_model: "FluxDown Desktop".into(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        retry_policy: Box::new(NoRetries),
        ..Default::default()
    }
}

type DcPool = HashMap<i32, Vec<DcOption>>;

fn load_pool() -> DcPool {
    let Ok(bytes) = fs::read(state_file(POOL)) else {
        return DcPool::new();
    };
    serde_json::from_slice::<Vec<(i32, Vec<DcOption>)>>(&bytes)
        .map(|entries| {
            entries
                .into_iter()
                .filter(|(_, options)| !options.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) struct WriteGate {
    lock: Mutex<()>,
    epoch: AtomicU64,
}

impl WriteGate {
    pub(crate) const fn new() -> Self {
        Self {
            lock: Mutex::new(()),
            epoch: AtomicU64::new(1),
        }
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    pub(crate) fn write_if_current<T>(&self, epoch: u64, write: impl FnOnce() -> T) -> Option<T> {
        let _guard = self.lock.lock().unwrap();
        if self.epoch.load(Ordering::SeqCst) != epoch {
            return None;
        }
        Some(write())
    }

    pub(crate) fn invalidate_with<T>(&self, cleanup: impl FnOnce() -> T) -> T {
        let _guard = self.lock.lock().unwrap();
        self.epoch.fetch_add(1, Ordering::SeqCst);
        cleanup()
    }
}

pub(crate) static ACCOUNT_GATE: WriteGate = WriteGate::new();

pub(crate) fn write_json_file<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn write_pool_snapshot(
    gate: &WriteGate,
    epoch: u64,
    path: &Path,
    snapshot: &[(i32, Vec<DcOption>)],
) -> bool {
    gate.write_if_current(epoch, || write_json_file(path, &snapshot).is_ok())
        .unwrap_or(false)
}

async fn save_pool(epoch: u64, pool: &DcPool) {
    let snapshot: Vec<(i32, Vec<DcOption>)> = pool
        .iter()
        .map(|(dc_id, options)| (*dc_id, options.clone()))
        .collect();
    // Best effort: never stall async workers, and never write for a session
    // that was invalidated by login/logout/reset while the write was pending.
    let pool_path = state_file(POOL);
    let _ = tokio::task::spawn_blocking(move || {
        write_pool_snapshot(&ACCOUNT_GATE, epoch, &pool_path, &snapshot)
    })
    .await;
}

pub fn invalidate_account_files() {
    ACCOUNT_GATE.invalidate_with(|| {
        let _ = fs::remove_file(state_file(POOL));
        let _ = fs::remove_file(state_file(crate::lookup::PEER_CACHE));
    });
}

pub struct Connection {
    pub client: Client,
    pub route: Route,
    api_id: i32,
    epoch: u64,
    session: Arc<MemorySession>,
    _transport: Transport,
    dc_pool: Mutex<DcPool>,
    pools: Mutex<HashMap<i32, Vec<Arc<DownloadClients>>>>,
    // Serializes cold pool builds per DC so concurrent downloads and prewarm
    // never export/import duplicate authorizations for the same target DC.
    pool_builds: Mutex<HashMap<i32, Arc<tokio::sync::Mutex<()>>>>,
    // Two transfers to the same DC can lease distinct clients backed by the
    // same saved authorizations. Share the limits even while leases overlap.
    slots: Mutex<HashMap<i32, Arc<[DownloadSlot; MAX_DOWNLOAD_CONNECTIONS]>>>,
}

pub struct DownloadClients {
    primary: Client,
    forks: Vec<ForkClient>,
    broken: AtomicBool,
}

pub struct DownloadSlot {
    pub slow: AtomicU32,
    pub capacity: Arc<Semaphore>,
    pub cooldown: Cooldown,
}

impl Default for DownloadSlot {
    fn default() -> Self {
        Self {
            slow: AtomicU32::new(0),
            capacity: Arc::new(Semaphore::new(MAX_PER_CONNECTION)),
            cooldown: Cooldown::default(),
        }
    }
}

struct ForkClient {
    client: Client,
    _transport: Transport,
}

impl Drop for ForkClient {
    fn drop(&mut self) {
        self.client.disconnect();
    }
}

impl DownloadClients {
    pub fn get(&self, index: usize) -> &Client {
        let total = self.forks.len() + 1;
        match index % total {
            0 => &self.primary,
            slot => &self.forks[slot - 1].client,
        }
    }

    pub fn len(&self) -> usize {
        self.forks.len() + 1
    }
}

pub struct ClientLease {
    clients: Arc<DownloadClients>,
    slots: Arc<[DownloadSlot; MAX_DOWNLOAD_CONNECTIONS]>,
}

impl Deref for ClientLease {
    type Target = DownloadClients;

    fn deref(&self) -> &DownloadClients {
        &self.clients
    }
}

impl ClientLease {
    pub fn slots(&self) -> &[DownloadSlot] {
        &self.slots[..self.len()]
    }

    pub fn discard(&mut self) {
        self.clients.broken.store(true, Ordering::Relaxed);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.client.disconnect();
    }
}

pub fn saved() -> bool {
    state_file(ACCOUNT).is_file()
}

impl Connection {
    async fn open(
        route: Route,
        api_id: i32,
        home: Option<DcOption>,
    ) -> Result<(Self, mpsc::Receiver<UpdatesLike>)> {
        let session = Arc::new(MemorySession::default());
        if let Some(home) = home {
            session.set_home_dc_id(home.id).await?;
            session.set_dc_option(&home).await?;
        }
        let transport = route.transport().await?;
        let params = connection_params(transport.url.clone());
        let SenderPool {
            runner,
            handle,
            updates,
        } = SenderPool::with_configuration(session.clone(), api_id, params);
        tokio::spawn(runner.run());
        Ok((
            Self {
                client: Client::new(handle),
                route,
                api_id,
                epoch: ACCOUNT_GATE.epoch(),
                session,
                _transport: transport,
                dc_pool: Mutex::new(DcPool::new()),
                pools: Mutex::new(HashMap::new()),
                pool_builds: Mutex::new(HashMap::new()),
                slots: Mutex::new(HashMap::new()),
            },
            updates,
        ))
    }

    // Media on the home DC shares its auth key, so the scheduler must not
    // exceed the per-key in-flight budget that the independent pools use.
    pub fn effective_parallelism(&self, dc_id: i32, requested: usize) -> usize {
        if self.session.home_dc_id().ok() == Some(dc_id) {
            requested.min(MAX_PER_CONNECTION)
        } else {
            requested
        }
    }

    async fn spawn_fork(
        &self,
        home_id: i32,
        home: &DcOption,
        target: Option<&DcOption>,
    ) -> Result<(Client, Transport, Arc<MemorySession>)> {
        let session = Arc::new(MemorySession::default());
        session.set_home_dc_id(home_id).await?;
        session.set_dc_option(home).await?;
        if let Some(target) = target {
            session.set_dc_option(target).await?;
        }
        let transport = self.route.transport().await?;
        let params = connection_params(transport.url.clone());
        let SenderPool { runner, handle, .. } =
            SenderPool::with_configuration(session.clone(), self.api_id, params);
        tokio::spawn(runner.run());
        Ok((Client::new(handle), transport, session))
    }

    async fn build_clients(&self, dc_id: i32, count: usize) -> Result<DownloadClients> {
        let home_id = self.session.home_dc_id()?;
        let home = self
            .session
            .dc_option(home_id)?
            .context("无法定位主数据中心。")?;
        if dc_id == home_id {
            return Ok(DownloadClients {
                primary: self.client.clone(),
                forks: Vec::new(),
                broken: AtomicBool::new(false),
            });
        }
        let saved = self
            .dc_pool
            .lock()
            .unwrap()
            .get(&dc_id)
            .cloned()
            .unwrap_or_default();
        let mut primary_key = self
            .session
            .dc_option(dc_id)?
            .and_then(|option| option.auth_key);
        if primary_key.is_none()
            && let Some(first) = saved.iter().find(|option| option.auth_key.is_some())
        {
            self.session.set_dc_option(first).await?;
            primary_key = first.auth_key;
        }
        let mut fork_saved: Vec<DcOption> = saved
            .iter()
            .filter(|option| option.auth_key.is_some() && option.auth_key != primary_key)
            .cloned()
            .collect();
        fork_saved.truncate(count.saturating_sub(1));
        let need_forks = count.saturating_sub(1).saturating_sub(fork_saved.len());
        let need_primary = primary_key.is_none();
        let mut fork_clients = Vec::with_capacity(count.saturating_sub(1));
        let mut fork_options = Vec::with_capacity(count.saturating_sub(1));
        for option in fork_saved {
            let (client, transport, _) = self.spawn_fork(home_id, &home, Some(&option)).await?;
            fork_clients.push(ForkClient {
                client,
                _transport: transport,
            });
            fork_options.push(option);
        }
        if need_primary || need_forks > 0 {
            use tl::enums::auth::ExportedAuthorization;
            // One exported token can seed several independent target-DC auth keys.
            let ExportedAuthorization::Authorization(exported) = self
                .client
                .invoke(&tl::functions::auth::ExportAuthorization { dc_id })
                .await?;
            let id = exported.id;
            let bytes = exported.bytes;
            let mut imports = Vec::with_capacity(need_forks);
            for _ in 0..need_forks {
                let (client, transport, session) = self.spawn_fork(home_id, &home, None).await?;
                let bytes = bytes.clone();
                imports.push(async move {
                    client
                        .invoke_in_dc(
                            dc_id,
                            &tl::functions::auth::ImportAuthorization { id, bytes },
                        )
                        .await?;
                    let option = session
                        .dc_option(dc_id)?
                        .context("无法保存媒体连接授权。")?;
                    Ok::<(ForkClient, DcOption), anyhow::Error>((
                        ForkClient {
                            client,
                            _transport: transport,
                        },
                        option,
                    ))
                });
            }
            let primary_fut = async {
                if need_primary {
                    self.client
                        .invoke_in_dc(
                            dc_id,
                            &tl::functions::auth::ImportAuthorization {
                                id,
                                bytes: bytes.clone(),
                            },
                        )
                        .await?;
                }
                Ok::<(), anyhow::Error>(())
            };
            let (primary_result, forks_result) =
                tokio::join!(primary_fut, futures_util::future::try_join_all(imports));
            primary_result?;
            for (fork, option) in forks_result? {
                fork_clients.push(fork);
                fork_options.push(option);
            }
        }
        let primary_option = self
            .session
            .dc_option(dc_id)?
            .filter(|option| option.auth_key.is_some())
            .context("无法保存媒体连接授权。")?;
        let mut all = Vec::with_capacity(MAX_DOWNLOAD_CONNECTIONS);
        all.push(primary_option);
        all.extend(fork_options);
        for option in saved {
            if option.auth_key.is_some()
                && !all
                    .iter()
                    .any(|existing| existing.auth_key == option.auth_key)
            {
                all.push(option);
            }
        }
        all.truncate(MAX_DOWNLOAD_CONNECTIONS);
        let snapshot = {
            let mut pool = self.dc_pool.lock().unwrap();
            if pool.get(&dc_id) == Some(&all) {
                None
            } else {
                pool.insert(dc_id, all);
                Some(pool.clone())
            }
        };
        if let Some(pool) = snapshot {
            save_pool(self.epoch, &pool).await;
        }
        Ok(DownloadClients {
            primary: self.client.clone(),
            forks: fork_clients,
            broken: AtomicBool::new(false),
        })
    }

    // True when acquire_clients can return without waiting for a new Telegram
    // authorization handshake (live cached pool or persisted auth keys).
    pub fn clients_available(&self, dc_id: i32, parallelism: usize) -> bool {
        if self.session.home_dc_id().ok() == Some(dc_id) {
            return true;
        }
        let count = parallelism.clamp(1, MAX_DOWNLOAD_CONNECTIONS);
        if self.pools.lock().unwrap().get(&dc_id).is_some_and(|list| {
            list.iter()
                .any(|clients| !clients.broken.load(Ordering::Relaxed) && clients.len() >= count)
        }) {
            return true;
        }
        let primary_key = self
            .session
            .dc_option(dc_id)
            .ok()
            .flatten()
            .and_then(|option| option.auth_key);
        if primary_key.is_none() {
            return false;
        }
        let saved = self
            .dc_pool
            .lock()
            .unwrap()
            .get(&dc_id)
            .cloned()
            .unwrap_or_default();
        let forks = saved
            .iter()
            .filter(|option| option.auth_key.is_some() && option.auth_key != primary_key)
            .count();
        forks >= count.saturating_sub(1)
    }

    // Concurrent leases share the same healthy pool Arc; connection slots and
    // their semaphores are shared per DC so physical connection limits hold.
    fn find_cached_clients(&self, dc_id: i32, count: usize) -> Option<Arc<DownloadClients>> {
        let pools = self.pools.lock().unwrap();
        pools.get(&dc_id).and_then(|list| {
            list.iter()
                .find(|clients| !clients.broken.load(Ordering::Relaxed) && clients.len() >= count)
                .cloned()
        })
    }

    pub async fn acquire_clients(
        self: &Arc<Self>,
        dc_id: i32,
        parallelism: usize,
    ) -> Result<ClientLease> {
        let count = if self.session.home_dc_id().ok() == Some(dc_id) {
            1
        } else {
            parallelism.clamp(1, MAX_DOWNLOAD_CONNECTIONS)
        };
        let clients = match self.find_cached_clients(dc_id, count) {
            Some(clients) => clients,
            None => {
                let build_lock = self
                    .pool_builds
                    .lock()
                    .unwrap()
                    .entry(dc_id)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                    .clone();
                let _guard = build_lock.lock().await;
                match self.find_cached_clients(dc_id, count) {
                    Some(clients) => clients,
                    None => {
                        let built = Arc::new(self.build_clients(dc_id, count).await?);
                        {
                            let mut pools = self.pools.lock().unwrap();
                            let list = pools.entry(dc_id).or_default();
                            list.retain(|c| !c.broken.load(Ordering::Relaxed));
                            if list.len() >= 2 {
                                list[0] = built.clone();
                            } else {
                                list.push(built.clone());
                            }
                        }
                        built
                    }
                }
            }
        };
        let slots = self
            .slots
            .lock()
            .unwrap()
            .entry(dc_id)
            .or_insert_with(|| Arc::new(std::array::from_fn(|_| DownloadSlot::default())))
            .clone();
        Ok(ClientLease { clients, slots })
    }

    // Reconnect pools saved from previous runs in the background after account
    // verification so the first media click finds open media-DC connections.
    pub async fn prewarm(self: &Arc<Self>) {
        if self.epoch != ACCOUNT_GATE.epoch() {
            return;
        }
        let home_id = self.session.home_dc_id().ok();
        let dcs: Vec<i32> = self
            .dc_pool
            .lock()
            .unwrap()
            .keys()
            .copied()
            .filter(|dc_id| Some(*dc_id) != home_id)
            .collect();
        for dc_id in dcs {
            if self.epoch != ACCOUNT_GATE.epoch() {
                return;
            }
            let Ok(mut lease) = self.acquire_clients(dc_id, MAX_DOWNLOAD_CONNECTIONS).await else {
                continue;
            };
            if self.epoch != ACCOUNT_GATE.epoch() {
                return;
            }
            let futs: Vec<_> = (0..lease.len())
                .map(|index| {
                    let client = lease.get(index);
                    async move {
                        tokio::time::timeout(
                            Duration::from_secs(8),
                            client.invoke_in_dc(dc_id, &tl::functions::help::GetConfig {}),
                        )
                        .await
                        .is_ok_and(|result| result.is_ok())
                    }
                })
                .collect();
            let results = futures_util::future::join_all(futs).await;
            if results.iter().any(|ok| !*ok) {
                lease.discard();
            }
        }
    }

    pub async fn restore(route: Route) -> Result<Self> {
        let bytes = fs::read(state_file(ACCOUNT)).context("请先在 Telegram 推流中登录。")?;
        let account: Account = serde_json::from_slice(&bytes).context("本机会话文件损坏。")?;
        let home_id = account.home.id;
        let (connection, _) = Self::open(route, account.api_id, Some(account.home)).await?;
        let pool = load_pool();
        for (dc_id, options) in &pool {
            if *dc_id == home_id {
                continue;
            }
            if let Some(option) = options.first()
                && option.auth_key.is_some()
            {
                connection.session.set_dc_option(option).await?;
            }
        }
        *connection.dc_pool.lock().unwrap() = pool;
        Ok(connection)
    }

    async fn authorize(
        &self,
        api_id: i32,
        api_hash: String,
        mut updates: mpsc::Receiver<UpdatesLike>,
        inbox: &mut Inbox,
    ) -> Result<()> {
        use tl::enums::auth::LoginToken;
        let export = tl::functions::auth::ExportLoginToken {
            api_id,
            api_hash,
            except_ids: vec![],
        };
        loop {
            let mut result = self.client.invoke(&export).await;
            if let Ok(LoginToken::MigrateTo(migrate)) = &result {
                self.session.set_home_dc_id(migrate.dc_id).await?;
                result = self
                    .client
                    .invoke(&tl::functions::auth::ImportLoginToken {
                        token: migrate.token.clone(),
                    })
                    .await;
            }
            match result {
                Ok(LoginToken::Success(_)) => return Ok(()),
                Ok(LoginToken::Token(token)) => {
                    let uri = format!("tg://login?token={}", URL_SAFE_NO_PAD.encode(token.token));
                    let code = qrcode::QrCode::new(uri)?.to_debug_str('1', '0');
                    println!("{}", json!({"id":"login", "type":"qr", "rows":code}));
                    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                    let wait = (token.expires as u64).saturating_sub(now).clamp(2, 35);
                    let _ = timeout(Duration::from_secs(wait), async {
                        while let Some(update) = updates.recv().await {
                            if login_update(update) {
                                break;
                            }
                        }
                    })
                    .await;
                }
                Err(err) if err.is("SESSION_PASSWORD_NEEDED") => {
                    println!("{}", json!({"id":"login", "type":"password"}));
                    let Some(Answer::Password(value)) = inbox.recv().await else {
                        bail!("登录已取消。")
                    };
                    let info = self
                        .client
                        .invoke(&tl::functions::account::GetPassword {})
                        .await?;
                    self.client
                        .check_password(PasswordToken::new(info.into()), value)
                        .await
                        .context("两步验证失败，请重新登录。")?;
                    return Ok(());
                }
                Err(err) if err.is("API_ID_INVALID") => {
                    bail!("应用信息无效，请检查 API ID 和 API Hash。")
                }
                Err(err) if err.is("FLOOD_WAIT") => bail!("登录过于频繁，请稍后再试。"),
                _ => bail!("无法获取登录二维码，请检查桌面代理和应用信息。"),
            }
        }
    }
}

fn login_update(update: UpdatesLike) -> bool {
    use tl::enums::{Update, Updates};
    let login = |update: &Update| matches!(update, Update::LoginToken);
    match update {
        UpdatesLike::Updates(Updates::UpdateShort(v)) => login(&v.update),
        UpdatesLike::Updates(Updates::Updates(v)) => v.updates.iter().any(login),
        UpdatesLike::Updates(Updates::Combined(v)) => v.updates.iter().any(login),
        _ => false,
    }
}

fn persist_new_session(
    gate: &WriteGate,
    account_path: &Path,
    pool_path: &Path,
    peer_path: &Path,
    account: &Account,
) -> Result<()> {
    gate.invalidate_with(|| {
        // Keep the previous session and its DC pool intact unless the
        // replacement session is fully written and synced first. Bumping the
        // epoch also invalidates pool snapshots from the previous session.
        let written = write_json_file(account_path, account);
        if written.is_ok() {
            let _ = fs::remove_file(pool_path);
            let _ = fs::remove_file(peer_path);
        }
        written
    })
    .context("无法保存会话，请在 Telegram 设备列表中检查本次授权。")
}

pub async fn login(route: Route, mut inbox: Inbox) -> Result<Connection> {
    if saved() {
        let connection = Connection::restore(route.clone())
            .await
            .context("暂时无法恢复本机会话，请检查代理；本机会话已保留。")?;
        match connection.client.is_authorized().await {
            Ok(true) => return Ok(connection),
            Ok(false) => {}
            Err(error) => {
                let (message, expired) = crate::errors::describe(&anyhow::Error::new(error));
                if !expired {
                    bail!("{message}");
                }
            }
        }
    }
    println!("{}", json!({"id":"login", "type":"credentials"}));
    let Some(Answer::Credentials(api_id, hash)) = inbox.recv().await else {
        bail!("登录已取消。")
    };
    ensure!(
        api_id > 0 && hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "应用信息格式错误。"
    );
    let (mut connection, updates) = Connection::open(route, api_id, None).await?;
    connection
        .authorize(api_id, hash, updates, &mut inbox)
        .await?;
    let home = connection
        .session
        .dc_option(connection.session.home_dc_id()?)?
        .context("无法保存登录状态。")?;
    ensure!(home.auth_key.is_some(), "无法保存登录状态。");
    let account = Account { api_id, home };
    let account_path = state_file(ACCOUNT);
    let pool_path = state_file(POOL);
    let peer_path = state_file(crate::lookup::PEER_CACHE);
    tokio::task::spawn_blocking(move || {
        persist_new_session(
            &ACCOUNT_GATE,
            &account_path,
            &pool_path,
            &peer_path,
            &account,
        )
    })
    .await
    .context("无法保存会话，请在 Telegram 设备列表中检查本次授权。")??;
    connection.epoch = ACCOUNT_GATE.epoch();
    Ok(connection)
}

pub fn reset() -> Result<()> {
    ACCOUNT_GATE.invalidate_with(|| {
        match fs::remove_dir_all(state_file("migration-archive")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("无法清除旧版会话备份。"),
        }
        let _ = fs::remove_file(state_file(POOL));
        let _ = fs::remove_file(state_file(crate::lookup::PEER_CACHE));
        match fs::remove_file(state_file(ACCOUNT)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("无法清除本机会话文件。"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_client() -> Client {
        let session = Arc::new(MemorySession::default());
        let SenderPool { handle, .. } =
            SenderPool::with_configuration(session, 12345, connection_params(None));
        // runner is never spawned: no sockets or network tasks are created.
        Client::new(handle)
    }

    async fn dummy_pool(forks: usize) -> DownloadClients {
        let mut list = Vec::new();
        for _ in 0..forks {
            list.push(ForkClient {
                client: dummy_client(),
                _transport: Route::Direct.transport().await.unwrap(),
            });
        }
        DownloadClients {
            primary: dummy_client(),
            forks: list,
            broken: AtomicBool::new(false),
        }
    }

    #[tokio::test]
    async fn concurrent_leases_share_healthy_pool_and_discard_isolates_it() -> Result<()> {
        let session = Arc::new(MemorySession::default());
        session.set_home_dc_id(2).await?;
        let transport = Route::Direct.transport().await?;
        let conn = Arc::new(Connection {
            client: dummy_client(),
            route: Route::Direct,
            api_id: 12345,
            epoch: ACCOUNT_GATE.epoch(),
            session,
            _transport: transport,
            dc_pool: Mutex::new(DcPool::new()),
            pools: Mutex::new(HashMap::new()),
            pool_builds: Mutex::new(HashMap::new()),
            slots: Mutex::new(HashMap::new()),
        });
        let shared = Arc::new(dummy_pool(3).await);
        conn.pools.lock().unwrap().insert(4, vec![shared.clone()]);

        let first = conn.acquire_clients(4, 4).await?;
        let second = conn.acquire_clients(4, 4).await?;
        assert!(Arc::ptr_eq(&first.clients, &second.clients));
        assert!(Arc::ptr_eq(&shared, &first.clients));
        assert!(Arc::ptr_eq(
            &first.slots[0].capacity,
            &second.slots[0].capacity
        ));
        drop(first);
        assert!(Arc::ptr_eq(
            &conn.find_cached_clients(4, 4).unwrap(),
            &second.clients
        ));

        let mut second = second;
        second.discard();
        assert!(conn.find_cached_clients(4, 4).is_none());
        assert!(!conn.clients_available(4, 4));
        Ok(())
    }

    #[test]
    fn replacement_session_cleans_old_pool_only_after_successful_write() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gate = WriteGate::new();
        let account_path = dir.path().join("account-rust.json");
        let pool_path = dir.path().join("dc-pool.json");
        let peer_path = dir.path().join("peer-cache.json");
        fs::write(&account_path, b"old-session")?;
        fs::write(&pool_path, b"old-pool")?;
        fs::write(&peer_path, b"old-peers")?;

        // A failed atomic write must leave the old session and pool untouched.
        let blocked_account = dir.path().join("blocked");
        fs::create_dir(&blocked_account)?;
        let old_account: Account = serde_json::from_value(serde_json::json!({
            "api_id": 12345,
            "home": { "id": 2, "ipv4": "127.0.0.1:443", "ipv6": "[::1]:443", "auth_key": "11".repeat(256) }
        }))?;
        let initial_epoch = gate.epoch();
        assert!(
            persist_new_session(
                &gate,
                &blocked_account,
                &pool_path,
                &peer_path,
                &old_account,
            )
            .is_err()
        );
        assert_eq!(gate.epoch(), initial_epoch + 1);
        assert!(!write_pool_snapshot(&gate, initial_epoch, &pool_path, &[]));
        assert_eq!(fs::read(&account_path)?, b"old-session");
        assert_eq!(fs::read(&pool_path)?, b"old-pool");
        assert_eq!(fs::read(&peer_path)?, b"old-peers");

        persist_new_session(&gate, &account_path, &pool_path, &peer_path, &old_account)?;
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&account_path)?)?;
        assert_eq!(saved["api_id"], 12345);
        assert!(!pool_path.exists());
        assert!(!peer_path.exists());
        Ok(())
    }

    #[tokio::test]
    async fn pool_snapshot_write_respects_invalidate_gate() -> Result<()> {
        static GATE: WriteGate = WriteGate::new();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("dc-pool.json");
        let snapshot: Vec<(i32, Vec<DcOption>)> = vec![(4, Vec::new())];

        for _ in 0..20 {
            assert!(write_pool_snapshot(&GATE, GATE.epoch(), &path, &snapshot));
            let old_epoch = GATE.epoch();
            let mut handles = Vec::new();
            for _ in 0..8 {
                let path = path.clone();
                let snapshot = snapshot.clone();
                handles.push(tokio::task::spawn_blocking(move || {
                    write_pool_snapshot(&GATE, old_epoch, &path, &snapshot)
                }));
            }
            GATE.invalidate_with(|| {
                let _ = fs::remove_file(&path);
            });
            for handle in handles {
                handle.await?;
            }
            assert!(!path.exists(), "stale pool writer resurrected dc-pool.json");
        }

        assert!(!write_pool_snapshot(
            &GATE,
            GATE.epoch() - 1,
            &path,
            &snapshot
        ));
        assert!(write_pool_snapshot(&GATE, GATE.epoch(), &path, &snapshot));
        Ok(())
    }
}

pub async fn logout(route: Route) -> Result<()> {
    if saved() {
        let connection = Connection::restore(route).await?;
        if connection.client.is_authorized().await? {
            connection
                .client
                .sign_out()
                .await
                .context("注销失败，已保留本机会话，请稍后重试。")?;
        }
    }
    reset()
}
