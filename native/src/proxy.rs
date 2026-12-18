// SPDX-License-Identifier: GPL-3.0-only
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use std::{net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Route {
    Direct,
    Socks5 { addr: String, port: u16 },
    Socks4 { addr: String, port: u16 },
    Http { addr: String, port: u16 },
}

pub struct Transport {
    pub url: Option<String>,
    adapter: Option<JoinHandle<()>>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(task) = self.adapter.take() {
            task.abort();
        }
    }
}

impl Route {
    pub async fn transport(&self) -> Result<Transport> {
        let (host, port) = match self {
            Self::Direct => {
                return Ok(Transport {
                    url: None,
                    adapter: None,
                });
            }
            Self::Socks5 { addr, port }
            | Self::Socks4 { addr, port }
            | Self::Http { addr, port } => (addr, *port),
        };
        ensure!(
            port > 0
                && !host.is_empty()
                && host.len() <= 253
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
        );
        if matches!(self, Self::Socks5 { .. }) {
            let endpoint = tokio::net::lookup_host((host.as_str(), port))
                .await?
                .next()
                .ok_or_else(|| anyhow::anyhow!("proxy address"))?;
            return Ok(Transport {
                url: Some(format!("socks5://{endpoint}")),
                adapter: None,
            });
        }
        // grammers 0.12 only speaks SOCKS5. Bridge its authenticated loopback
        // connections to the selected upstream, with no direct-connect branch.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut secret = [0; 24];
        getrandom::fill(&mut secret).map_err(|_| anyhow::anyhow!("random"))?;
        let password = URL_SAFE_NO_PAD.encode(secret);
        let url = format!("socks5://tg:{password}@{}", listener.local_addr()?);
        let route = Arc::new((self.clone(), password));
        let adapter = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
                    result = listener.accept(), if tasks.len() < 16 => {
                        let Ok((mut local, _)) = result else { break };
                        let route = route.clone();
                        tasks.spawn(async move {
                            if let Ok(Ok(mut remote)) = timeout(Duration::from_secs(15), handshake(&mut local, &route.0, &route.1)).await {
                                let _ = copy_bidirectional(&mut local, &mut remote).await;
                            }
                        });
                    }
                }
            }
        });
        Ok(Transport {
            url: Some(url),
            adapter: Some(adapter),
        })
    }
}

async fn handshake(local: &mut TcpStream, route: &Route, password: &str) -> Result<TcpStream> {
    let mut hello = [0; 4];
    local.read_exact(&mut hello).await?;
    ensure!(hello == [5, 2, 0, 2]);
    local.write_all(&[5, 2]).await?;
    let mut auth = [0; 37];
    local.read_exact(&mut auth).await?;
    ensure!(&auth[..5] == b"\x01\x02tg\x20" && &auth[5..] == password.as_bytes());
    local.write_all(&[1, 0]).await?;
    let mut request = [0; 10];
    local.read_exact(&mut request).await?;
    ensure!(request[..4] == [5, 1, 0, 1]);
    let target = Ipv4Addr::new(request[4], request[5], request[6], request[7]);
    let port = u16::from_be_bytes([request[8], request[9]]);
    let remote = match route {
        Route::Http {
            addr,
            port: proxy_port,
        } => {
            let mut remote = TcpStream::connect((addr.as_str(), *proxy_port)).await?;
            let request =
                format!("CONNECT {target}:{port} HTTP/1.1\r\nHost: {target}:{port}\r\n\r\n");
            remote.write_all(request.as_bytes()).await?;
            let mut header = Vec::with_capacity(256);
            while !header.ends_with(b"\r\n\r\n") {
                ensure!(header.len() < 8192);
                header.push(remote.read_u8().await?);
            }
            ensure!(
                matches!(header.get(..12), Some(b"HTTP/1.1 200" | b"HTTP/1.0 200"))
                    && matches!(header[12], b' ' | b'\r')
            );
            remote
        }
        Route::Socks4 { addr, port } => {
            let mut remote = TcpStream::connect((addr.as_str(), *port)).await?;
            remote
                .write_all(&[
                    4, 1, request[8], request[9], request[4], request[5], request[6], request[7], 0,
                ])
                .await?;
            let mut reply = [0; 8];
            remote.read_exact(&mut reply).await?;
            ensure!(reply[..2] == [0, 90]);
            remote
        }
        _ => anyhow::bail!("invalid adapter"),
    };
    local.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    Ok(remote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn routes_require_an_explicit_choice() {
        assert!(serde_json::from_str::<Route>("null").is_err());
        assert!(serde_json::from_str::<Route>(r#"{"type":"pac"}"#).is_err());
        assert!(Route::Direct.transport().await.unwrap().url.is_none());
        assert_eq!(
            Route::Socks5 {
                addr: "127.0.0.1".into(),
                port: 1080
            }
            .transport()
            .await
            .unwrap()
            .url
            .as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
    }

    #[tokio::test]
    async fn upstream_must_accept_before_forwarding() -> Result<()> {
        for http in [true, false] {
            for accept in [true, false] {
                let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
                let port = upstream.local_addr()?.port();
                let addr = "127.0.0.1".into();
                let route = if http {
                    Route::Http { addr, port }
                } else {
                    Route::Socks4 { addr, port }
                };
                let transport = route.transport().await?;
                let (password, address) = transport
                    .url
                    .as_deref()
                    .unwrap()
                    .strip_prefix("socks5://tg:")
                    .unwrap()
                    .split_once('@')
                    .unwrap();
                let mut client = TcpStream::connect(address).await?;
                client.write_all(b"\x05\x02\x00\x02\x01\x02tg\x20").await?;
                client.write_all(password.as_bytes()).await?;
                client
                    .write_all(&[5, 1, 0, 1, 192, 0, 2, 1, 1, 187])
                    .await?;
                let (mut peer, _) = timeout(Duration::from_secs(2), upstream.accept()).await??;
                let mut response = [0; 4];
                client.read_exact(&mut response).await?;
                assert_eq!(response, [5, 2, 1, 0]);
                if http {
                    let expected = b"CONNECT 192.0.2.1:443 HTTP/1.1\r\nHost: 192.0.2.1:443\r\n\r\n";
                    let mut request = vec![0; expected.len()];
                    peer.read_exact(&mut request).await?;
                    assert_eq!(request, expected);
                    peer.write_all(if accept {
                        b"HTTP/1.1 200 OK\r\n\r\n"
                    } else {
                        b"HTTP/1.1 403 No\r\n\r\n"
                    })
                    .await?;
                } else {
                    let mut request = [0; 9];
                    peer.read_exact(&mut request).await?;
                    assert_eq!(request, [4, 1, 1, 187, 192, 0, 2, 1, 0]);
                    peer.write_all(&[0, if accept { 90 } else { 91 }, 0, 0, 0, 0, 0, 0])
                        .await?;
                }
                let mut reply = [0; 10];
                if accept {
                    client.read_exact(&mut reply).await?;
                    assert_eq!(reply[1], 0);
                    client.write_all(b"data").await?;
                    peer.read_exact(&mut response).await?;
                    assert_eq!(&response, b"data");
                } else {
                    assert_eq!(client.read(&mut reply).await?, 0);
                }
            }
        }
        Ok(())
    }
}
