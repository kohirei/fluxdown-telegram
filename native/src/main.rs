// SPDX-License-Identifier: GPL-3.0-only
#![cfg_attr(windows, windows_subsystem = "windows")]

mod account;
mod chunks;
mod errors;
mod lookup;
mod pacing;
mod proxy;
mod relay;

use account::{Connection, DownloadSlot};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use lookup::{Locator, PEER_CACHE, PeerIndex};
use pacing::WaitBudget;
use proxy::Route;
use relay::Relay;
use serde::Deserialize;
use serde_json::json;
use std::{
    cmp::Reverse,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::{OwnedSemaphorePermit, mpsc},
    task::JoinSet,
    time::{Instant, timeout},
};

#[derive(Deserialize)]
struct Command {
    id: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Action {
    Login {
        route: Route,
    },
    Check {
        route: Route,
    },
    Logout {
        route: Route,
    },
    Reset,
    Cache {
        clear: bool,
        #[serde(default)]
        save_dir: Option<PathBuf>,
    },
    Download {
        route: Route,
        locator: Locator,
        parallelism: usize,
        save_dir: PathBuf,
    },
    Credentials {
        api_id: i32,
        hash: String,
    },
    Password {
        value: String,
    },
    Link {
        value: String,
    },
    Accept,
    Cancel,
}

enum Answer {
    Credentials(i32, String),
    Password(String),
    Link(String),
    Accept,
}
type Inbox = mpsc::Receiver<Answer>;

const MAX_TRANSIENT_RETRIES: u32 = 5;
const CHUNK_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
// Once sent, an MTProto getFile cannot be retracted by dropping its receiver.
// Keep the slot permit held until the response actually arrives (or this hard
// cap), so hedge losers and timeouts never oversubscribe a connection.
const CHUNK_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
// A hedge is opportunistic: never queue duplicates behind real work.
const CHUNK_HEDGE_DELAY: Duration = Duration::from_millis(2200);

fn retry_backoff(attempt: u32) -> Duration {
    Duration::from_millis(250 * (1u64 << attempt.saturating_sub(1).min(4)))
}

async fn resolve_media(
    id: &str,
    client: &grammers_client::Client,
    index: &PeerIndex,
    locator: &Locator,
) -> Result<lookup::Media> {
    let mut transient = 0u32;
    let mut waits = WaitBudget::default();
    loop {
        match timeout(
            Duration::from_secs(60),
            lookup::resolve(client, index, locator),
        )
        .await
        {
            Ok(Ok(media)) => return Ok(media),
            Ok(Err(error)) => {
                if let Some(wait) = errors::flood_wait(&error) {
                    waits
                        .wait(id, Instant::now() + wait, Duration::ZERO)
                        .await?;
                    continue;
                }
                if errors::is_transient(&error) && transient < MAX_TRANSIENT_RETRIES {
                    transient += 1;
                    tokio::time::sleep(retry_backoff(transient)).await;
                    continue;
                }
                return Err(error);
            }
            Err(_) => {
                transient += 1;
                if transient > MAX_TRANSIENT_RETRIES {
                    bail!("查询 Telegram 超时，请检查桌面代理。");
                }
                tokio::time::sleep(retry_backoff(transient)).await;
            }
        }
    }
}

fn pick_slot(slots: &[DownloadSlot], start: usize, avoid: Option<usize>) -> usize {
    // Several unaligned HTTP readers may ask for indices with the same residue.
    // Use the chunk index only to break ties, not to pin a queue to a client.
    let now = Instant::now();
    (0..slots.len())
        .map(|step| (start + step) % slots.len())
        .filter(|&i| Some(i) != avoid)
        .min_by_key(|&i| {
            let free = slots[i].capacity.available_permits();
            let slow = slots[i].slow.load(Ordering::Relaxed) >= 2;
            (slots[i].cooldown.until(now), free == 0, slow, Reverse(free))
        })
        .expect("at least one candidate download connection")
}

type ChunkResult = std::result::Result<Option<Vec<u8>>, grammers_client::InvocationError>;

// The network future and its permit live in a detached task so that dropping
// the caller's receiver (hedge winner, stream replan, abort, or timeout) never
// frees capacity while the server is still sending the 512 KiB body.
fn run_attempt<Fut>(
    slot: usize,
    permit: OwnedSemaphorePermit,
    fut: Fut,
) -> impl Future<Output = (usize, Result<ChunkResult, tokio::time::error::Elapsed>)>
where
    Fut: Future<Output = ChunkResult> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel::<ChunkResult>();
    tokio::spawn(async move {
        let _permit = permit;
        let _ = timeout(CHUNK_DRAIN_TIMEOUT, async move {
            let result = fut.await;
            let _ = tx.send(result);
        })
        .await;
    });
    async move {
        let result = timeout(CHUNK_ATTEMPT_TIMEOUT, rx).await.map(|received| {
            received.unwrap_or_else(|_| {
                Err(grammers_client::InvocationError::Dropped(
                    "分块请求任务异常结束".into(),
                ))
            })
        });
        (slot, result)
    }
}

