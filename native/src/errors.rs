// SPDX-License-Identifier: GPL-3.0-only
use anyhow::Error;
use grammers_client::{InvocationError, sender::RpcError};
use std::{fmt, io, time::Duration};

#[derive(Debug)]
pub struct ExpiredSession;

impl fmt::Display for ExpiredSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("登录已失效，请重新登录。")
    }
}

impl std::error::Error for ExpiredSession {}

#[derive(Debug)]
pub struct RateLimit(pub u64);

impl fmt::Display for RateLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Telegram 请求过于频繁，需要等待 {} 秒后重试。", self.0)
    }
}

impl std::error::Error for RateLimit {}

fn starts_chinese(text: &str) -> bool {
    text.starts_with(|ch: char| ('\u{4e00}'..='\u{9fff}').contains(&ch))
}

fn rpc_name(rpc: &RpcError) -> String {
    if rpc
        .name
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        rpc.name.clone()
    } else {
        "UNKNOWN".into()
    }
}

fn is_auth_rpc(rpc: &RpcError) -> bool {
    rpc.code == 401
        || matches!(
            rpc.name.as_str(),
            "AUTH_KEY_UNREGISTERED"
                | "AUTH_KEY_INVALID"
                | "AUTH_KEY_PERM_EMPTY"
                | "AUTH_KEY_DUPLICATED"
                | "SESSION_REVOKED"
                | "SESSION_EXPIRED"
                | "USER_DEACTIVATED"
        )
}

/// Telegram's server-requested pacing wait. `PEER_FLOOD` is a separate ban-like
/// restriction without a meaningful wait value and must not loop forever.
pub fn flood_wait_rpc(rpc: &RpcError) -> Option<u64> {
    if rpc.name == "PEER_FLOOD" {
        return None;
    }
    if rpc.code == 420
        || rpc.name.starts_with("FLOOD_WAIT")
        || rpc.name.starts_with("FLOOD_PREMIUM_WAIT")
        || rpc.name.starts_with("SLOWMODE_WAIT")
    {
        return Some(u64::from(rpc.value.unwrap_or(2)).max(1));
    }
    None
}

pub fn flood_wait(error: &Error) -> Option<Duration> {
    error.chain().find_map(|cause| {
        let InvocationError::Rpc(rpc) = cause.downcast_ref::<InvocationError>()? else {
            return None;
        };
        flood_wait_rpc(rpc).map(Duration::from_secs)
    })
}

pub fn is_transient_invocation(error: &InvocationError) -> bool {
    match error {
        InvocationError::Io(_)
        | InvocationError::Dropped(_)
        | InvocationError::Transport(_)
        | InvocationError::Deserialize(_) => true,
        InvocationError::Rpc(rpc) => {
            rpc.code >= 500
                || rpc.code == 303
                || rpc.name.starts_with("FILE_REFERENCE_")
                || flood_wait_rpc(rpc).is_some()
        }
        _ => false,
    }
}

pub fn is_transient(error: &Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<InvocationError>()
            .is_some_and(is_transient_invocation)
    })
}

fn describe_rpc(rpc: &RpcError) -> (String, bool) {
    let name = rpc_name(rpc);
    if is_auth_rpc(rpc) {
        let message = if rpc.name == "AUTH_KEY_DUPLICATED" {
            "登录会话已被其他连接替代，请重新登录。"
        } else {
            "Telegram 登录已失效，请重新登录。"
        };
        return (message.into(), true);
    }
    let message = match rpc.name.as_str() {
        "PEER_FLOOD" => "Telegram 限制了此账号的请求，请稍后重试。".into(),
        "CHANNEL_PRIVATE"
        | "CHANNEL_INVALID"
        | "CHAT_ID_INVALID"
        | "CHAT_FORWARDS_RESTRICTED"
        | "CHAT_SEND_MEDIA_FORBIDDEN"
        | "CHAT_WRITE_FORBIDDEN"
        | "CHAT_ADMIN_REQUIRED"
        | "USER_RESTRICTED"
        | "TAKEOUT_REQUIRED" => {
            "无法访问该聊天或媒体，请确认账号仍在该频道或群组且有查看权限。".into()
        }
        "FILE_REFERENCE_EXPIRED" | "FILE_REFERENCE_INVALID" => {
            "媒体引用已失效，请重新打开消息后重试。".into()
        }
        "FILE_PART_INVALID"
        | "FILE_PARTS_INVALID"
        | "FILE_PARTOUT_OF_RANGE"
        | "FILE_ID_INVALID"
        | "LOCATION_INVALID"
        | "MEDIA_EMPTY"
        | "MESSAGE_EMPTY"
        | "MSG_ID_INVALID"
        | "MESSAGE_ID_INVALID" => "该媒体已失效或无法访问，请重新打开消息后重试。".into(),
        "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => {
            "应用信息无效，请检查 API ID 和 API Hash。".into()
        }
        _ if rpc.code >= 500 => {
            format!("Telegram 服务器暂时异常（{name}），请稍后重试。")
        }
        _ => format!("Telegram 返回错误：{name}（代码 {}），请重试。", rpc.code),
    };
    (message, false)
}

