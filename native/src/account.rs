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
    path::Path,
    sync::{Arc, Mutex, atomic::AtomicU32},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};

const ACCOUNT: &str = "account-rust.json";
const POOL: &str = "dc-pool.json";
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
    let Ok(bytes) = fs::read(POOL) else {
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

fn save_pool(pool: &DcPool) {
    let snapshot: Vec<(i32, Vec<DcOption>)> = pool
        .iter()
        .map(|(dc_id, options)| (*dc_id, options.clone()))
        .collect();
    let write = || -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(".")?;
        serde_json::to_writer(&mut file, &snapshot)?;
        file.as_file().sync_all()?;
        file.persist(POOL).map_err(|error| error.error)?;
        Ok(())
    };
    // Best effort: a read-only or full data directory must not fail downloads.
    let _ = write();
}

pub fn clear_pool_cache() {
    let _ = fs::remove_file(POOL);
}

pub struct Connection {
    pub client: Client,
    pub route: Route,
    api_id: i32,
    session: Arc<MemorySession>,
    _transport: Transport,
    dc_pool: Mutex<DcPool>,
    pools: Mutex<HashMap<i32, Vec<Arc<DownloadClients>>>>,
    // Two transfers to the same DC can lease distinct clients backed by the
    // same saved authorizations. Share the limits even while leases overlap.
    slots: Mutex<HashMap<i32, Arc<[DownloadSlot; MAX_DOWNLOAD_CONNECTIONS]>>>,
}

pub struct DownloadClients {
    primary: Client,
    forks: Vec<ForkClient>,
}

pub struct DownloadSlot {
    pub slow: AtomicU32,
    pub capacity: Semaphore,
    pub cooldown: Cooldown,
}

impl Default for DownloadSlot {
    fn default() -> Self {
        Self {
            slow: AtomicU32::new(0),
            capacity: Semaphore::new(MAX_PER_CONNECTION),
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
    clients: Option<Arc<DownloadClients>>,
    slots: Arc<[DownloadSlot; MAX_DOWNLOAD_CONNECTIONS]>,
    connection: Arc<Connection>,
    dc_id: i32,
}

impl Deref for ClientLease {
    type Target = DownloadClients;

    fn deref(&self) -> &DownloadClients {
        self.clients.as_ref().expect("client lease is active")
    }
}

impl ClientLease {
    pub fn slots(&self) -> &[DownloadSlot] {
        &self.slots[..self.len()]
    }

    pub fn discard(&mut self) {
        self.clients = None;
    }
}

impl Drop for ClientLease {
    fn drop(&mut self) {
        let Some(clients) = self.clients.take() else {
            return;
        };
        let mut pools = self.connection.pools.lock().unwrap();
        let list = pools.entry(self.dc_id).or_default();
        if list.len() < 2 {
            list.push(clients);
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.client.disconnect();
    }
}

pub fn saved() -> bool {
    Path::new(ACCOUNT).is_file()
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
                session,
                _transport: transport,
                dc_pool: Mutex::new(DcPool::new()),
                pools: Mutex::new(HashMap::new()),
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
            save_pool(&pool);
        }
        Ok(DownloadClients {
            primary: self.client.clone(),
            forks: fork_clients,
        })
    }

    // True when acquire_clients can return without waiting for a new Telegram
    // authorization handshake (live cached pool or persisted auth keys).
    pub fn clients_available(&self, dc_id: i32, parallelism: usize) -> bool {
        if self.session.home_dc_id().ok() == Some(dc_id) {
            return true;
        }
        let count = parallelism.clamp(1, MAX_DOWNLOAD_CONNECTIONS);
        if self
            .pools
            .lock()
            .unwrap()
            .get(&dc_id)
            .is_some_and(|list| list.iter().any(|clients| clients.len() >= count))
        {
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
        let cached = {
            let mut pools = self.pools.lock().unwrap();
            pools.get_mut(&dc_id).and_then(|list| {
                list.iter()
                    .position(|clients| clients.len() >= count)
                    .map(|index| list.remove(index))
            })
        };
        let clients = match cached {
            Some(clients) => clients,
            None => Arc::new(self.build_clients(dc_id, count).await?),
        };
        let slots = self
            .slots
            .lock()
            .unwrap()
            .entry(dc_id)
            .or_insert_with(|| Arc::new(std::array::from_fn(|_| DownloadSlot::default())))
            .clone();
        Ok(ClientLease {
            clients: Some(clients),
            slots,
            connection: Arc::clone(self),
            dc_id,
        })
    }

    // Reconnect pools saved from previous runs in the background after account
    // verification so the first media click finds open media-DC connections.
    pub async fn prewarm(self: &Arc<Self>) {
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
            let Ok(mut lease) = self.acquire_clients(dc_id, MAX_DOWNLOAD_CONNECTIONS).await else {
                continue;
            };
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
        let bytes = fs::read(ACCOUNT).context("请先在 Telegram 推流中登录。")?;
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

pub async fn login(route: Route, mut inbox: Inbox) -> Result<()> {
    if saved() {
        let connection = Connection::restore(route.clone()).await?;
        if connection.client.is_authorized().await? {
            return Ok(());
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
    let (connection, updates) = Connection::open(route, api_id, None).await?;
    connection
        .authorize(api_id, hash, updates, &mut inbox)
        .await?;
    let home = connection
        .session
        .dc_option(connection.session.home_dc_id()?)?
        .context("无法保存登录状态。")?;
    ensure!(home.auth_key.is_some(), "无法保存登录状态。");
    clear_pool_cache();
    let mut file = tempfile::NamedTempFile::new_in(".")?;
    serde_json::to_writer(&mut file, &Account { api_id, home })?;
    file.as_file().sync_all()?;
    file.persist(ACCOUNT)
        .context("无法保存会话，请在 Telegram 设备列表中检查本次授权。")?;
    Ok(())
}

pub fn reset() -> Result<()> {
    clear_pool_cache();
    match fs::remove_file(ACCOUNT) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("无法清除本机会话文件。"),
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
        reset()?;
    }
    Ok(())
}