async fn fetch_chunk<F, Fut>(
    id: &str,
    index: i32,
    len: usize,
    slots: &[DownloadSlot],
    hedge_delay: Duration,
    mut next: F,
) -> Result<Option<Vec<u8>>>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = ChunkResult> + Send + 'static,
{
    let mut transient = 0u32;
    let mut waits = WaitBudget::default();
    let mut attempt = 0usize;
    loop {
        let base = pick_slot(slots, index as usize + attempt, None);
        if let Some(until) = slots[base].cooldown.until(Instant::now()) {
            // No connection is ready. Never hold a permit while sleeping.
            waits.wait(id, until, Duration::ZERO).await?;
            continue;
        }
        let permit = slots[base].capacity.clone().acquire_owned().await?;
        // A previous holder may have received a wait while we were queued.
        if slots[base].cooldown.until(Instant::now()).is_some() {
            continue;
        }
        let delay = if slots[base].slow.load(Ordering::Relaxed) > 0 {
            Duration::from_millis(1500)
        } else {
            hedge_delay
        };
        let mut pending = FuturesUnordered::new();
        pending.push(run_attempt(base, permit, next(base)));
        let mut can_hedge = slots.len() > 1;
        let hedge = tokio::time::sleep(delay);
        tokio::pin!(hedge);
        let mut base_done = false;
        let mut retry_at: Option<Instant> = None;
        loop {
            if pending.is_empty() {
                break;
            }
            tokio::select! {
                result = pending.next() => match result {
                    Some((slot, Ok(Ok(Some(bytes))))) if bytes.len() == len => {
                        let _ = slots[slot].slow.try_update(
                            Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1),
                        );
                        if slot != base && !base_done {
                            slots[base].slow.fetch_add(1, Ordering::Relaxed);
                        }
                        return Ok(Some(bytes));
                    }
                    Some((slot, Ok(Ok(Some(_))))) => {
                        if slot == base {
                            base_done = true;
                        }
                    }
                    Some((_, Ok(Ok(None)))) => return Ok(None),
                    Some((slot, Ok(Err(error)))) => {
                        if slot == base {
                            base_done = true;
                        }
                        if let grammers_client::InvocationError::Rpc(rpc) = &error {
                            if rpc.is("FILE_REFERENCE_*") {
                                return Ok(None);
                            }
                            if let Some(seconds) = errors::flood_wait_rpc(rpc) {
                                let until = Instant::now() + Duration::from_secs(seconds);
                                slots[slot].cooldown.defer(until);
                                // An already issued hedge can still supply this chunk.
                                retry_at = Some(retry_at.map_or(until, |old| old.max(until)));
                                continue;
                            }
                        }
                        if !errors::is_transient_invocation(&error) {
                            return Err(error.into());
                        }
                    }
                    Some((slot, Err(_))) => {
                        if slot == base {
                            base_done = true;
                        }
                        slots[slot].slow.fetch_add(1, Ordering::Relaxed);
                    }
                    None => break,
                },
                _ = &mut hedge, if can_hedge => {
                    can_hedge = false;
                    let slot = pick_slot(slots, base + 1, Some(base));
                    if slots[slot].cooldown.until(Instant::now()).is_none()
                        && let Ok(permit) = slots[slot].capacity.clone().try_acquire_owned()
                    {
                        pending.push(run_attempt(slot, permit, next(slot)));
                    }
                }
            }
        }
        if let Some(until) = retry_at {
            let jitter = (index as u64 * 37 + attempt as u64 * 17) % 600;
            waits.wait(id, until, Duration::from_millis(jitter)).await?;
            attempt += 1;
            continue;
        }
        transient += 1;
        if transient > MAX_TRANSIENT_RETRIES {
            bail!("接收媒体中断，请检查桌面代理并重试下载。");
        }
        tokio::time::sleep(retry_backoff(transient)).await;
        attempt += 1;
    }
}