fn describe_invocation(error: &InvocationError) -> (String, bool) {
    match error {
        InvocationError::Rpc(rpc) => describe_rpc(rpc),
        InvocationError::Io(_) => (
            "无法连接 Telegram 服务器，请检查桌面代理出口和网络。".into(),
            false,
        ),
        InvocationError::Transport(_) => (
            "Telegram 连接被中断，请检查桌面代理出口后重试。".into(),
            false,
        ),
        InvocationError::Authentication(_) => (
            "无法与 Telegram 建立加密连接，请检查桌面代理出口或稍后重试。".into(),
            false,
        ),
        InvocationError::Deserialize(_) => ("Telegram 返回了异常响应，请重试。".into(), false),
        InvocationError::Dropped(_) => ("Telegram 请求被中断，请重试。".into(), false),
        InvocationError::InvalidDc => ("媒体所在的数据中心暂不可用，请重试。".into(), false),
        InvocationError::Session(_) => ("Telegram 会话异常，请重新登录。".into(), true),
    }
}

fn describe_io(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::TimedOut
        | io::ErrorKind::NotConnected
        | io::ErrorKind::AddrNotAvailable
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof => {
            "无法连接 Telegram 服务器，请检查桌面代理出口和网络。".into()
        }
        io::ErrorKind::PermissionDenied => {
            "没有访问或写入权限，请检查下载目录和插件数据目录。".into()
        }
        _ => "本地读写失败，请检查下载目录剩余空间和写入权限。".into(),
    }
}

/// Translate errors into user-facing Chinese without leaking raw transport,
/// RPC, filesystem or parser details. Returns whether the login expired.
pub fn describe(error: &Error) -> (String, bool) {
    // A server wait must not be hidden by setup context or by the language
    // of the first character in the formatted message.
    if let Some(limit) = error.downcast_ref::<RateLimit>() {
        return (limit.to_string(), false);
    }
    let invocation = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<InvocationError>());
    let mut expired = error.chain().any(|cause| cause.is::<ExpiredSession>());
    if let Some(InvocationError::Rpc(rpc)) = invocation {
        if let Some(seconds) = flood_wait_rpc(rpc) {
            return (RateLimit(seconds).to_string(), false);
        }
        expired |= is_auth_rpc(rpc);
    }
    let text = error.to_string();
    if starts_chinese(&text) {
        return (text, expired);
    }
    if let Some(invocation) = invocation {
        let (message, auth_expired) = describe_invocation(invocation);
        return (message, expired || auth_expired);
    }
    if let Some(io_error) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
    {
        return (describe_io(io_error), expired);
    }
    (
        "Telegram 操作失败，请重试；若持续失败请查看 FluxDown 运行日志。".into(),
        expired,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(code: i32, name: &str, value: Option<u32>) -> Error {
        Error::new(InvocationError::Rpc(RpcError {
            code,
            name: name.into(),
            value,
            caused_by: None,
        }))
    }

    #[test]
    fn flood_wait_reports_seconds_and_is_retryable() {
        let error = rpc(420, "FLOOD_WAIT", Some(2));
        assert_eq!(flood_wait(&error), Some(Duration::from_secs(2)));
        let (message, expired) = describe(&error);
        assert_eq!(message, "Telegram 请求过于频繁，需要等待 2 秒后重试。");
        assert!(!expired);
        assert!(is_transient(&error));
        assert_eq!(
            flood_wait(&rpc(420, "FLOOD_WAIT", Some(90))),
            Some(Duration::from_secs(90))
        );
        assert_eq!(flood_wait(&rpc(420, "PEER_FLOOD", None)), None);
        let limited = rpc(420, "FLOOD_PREMIUM_WAIT", Some(121))
            .context("无法准备媒体下载连接，请检查桌面代理。");
        let (message, expired) = describe(&limited);
        assert!(message.contains("121 秒"));
        assert!(!message.contains("代理"));
        assert!(!expired);
    }

    #[test]
    fn auth_errors_mark_session_expired() {
        let (message, expired) = describe(&rpc(401, "SESSION_REVOKED", None));
        assert_eq!(message, "Telegram 登录已失效，请重新登录。");
        assert!(expired);
        let (message, expired) = describe(&Error::new(ExpiredSession));
        assert_eq!(message, "登录已失效，请重新登录。");
        assert!(expired);
    }

    #[test]
    fn unknown_rpc_keeps_safe_diagnostic_and_does_not_blame_proxy() {
        let (message, _) = describe(&rpc(400, "SOMETHING_NEW", None));
        assert!(message.contains("SOMETHING_NEW"));
        assert!(message.contains("400"));
        assert!(!message.contains("代理"));
        let (message, _) = describe(&rpc(400, "bad name with spaces", None));
        assert!(message.contains("UNKNOWN"));
        assert!(!message.contains("bad name"));
    }

    #[test]
    fn transport_and_io_failures_are_distinct() {
        let (message, _) = describe(&Error::new(InvocationError::Dropped("cancelled")));
        assert_eq!(message, "Telegram 请求被中断，请重试。");
        let io_error = Error::new(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        assert!(describe(&io_error).0.contains("无法连接 Telegram"));
        let permission = Error::new(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        assert!(describe(&permission).0.contains("权限"));
    }

    #[test]
    fn existing_chinese_messages_are_preserved() {
        let error = anyhow::anyhow!("无法写入推流缓存，请检查下载目录空间和权限。");
        assert_eq!(
            describe(&error).0,
            "无法写入推流缓存，请检查下载目录空间和权限。"
        );
    }
}
