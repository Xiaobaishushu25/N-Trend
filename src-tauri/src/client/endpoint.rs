//! REST, downloads and WebSocket must use the same transport policy.
use reqwest::Url;

pub(crate) fn validate(value: &str) -> Result<String, String> {
    let value = value.trim();
    let url = Url::parse(value).map_err(|_| "服务器地址无效，请填写完整的 HTTPS 地址")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host().is_none()
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return Err("服务器地址不能包含登录信息、查询参数、片段或特殊分隔符".into());
    }
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if url.scheme() != "https" && !(local && url.scheme() == "http") {
        return Err("已阻止明文远程连接，请使用 HTTPS 或本机 SSH 隧道".into());
    }
    // A literal address avoids resolving 'localhost' outside the loopback interface.
    let mut url = url;
    if url.host_str() == Some("localhost") && url.scheme() == "http" {
        url.set_host(Some("127.0.0.1"))
            .map_err(|_| "无效的本机地址")?;
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub(super) fn websocket(value: &str) -> Result<String, String> {
    let base = validate(value)?;
    Ok(format!(
        "ws{}/api/{}/ws",
        &base["http".len()..],
        n_protocol::API_VERSION
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_plaintext_or_ambiguous_remote_destinations() {
        for input in [
            "http://192.0.2.1:8081",
            "http://localhost.example.com",
            "http://127.0.0.1@bad.example",
            "http://127.0.0.1\\@bad.example",
            "http://[::ffff:192.0.2.1]",
            "http://0.0.0.0",
            "http://example.com",
            "http://10.1.2.3",
            "ws://example.com",
            "example.com",
            "https://user:pass@example.com",
            "https://example.com/?token=secret",
            "https://host/#bad",
        ] {
            assert!(validate(input).is_err(), "{input}");
            assert!(websocket(input).is_err(), "{input}");
        }
    }

    #[test]
    fn loopback_and_secure_paths_share_the_same_origin() {
        for (input, expected) in [
            ("https://EXAMPLE.com/proxy/", "wss://example.com/proxy"),
            ("http://127.0.0.1:18081", "ws://127.0.0.1:18081"),
            ("http://[::1]:8081", "ws://[::1]:8081"),
            ("http://localhost:8081", "ws://127.0.0.1:8081"),
        ] {
            assert_eq!(
                websocket(input).unwrap(),
                format!("{expected}/api/{}/ws", n_protocol::API_VERSION)
            );
        }
    }
}