async fn wait_for_task(inbox: &mut Inbox) -> Result<()> {
    let answer = timeout(Duration::from_secs(60), inbox.recv())
        .await
        .context("等待 FluxDown 确认下载任务超时，请重试下载。")?;
    ensure!(matches!(answer, Some(Answer::Accept)), "未创建桌面任务。");
    Ok(())
}

async fn download(
    id: &str,
    connection: Arc<Connection>,
    index: Arc<PeerIndex>,
    relay: Relay,
    mut locator: Locator,
    parallelism: usize,
    save_dir: PathBuf,
    mut inbox: Inbox,
) -> Result<()> {
    let client = &connection.client;
    let index = index.as_ref();
    let mut media = Arc::new(match resolve_media(id, client, index, &locator).await {
        Err(err) if err.is::<lookup::NeedsLink>() => {
            println!("{}", json!({"id": id, "type": "link"}));
            let Some(Answer::Link(text)) = timeout(Duration::from_secs(180), inbox.recv())
                .await
                .context("等待消息链接超时，请重新选择媒体。")?
            else {
                bail!("未提供消息链接。")
            };
            locator = lookup::with_link(&locator, text.trim())?;
            resolve_media(id, client, index, &locator).await?
        }
        result => result?,
    });
    ensure!(media.size > 0, "缺少媒体大小。");
    let key = media.key();
    let parallelism = connection.effective_parallelism(media.media_dc_id(), parallelism);
    let mut writer = relay.resume(id, &key, &save_dir).await?;
    let mut plan = writer.plan(parallelism)?;
    let demand = writer.demand();
    let clients_fut = connection.acquire_clients(media.media_dc_id(), parallelism);
    let clients = if connection.clients_available(media.media_dc_id(), parallelism) {
        // Saved or live connections open quickly. Announce the relay key while
        // the desktop task is created and let both run concurrently.
        println!(
            "{}",
            json!({"id":id,"type":"ready","fileName":media.name,"size":media.size,"written":writer.written(),"key":writer.key(),"parallelism":plan.width()})
        );
        let (clients_result, accept_result) = tokio::join!(clients_fut, wait_for_task(&mut inbox));
        let clients = clients_result.context("无法准备媒体下载连接，请检查桌面代理。")?;
        accept_result?;
        clients
    } else {
        // Keep the cold authorization handshake outside the engine's HTTP
        // request deadline. Warm pools can overlap setup with task creation.
        let clients = clients_fut
            .await
            .context("无法准备媒体下载连接，请检查桌面代理。")?;
        println!(
            "{}",
            json!({"id":id,"type":"ready","fileName":media.name,"size":media.size,"written":writer.written(),"key":writer.key(),"parallelism":plan.width()})
        );
        wait_for_task(&mut inbox).await?;
        clients
    };
    let mut last = Instant::now();
    let mut refreshes = 0;
    let clients_ref = &clients;
    loop {
        let source = Arc::clone(&media);
        let mut stream = plan.fetch(&demand, move |index, chunk, len| {
            let source = Arc::clone(&source);
            let next = move |slot: usize| {
                let client = clients_ref.get(slot).clone();
                let source = Arc::clone(&source);
                async move {
                    let mut request = client
                        .iter_download(source.as_ref())
                        .chunk_size(chunk)
                        .skip_chunks(index);
                    request.next().await
                }
            };
            fetch_chunk(id, index, len, clients_ref.slots(), CHUNK_HEDGE_DELAY, next)
        });
        loop {
            let Some((offset, result)) = stream.next().await else {
                return writer.finish().await;
            };
            let bytes = match result {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(error) => {
                    writer.suspend(key);
                    return Err(error);
                }
            };
            writer
                .write_at(offset, &bytes)
                .await
                .context("无法写入推流缓存，请检查下载目录剩余空间和写入权限。")?;
            refreshes = 0;
            let written = writer.written();
            if written == media.size || last.elapsed() >= Duration::from_millis(1000) {
                println!("{}", json!({"id":id,"type":"progress","written":written}));
                last = Instant::now();
            }
        }
        // All requests share this reference. Replan only holes after replacing it.
        drop(stream);
        if refreshes == 3 {
            writer.suspend(key);
            bail!("媒体引用已失效，请重试下载。");
        }
        tokio::time::sleep(Duration::from_secs(1 << refreshes)).await;
        refreshes += 1;
        media = Arc::new(match resolve_media(id, client, index, &locator).await {
            Ok(refreshed) => refreshed,
            Err(error) => {
                writer.suspend(key);
                return Err(error);
            }
        });
        ensure!(media.key() == key, "媒体已变更，请重新选择。");
        plan = writer.plan(parallelism)?;
    }
}

fn failure(id: &str, error: anyhow::Error) {
    let (message, expired) = errors::describe(&error);
    println!(
        "{}",
        json!({"id":id, "type":"failed", "message":message, "expired":expired})
    );
}

fn parse_state_dir(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--state-dir" {
            if let Some(value) = iter.next()
                && !value.is_empty()
                && !value.starts_with("--")
            {
                return Some(PathBuf::from(value));
            }
            return None;
        }
    }
    None
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let state_dir = parse_state_dir(&args).unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&state_dir).context("无法创建插件状态目录。")?;
    account::set_state_dir(state_dir.clone());
    let peer_cache_path = account::state_file(PEER_CACHE);
    let relay = Relay::start(Path::new("tmp"), &state_dir).await?;
    println!(
        "{}",
        json!({"type":"listening", "port":relay.port(), "saved":account::saved()})
    );
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut tasks = JoinSet::<(String, Result<()>, Option<Arc<Connection>>)>::new();
    let mut running = HashMap::<String, (mpsc::Sender<Answer>, tokio::task::AbortHandle)>::new();
    let mut cancelling = HashMap::<_, String>::new();
    let mut current: Option<Arc<Connection>> = None;
    let mut index = Arc::new(PeerIndex::load(&peer_cache_path));
    loop {
        let line = tokio::select! {
            biased;
            Some(result) = tasks.join_next_with_id(), if !tasks.is_empty() => {
                let token = match &result { Ok((token, _)) => *token, Err(err) => err.id() };
                if let Some(id) = cancelling.remove(&token) {
                    // Never discard a replacement writer while the old task is unwinding.
                    relay.discard(&id);
                    println!("{}", json!({"type":"cancelled", "id":id}));
                } else if let Ok((_, (id, outcome, connection))) = result {
                    running.remove(&id);
                    if let Some(connection) = connection
                        && running.is_empty()
                        && current.as_ref().is_none_or(|existing| existing.route != connection.route)
                    {
                        current = Some(connection);
                    }
                    match outcome {
                        Ok(()) => println!("{}", json!({"type":"done", "id":id})),
                        Err(err) => failure(&id, err),
                    }
                }
                index.save(&peer_cache_path);
                continue;
            }
            line = input.next_line() => line?,
        };
        let Some(line) = line else { break };
        let Ok(Command { id, action }) = serde_json::from_str(&line) else {
            bail!("invalid command")
        };
        if let Action::Cache { clear, save_dir } = action {
            if let Some(save_dir) = save_dir {
                relay.register_cache_root(&save_dir);
            }
            let stats = if clear {
                let relay = relay.clone();
                tokio::task::spawn_blocking(move || relay.cache_stats(true)).await?
            } else {
                relay.cache_stats(false)
            };
            println!(
                "{}",
                json!({"type":"cache", "cleared":clear, "stats":stats})
            );
            continue;
        }
        if matches!(action, Action::Cancel) {
            if let Some((_, handle)) = running.remove(&id) {
                cancelling.insert(handle.id(), id);
                handle.abort();
            } else {
                relay.discard(&id);
            }
            continue;
        }
        if cancelling.values().any(|pending| pending == &id) {
            if matches!(action, Action::Download { .. } | Action::Login { .. }) {
                failure(&id, anyhow::anyhow!("上次任务正在中止，请稍后重试。"));
            }
            continue;
        }
        if let Some((tx, _)) = running.get(&id) {
            let answer = match action {
                Action::Credentials { api_id, hash } => Answer::Credentials(api_id, hash),
                Action::Password { value } => Answer::Password(value),
                Action::Link { value } => Answer::Link(value),
                Action::Accept => Answer::Accept,
                _ => continue,
            };
            let _ = tx.try_send(answer);
            continue;
        }
        if running.is_empty() && matches!(action, Action::Logout { .. } | Action::Reset) {
            current = None;
            account::invalidate_account_files();
            index = Arc::new(PeerIndex::default());
            relay.clear_partials();
        } else if running.is_empty() && matches!(action, Action::Login { .. }) {
            // Drop the cached in-memory connection so a replacement login cannot
            // leave the old session active, but keep saved files until replaced.
            current = None;
            index = Arc::new(PeerIndex::load(&peer_cache_path));
        }
        let (tx, inbox) = mpsc::channel(1);
        let task_id = id.clone();
        let handle = match action {
            Action::Download {
                route,
                locator,
                parallelism,
                save_dir,
            } if running.len() < 2 && (running.is_empty() || current.is_some()) => {
                if let Some(conn) = &current
                    && conn.route != route
                {
                    if running.is_empty() {
                        current = None;
                    } else {
                        failure(
                            &id,
                            anyhow::anyhow!("代理设置已变更，请等待当前下载结束后重试。"),
                        );
                        continue;
                    }
                }
                if current.is_none() {
                    match timeout(Duration::from_secs(15), Connection::restore(route)).await {
                        Ok(Ok(connection)) => current = Some(Arc::new(connection)),
                        Ok(Err(err)) => {
                            failure(&id, err);
                            continue;
                        }
                        Err(_) => {
                            failure(&id, anyhow::anyhow!("解析代理超时。"));
                            continue;
                        }
                    }
                }
                let connection = current.as_ref().unwrap().clone();
                let relay = relay.clone();
                let index = index.clone();
                tasks.spawn(async move {
                    let result = download(
                        &task_id,
                        connection,
                        index,
                        relay,
                        locator,
                        parallelism,
                        save_dir,
                        inbox,
                    )
                    .await;
                    (task_id, result, None)
                })
            }
            Action::Check { route } if running.is_empty() => {
                let existing = current
                    .as_ref()
                    .filter(|connection| connection.route == route)
                    .cloned();
                tasks.spawn(async move {
                    let outcome = timeout(Duration::from_secs(15), async {
                        let (connection, fresh) = match existing {
                            Some(connection) => (connection, false),
                            None => (Arc::new(Connection::restore(route).await?), true),
                        };
                        let authorized = connection
                            .client
                            .is_authorized()
                            .await
                            .context("暂时无法验证登录状态，请检查代理。本机会话已保留。")?;
                        ensure!(authorized, errors::ExpiredSession);
                        let warm = connection.clone();
                        tokio::spawn(async move {
                            warm.prewarm().await;
                        });
                        Ok::<_, anyhow::Error>((connection, fresh))
                    })
                    .await;
                    let (result, connection) = match outcome {
                        Ok(Ok((connection, fresh))) => (Ok(()), fresh.then_some(connection)),
                        Ok(Err(err)) => (Err(err), None),
                        Err(_) => (
                            Err(anyhow::anyhow!(
                                "验证登录超时，请检查代理。本机会话已保留。"
                            )),
                            None,
                        ),
                    };
                    (task_id, result, connection)
                })
            }
            Action::Login { route } if running.is_empty() => tasks.spawn(async move {
                let result = timeout(Duration::from_secs(300), account::login(route, inbox))
                    .await
                    .context("登录超时，请重试。")
                    .and_then(|r| r);
                match result {
                    Ok(connection) => (task_id, Ok(()), Some(Arc::new(connection))),
                    Err(error) => (task_id, Err(error), None),
                }
            }),
            Action::Logout { route } if running.is_empty() => tasks.spawn(async move {
                let result = timeout(Duration::from_secs(45), account::logout(route))
                    .await
                    .context("注销超时，请检查代理。")
                    .and_then(|r| r);
                (task_id, result, None)
            }),
            Action::Reset if running.is_empty() => {
                match account::reset() {
                    Ok(()) => println!("{}", json!({"type":"done", "id":id})),
                    Err(error) => failure(&id, error),
                }
                continue;
            }
            Action::Download { .. }
            | Action::Check { .. }
            | Action::Login { .. }
            | Action::Logout { .. }
            | Action::Reset => {
                failure(&id, anyhow::anyhow!("有其他任务正在运行，请稍后重试。"));
                continue;
            }
            _ => continue,
        };
        running.insert(id, (tx, handle));
    }
    relay.flush_state();
    tasks.shutdown().await;
    Ok(())
}

// 宿主可能以最小环境启动子进程,Winsock 提供程序初始化需要 SystemRoot。
#[cfg(windows)]
fn ensure_windows_env() {
    if std::env::var_os("SystemRoot").is_some() {
        return;
    }
    let root =
        std::env::var_os("windir").unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    // 安全:在创建 tokio 工作线程之前调用,此时没有线程并发读取环境。
    unsafe {
        std::env::set_var("SystemRoot", &root);
        if std::env::var_os("windir").is_none() {
            std::env::set_var("windir", &root);
        }
    }
}

fn main() {
    #[cfg(windows)]
    ensure_windows_env();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("无法创建异步运行时");
    runtime.block_on(async {
        if run().await.is_err() {
            println!(
                "{}",
                json!({"type":"error","message":"Rust 服务异常，请检查数据目录和客户端版本。"})
            );
            std::process::exit(1);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::{InvocationError, sender::RpcError};

    #[test]
    fn state_dir_argument_parsing_is_strict_and_optional() {
        let parse = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            parse_state_dir(&owned)
        };
        assert_eq!(parse(&[]), None);
        assert_eq!(
            parse(&["--state-dir", r"C:\state dir"]),
            Some(PathBuf::from(r"C:\state dir"))
        );
        assert_eq!(
            parse(&["--other", "x", "--state-dir", "/tmp/state"]),
            Some(PathBuf::from("/tmp/state"))
        );
        assert_eq!(parse(&["--state-dir"]), None);
        assert_eq!(parse(&["--state-dir", "--flag"]), None);
        assert_eq!(parse(&["--state-dir", ""]), None);
    }

    fn rpc(code: i32, name: &str, value: Option<u32>) -> InvocationError {
        InvocationError::Rpc(RpcError {
            code,
            name: name.into(),
            value,
            caused_by: None,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn chunk_waits_and_retries_after_flood_wait() -> Result<()> {
        let mut calls = 0u32;
        let bytes = fetch_chunk(
            "test",
            7,
            3,
            &[DownloadSlot::default()],
            CHUNK_HEDGE_DELAY,
            |_slot| {
                calls += 1;
                let call = calls;
                async move {
                    if call == 1 {
                        Err(rpc(420, "FLOOD_WAIT", Some(1)))
                    } else {
                        Ok(Some(vec![1, 2, 3]))
                    }
                }
            },
        )
        .await?;
        assert_eq!(bytes, Some(vec![1, 2, 3]));
        assert_eq!(calls, 2);
        Ok(())
    }

    #[tokio::test]
    async fn chunk_refreshes_reference_and_does_not_retry_fatal_rpc() -> Result<()> {
        let mut calls = 0u32;
        let slots = [DownloadSlot::default()];
        let refreshed = fetch_chunk("test", 0, 2, &slots, CHUNK_HEDGE_DELAY, |_slot| {
            calls += 1;
            async move { Err(rpc(400, "FILE_REFERENCE_EXPIRED", None)) }
        })
        .await?;
        assert_eq!(refreshed, None);
        assert_eq!(calls, 1);

        calls = 0;
        let error = fetch_chunk("test", 0, 2, &slots, CHUNK_HEDGE_DELAY, |_slot| {
            calls += 1;
            async move { Err(rpc(400, "MEDIA_EMPTY", None)) }
        })
        .await
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(errors::describe(&error).0.contains("媒体已失效"));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn mid_stream_wait_preserves_completed_chunks_and_retries_only_the_hole() -> Result<()> {
        let plan = chunks::Plan::new(3 * 512 * 1024 + 1, &Default::default(), 1)?;
        let slots = [DownloadSlot::default()];
        let demand = chunks::Demand::default();
        let start = Instant::now();
        let attempts = [const { std::cell::Cell::new(0) }; 4];
        let mut received = Vec::new();
        let mut stream = plan.fetch(&demand, |index, _, len| {
            let count = &attempts[index as usize];
            fetch_chunk("test", index, len, &slots, CHUNK_HEDGE_DELAY, move |_| {
                count.set(count.get() + 1);
                let limited = index == 2 && count.get() == 1;
                async move {
                    if limited {
                        Err(rpc(420, "FLOOD_PREMIUM_WAIT", Some(45)))
                    } else {
                        Ok(Some(vec![index as u8; len]))
                    }
                }
            })
        });
        while let Some((offset, bytes)) = stream.next().await {
            let bytes = bytes?.unwrap();
            received.push((offset, bytes[0], bytes.len()));
        }
        drop(stream);
        assert_eq!(attempts.map(|n| n.get()), [1, 1, 2, 1]);
        assert_eq!(
            received,
            [
                (0, 0, 524288),
                (524288, 1, 524288),
                (1048576, 2, 524288),
                (1572864, 3, 1)
            ]
        );
        assert!(start.elapsed() >= Duration::from_secs(45));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn excessive_or_persistent_wait_reaches_desktop_with_seconds() {
        for (seconds, calls_expected) in [(121, 1), (120, 3)] {
            let mut calls = 0;
            let error = fetch_chunk(
                "test",
                0,
                2,
                &[DownloadSlot::default()],
                CHUNK_HEDGE_DELAY,
                |_| {
                    calls += 1;
                    async move { Err(rpc(420, "FLOOD_WAIT", Some(seconds))) }
                },
            )
            .await
            .unwrap_err();
            let (message, expired) = errors::describe(&error);
            assert!(message.contains(&format!("{seconds} 秒")));
            assert!(!expired);
            assert_eq!(calls, calls_expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_a_wait_releases_capacity_and_respects_server_deadline() -> Result<()> {
        let slots = [DownloadSlot::default()];
        let free = slots[0].capacity.available_permits();
        let start = Instant::now();
        let pending = fetch_chunk("test", 0, 1, &slots, CHUNK_HEDGE_DELAY, |_| async {
            Err(rpc(420, "FLOOD_WAIT", Some(30)))
        });
        assert!(timeout(Duration::from_secs(1), pending).await.is_err());
        assert_eq!(slots[0].capacity.available_permits(), free);
        let bytes = fetch_chunk("test", 0, 1, &slots, CHUNK_HEDGE_DELAY, |_| async move {
            assert!(start.elapsed() >= Duration::from_secs(30));
            Ok(Some(vec![9]))
        })
        .await?;
        assert_eq!(bytes, Some(vec![9]));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn flood_on_one_attempt_does_not_discard_a_valid_hedge() -> Result<()> {
        let slots = [DownloadSlot::default(), DownloadSlot::default()];
        let bytes = fetch_chunk("test", 0, 1, &slots, CHUNK_HEDGE_DELAY, |slot| async move {
            if slot == 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Err(rpc(420, "FLOOD_WAIT", Some(45)))
            } else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok(Some(vec![7]))
            }
        })
        .await?;
        assert_eq!(bytes, Some(vec![7]));
        let next = fetch_chunk("test", 2, 1, &slots, CHUNK_HEDGE_DELAY, |slot| async move {
            assert_eq!(slot, 1);
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok(Some(vec![8]))
        })
        .await?;
        assert_eq!(next, Some(vec![8]));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn task_acceptance_timeout_is_not_reported_as_a_telegram_failure() {
        let (_tx, mut inbox) = mpsc::channel(1);
        let error = wait_for_task(&mut inbox).await.unwrap_err();
        assert!(
            errors::describe(&error)
                .0
                .contains("等待 FluxDown 确认下载任务超时")
        );
    }

    #[tokio::test]
    async fn slow_attempt_is_hedged_on_another_client() -> Result<()> {
        let mut calls = 0u32;
        let started = Instant::now();
        let slots = [DownloadSlot::default(), DownloadSlot::default()];
        let capacity = slots[0].capacity.available_permits();
        let bytes = fetch_chunk("test", 0, 3, &slots, Duration::from_millis(20), |slot| {
            calls += 1;
            async move {
                if slot == 0 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Ok(Some(vec![1, 2, 3]))
            }
        })
        .await?;
        assert_eq!(bytes, Some(vec![1, 2, 3]));
        assert_eq!(calls, 2);
        assert!(started.elapsed() < Duration::from_millis(400));
        assert!(slots[0].slow.load(Ordering::Relaxed) >= 1);
        assert_eq!(slots[1].slow.load(Ordering::Relaxed), 0);
        // The slow base request still runs on the wire until 500ms, so its
        // permit remains held until the detached drain finishes it.
        assert_eq!(slots[0].capacity.available_permits(), capacity - 1);
        assert_eq!(slots[1].capacity.available_permits(), capacity);
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert!(
            slots
                .iter()
                .all(|s| s.capacity.available_permits() == capacity)
        );
        Ok(())
    }

    #[test]
    fn slow_clients_are_skipped_when_healthy_ones_exist() {
        let slots: [DownloadSlot; 3] = std::array::from_fn(|_| DownloadSlot::default());
        slots[0].slow.store(2, Ordering::Relaxed);
        assert_eq!(pick_slot(&slots, 0, None), 1);
        let _busy = slots[1].capacity.try_acquire().unwrap();
        assert_eq!(pick_slot(&slots, 0, None), 2);
        assert_eq!(pick_slot(&slots, 0, Some(2)), 1);
        slots[1].slow.store(2, Ordering::Relaxed);
        slots[2].slow.store(2, Ordering::Relaxed);
        assert_eq!(pick_slot(&slots, 0, None), 0);
        assert_eq!(pick_slot(&slots, 0, Some(0)), 2);
    }

    #[tokio::test]
    async fn saturated_alternate_gets_no_duplicate_request() -> Result<()> {
        let slots = [DownloadSlot::default(), DownloadSlot::default()];
        let mut busy = Vec::new();
        while let Ok(permit) = slots[1].capacity.try_acquire() {
            busy.push(permit);
        }
        let bytes = fetch_chunk(
            "test",
            1,
            1,
            &slots,
            Duration::from_millis(1),
            |slot| async move {
                assert_eq!(slot, 0, "the other connection is at its limit");
                tokio::time::sleep(Duration::from_millis(30)).await;
                Ok(Some(vec![42]))
            },
        )
        .await?;
        assert_eq!(bytes, Some(vec![42]));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn hedge_loser_keeps_its_permit_until_the_request_finishes() -> Result<()> {
        let slots = [DownloadSlot::default(), DownloadSlot::default()];
        let capacity = slots[0].capacity.available_permits();
        let bytes = fetch_chunk(
            "test",
            0,
            3,
            &slots,
            Duration::from_millis(20),
            |slot| async move {
                if slot == 0 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok(Some(vec![1, 2, 3]))
                } else {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    Ok(Some(vec![3, 2, 1]))
                }
            },
        )
        .await?;
        assert_eq!(bytes, Some(vec![3, 2, 1]));
        // Winner returned at t≈60ms while slot 0's request still runs until t=5s.
        assert_eq!(slots[0].capacity.available_permits(), capacity - 1);
        assert_eq!(slots[1].capacity.available_permits(), capacity);
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(slots[0].capacity.available_permits(), capacity);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_attempt_keeps_its_permit_until_response_arrives() -> Result<()> {
        let slots = [DownloadSlot::default()];
        let capacity = slots[0].capacity.available_permits();
        let calls = std::sync::atomic::AtomicU32::new(0);
        let bytes = fetch_chunk("test", 0, 1, &slots, CHUNK_HEDGE_DELAY, |_| {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if call == 0 {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    Ok(Some(vec![7]))
                } else {
                    Ok(Some(vec![9]))
                }
            }
        })
        .await?;
        assert_eq!(bytes, Some(vec![9]));
        // First attempt timed out at t=10s and retry finished at t≈10.25s; the
        // first request is still arriving on the wire until t=15s.
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(slots[0].capacity.available_permits(), capacity - 1);
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(slots[0].capacity.available_permits(), capacity);
        Ok(())
    }
}
