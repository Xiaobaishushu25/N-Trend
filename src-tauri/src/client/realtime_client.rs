use futures_util::{SinkExt, StreamExt};
use n_protocol::dto::*;
use n_protocol::trader_stream::{TraderDelta, TraderSnapshotCache};
use n_protocol::ws::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Notify, RwLock};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use super::credential_store::CredentialStore;
use super::kline_cache::KlineMemoryCache;

fn decode_gzip_message(bytes: &[u8]) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Read};
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut output = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(LIMIT + 1)
        .read_to_end(&mut output)?;
    if output.len() as u64 > LIMIT {
        return Err(Error::new(ErrorKind::InvalidData, "实时消息超过16MiB"));
    }
    String::from_utf8(output).map_err(|error| Error::new(ErrorKind::InvalidData, error))
}

// Dots are valid on the wire but rejected by Tauri event names.
fn instance_event(topic: &str, payload: &serde_json::Value) -> Option<&'static str> {
    payload["instance_id"].as_str()?;
    match topic {
        "trader.instance.delta" => {
            TraderDelta::deserialize(&payload["delta"]).ok()?;
            Some("trader-instance-delta")
        }
        "trader.instance.heartbeat" => {
            payload["heartbeat"]["stream_id"].as_str()?;
            payload["heartbeat"]["revision"].as_u64()?;
            Some("trader-instance-heartbeat")
        }
        _ => None,
    }
}

#[cfg(test)]
mod compression_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn scoped_events_use_native_names_and_reject_invalid_frames() {
        let payload = serde_json::json!({
            "instance_id": "paper",
            "heartbeat": {"stream_id": "s", "revision": 1},
            "delta": {"stream_id": "s", "base_revision": 1, "revision": 2, "changes": {}}
        });
        for (topic, native) in [
            ("trader.instance.delta", "trader-instance-delta"),
            ("trader.instance.heartbeat", "trader-instance-heartbeat"),
        ] {
            assert_eq!(instance_event(topic, &payload), Some(native));
            assert_eq!(
                instance_event(topic, &serde_json::json!({"instance_id":"paper"})),
                None
            );
        }
    }

    #[test]
    fn subscriptions_are_the_union_of_visible_windows_and_restore_on_reconnect() {
        let mut scopes = WindowScopes::default();
        scopes.replace("overview".into(), vec![], vec!["a".into(), "b".into()]);
        scopes.replace("popout".into(), vec!["a".into()], vec![]);
        scopes.replace("extra".into(), vec!["a".into()], vec![]);
        let detail = WsClientMessage::TraderSubscribe {
            instances: vec!["a".into()],
            overview: vec!["b".into()],
        };
        assert_eq!(scopes.message(), detail);
        scopes.replace("popout".into(), vec![], vec![]);
        assert_eq!(scopes.clone().message(), detail);
        scopes.replace("extra".into(), vec![], vec![]);
        assert_eq!(
            scopes.message(),
            WsClientMessage::TraderSubscribe {
                instances: vec![],
                overview: vec!["a".into(), "b".into()]
            }
        );
        scopes.replace("overview".into(), vec![], vec![]);
        assert_eq!(
            scopes.message(),
            WsClientMessage::TraderSubscribe {
                instances: vec![],
                overview: vec![]
            }
        );
    }

    fn encode(text: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(text).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn compressed_snapshot_retains_exact_json_and_rejects_corrupt_or_oversized_frames() {
        let text =
            serde_json::json!({"conditions":vec!["完整交易信息";1000],"revision":42}).to_string();
        assert_eq!(decode_gzip_message(&encode(text.as_bytes())).unwrap(), text);
        assert!(decode_gzip_message(b"invalid gzip").is_err());
        assert!(decode_gzip_message(&encode(&vec![b'a'; 16 * 1024 * 1024 + 1])).is_err());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    Connected,
    Reconnecting,
    Unauthorized,
    VersionMismatch,
    Disconnected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionStateDto {
    pub status: ConnectionStatus,
    pub server_url: String,
    pub quote_delay_ms: Option<u64>,
    pub last_event_seq: u64,
}

#[derive(Default, Clone, PartialEq, Eq)]
struct WindowScopes(BTreeMap<String, (Vec<String>, Vec<String>)>);

impl WindowScopes {
    fn replace(&mut self, label: String, instances: Vec<String>, overview: Vec<String>) -> bool {
        if instances.is_empty() && overview.is_empty() {
            return self.0.remove(&label).is_some();
        }
        let next = (instances, overview);
        if self.0.get(&label) == Some(&next) {
            return false;
        }
        self.0.insert(label, next);
        true
    }

    fn message(&self) -> WsClientMessage {
        let mut instances = BTreeSet::new();
        let mut overview = BTreeSet::new();
        for (detail, summary) in self.0.values() {
            instances.extend(detail.iter().cloned());
            overview.extend(summary.iter().cloned());
        }
        overview.retain(|id| !instances.contains(id));
        WsClientMessage::TraderSubscribe {
            instances: instances.into_iter().collect(),
            overview: overview.into_iter().collect(),
        }
    }
}

pub struct RealtimeClient {
    app: AppHandle,
    credentials: Arc<CredentialStore>,
    kline_cache: Arc<KlineMemoryCache>,
    subscribed_symbols: Arc<RwLock<HashSet<String>>>,
    subscribed_timeframes: Arc<RwLock<HashSet<String>>>,
    tx_sub: Arc<RwLock<Option<mpsc::UnboundedSender<WsClientMessage>>>>,
    last_event_seq: Arc<AtomicU64>,
    status: Arc<RwLock<ConnectionStatus>>,
    quote_delay_ms: Arc<AtomicU64>,
    reconnect: Notify,
    trader_cache: RwLock<TraderSnapshotCache>,
    trader_scopes: tokio::sync::watch::Sender<WindowScopes>,
}

impl RealtimeClient {
    pub fn new(
        app: AppHandle,
        credentials: Arc<CredentialStore>,
        kline_cache: Arc<KlineMemoryCache>,
    ) -> Arc<Self> {
        let client = Arc::new(Self {
            app,
            credentials,
            kline_cache,
            subscribed_symbols: Arc::new(RwLock::new(HashSet::new())),
            subscribed_timeframes: Arc::new(RwLock::new(HashSet::new())),
            tx_sub: Arc::new(RwLock::new(None)),
            last_event_seq: Arc::new(AtomicU64::new(0)),
            status: Arc::new(RwLock::new(ConnectionStatus::Disconnected)),
            quote_delay_ms: Arc::new(AtomicU64::new(0)),
            reconnect: Notify::new(),
            trader_cache: RwLock::new(TraderSnapshotCache::default()),
            trader_scopes: tokio::sync::watch::channel(WindowScopes::default()).0,
        });

        // Spawn background connection worker
        let worker_client = client.clone();
        tauri::async_runtime::spawn(async move {
            worker_client.run_loop().await;
        });
        let local_client = client.clone();
        tauri::async_runtime::spawn(async move {
            local_client.run_local_trader_stream().await;
        });

        client
    }

    async fn run_local_trader_stream(&self) {
        let Ok(client) = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .build()
        else {
            return;
        };
        loop {
            if *self.status.read().await == ConnectionStatus::Connected {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            let result: anyhow::Result<()> = async {
                let mut response = client
                    .get("http://127.0.0.1:8766/events")
                    .send()
                    .await?
                    .error_for_status()?;
                let mut buffer = Vec::new();
                loop {
                    let chunk =
                        tokio::time::timeout(Duration::from_secs(40), response.chunk()).await??;
                    let Some(chunk) = chunk else {
                        anyhow::bail!("本地交易推送连接关闭")
                    };
                    buffer.extend_from_slice(&chunk);
                    while let Some(end) = buffer.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = buffer.drain(..=end).collect();
                        if let Some(data) = line.strip_prefix(b"data: ") {
                            let mut snapshot: serde_json::Value = serde_json::from_slice(data)?;
                            if *self.status.read().await == ConnectionStatus::Connected {
                                return Ok(());
                            }
                            crate::commands::prepare_local_trader_snapshot(&mut snapshot);
                            let _ = self.app.emit("trader-updated", snapshot);
                        }
                    }
                    if buffer.len() > 4 * 1024 * 1024 {
                        anyhow::bail!("本地交易推送帧过大");
                    }
                }
            }
            .await;
            if result.is_err() {
                if *self.status.read().await != ConnectionStatus::Connected {
                    let _ = self.app.emit("trader-stream-disconnected", ());
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    pub async fn get_state(&self) -> ConnectionStateDto {
        ConnectionStateDto {
            status: self.status.read().await.clone(),
            server_url: self.credentials.get_server_url(),
            quote_delay_ms: {
                let delay = self.quote_delay_ms.load(Ordering::Relaxed);
                if delay > 0 {
                    Some(delay)
                } else {
                    None
                }
            },
            last_event_seq: self.last_event_seq.load(Ordering::Relaxed),
        }
    }

    pub fn trader_scope(&self, label: String, instances: Vec<String>, overview: Vec<String>) {
        self.trader_scopes
            .send_if_modified(|scopes| scopes.replace(label, instances, overview));
    }

    fn recover_trader(&self) {
        let _ = self.app.emit("trader-resync-needed", ());
    }

    pub fn reconnect(&self) {
        self.reconnect.notify_one();
    }

    pub async fn subscribe(&self, symbols: Vec<String>, timeframes: Vec<String>) {
        {
            let mut sym_lock = self.subscribed_symbols.write().await;
            for s in &symbols {
                sym_lock.insert(s.clone());
            }
            let mut tf_lock = self.subscribed_timeframes.write().await;
            for tf in &timeframes {
                tf_lock.insert(tf.clone());
            }
        }

        let msg = WsClientMessage::Subscribe {
            symbols,
            timeframes,
        };
        if let Some(tx) = self.tx_sub.read().await.as_ref() {
            let _ = tx.send(msg);
        }
    }

    pub async fn unsubscribe(&self, symbols: Vec<String>, timeframes: Vec<String>) {
        {
            let mut sym_lock = self.subscribed_symbols.write().await;
            for s in &symbols {
                sym_lock.remove(s);
            }
            let mut tf_lock = self.subscribed_timeframes.write().await;
            for tf in &timeframes {
                tf_lock.remove(tf);
            }
        }

        let msg = WsClientMessage::Unsubscribe {
            symbols,
            timeframes,
        };
        if let Some(tx) = self.tx_sub.read().await.as_ref() {
            let _ = tx.send(msg);
        }
    }

    async fn set_status(&self, new_status: ConnectionStatus) {
        let mut lock = self.status.write().await;
        if *lock != new_status {
            *lock = new_status.clone();
            if new_status != ConnectionStatus::Connected {
                self.quote_delay_ms.store(0, Ordering::Relaxed);
                let _ = self.app.emit("server-delay", Option::<u64>::None);
            }
            let _ = self.app.emit("connection-status-changed", &new_status);
        }
    }

    async fn run_loop(&self) {
        let backoffs = [1, 2, 4, 8, 16, 30, 60];
        let mut backoff_idx = 0;

        loop {
            let reconnect = self.reconnect.notified();
            tokio::pin!(reconnect);
            let server_url = self.credentials.get_server_url();
            let server_url = server_url.trim().trim_end_matches('/');
            let token = self.credentials.get_token();

            let ws_url = if server_url.starts_with("https://") {
                format!(
                    "wss://{}/api/{}/ws",
                    &server_url[8..],
                    n_protocol::API_VERSION
                )
            } else if server_url.starts_with("http://") {
                format!(
                    "ws://{}/api/{}/ws",
                    &server_url[7..],
                    n_protocol::API_VERSION
                )
            } else {
                format!("ws://{}/api/{}/ws", server_url, n_protocol::API_VERSION)
            };

            tracing::info!("🔌 正在尝试连接实时服务: {ws_url}");
            self.set_status(ConnectionStatus::Reconnecting).await;

            let mut req = match ws_url.into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("WebSocket URL 格式错误: {e}");
                    tokio::select! {
                        _ = &mut reconnect => { backoff_idx = 0; }
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                    continue;
                }
            };

            if !token.is_empty() {
                if let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}")) {
                    req.headers_mut().insert("Authorization", val);
                }
            }

            req.headers_mut()
                .insert("X-Ntrend-Trader-Scoped", HeaderValue::from_static("1"));
            let mut reconnect_requested = false;
            req.headers_mut().insert(
                n_protocol::version::RELEASE_HEADER,
                HeaderValue::from_static(n_protocol::CURRENT_SERVER_VERSION),
            );
            req.headers_mut().insert(
                n_protocol::version::API_HEADER,
                HeaderValue::from_static(n_protocol::API_VERSION),
            );
            req.headers_mut()
                .insert("X-Ntrend-Trader-Delta", HeaderValue::from_static("1"));
            req.headers_mut().insert(
                "X-Ntrend-Trader-Conditions-Patch",
                HeaderValue::from_static("1"),
            );
            req.headers_mut()
                .insert("X-Ntrend-Ws-Gzip", HeaderValue::from_static("1"));
            req.headers_mut().insert(
                "X-Ntrend-Trader-Compact-Diagnostics",
                HeaderValue::from_static("1"),
            );
            let connection = tokio::select! {
                _ = &mut reconnect => { backoff_idx = 0; continue; }
                result = tokio::time::timeout(Duration::from_secs(8), connect_async(req)) => result,
            };
            match connection {
                Ok(Ok((_ws_stream, resp)))
                    if n_protocol::version::require_current_peer(
                        "服务端",
                        resp.headers()
                            .get(n_protocol::version::RELEASE_HEADER)
                            .and_then(|v| v.to_str().ok()),
                        resp.headers()
                            .get(n_protocol::version::API_HEADER)
                            .and_then(|v| v.to_str().ok()),
                    )
                    .is_err() =>
                {
                    tracing::error!("实时连接版本不匹配：请将客户端和服务端同时升级到同一最新版本，已拒绝接收旧版数据");
                    self.set_status(ConnectionStatus::VersionMismatch).await;
                }
                Ok(Ok((ws_stream, _resp))) => {
                    self.trader_cache.write().await.reset();
                    tracing::info!("✅ 实时 WebSocket 连接已建立");
                    self.set_status(ConnectionStatus::Connected).await;
                    let mut scopes = self.trader_scopes.subscribe();
                    scopes.mark_changed();
                    backoff_idx = 0;

                    let (mut write, mut read) = ws_stream.split();
                    let (tx, mut rx) = mpsc::unbounded_channel::<WsClientMessage>();
                    *self.tx_sub.write().await = Some(tx);

                    // Resend current subscriptions
                    let current_syms: Vec<String> = self
                        .subscribed_symbols
                        .read()
                        .await
                        .iter()
                        .cloned()
                        .collect();
                    let current_tfs: Vec<String> = self
                        .subscribed_timeframes
                        .read()
                        .await
                        .iter()
                        .cloned()
                        .collect();
                    if !current_syms.is_empty() || !current_tfs.is_empty() {
                        let sub_msg = WsClientMessage::Subscribe {
                            symbols: current_syms,
                            timeframes: current_tfs,
                        };
                        if let Ok(json) = serde_json::to_string(&sub_msg) {
                            let _ = write.send(Message::Text(json)).await;
                        }
                    }

                    let mut ping_interval = tokio::time::interval_at(
                        tokio::time::Instant::now() + Duration::from_millis(300),
                        Duration::from_secs(15),
                    );
                    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    let mut last_received = tokio::time::Instant::now();

                    loop {
                        tokio::select! {
                            _ = &mut reconnect => { reconnect_requested = true; break; }
                            Ok(()) = scopes.changed() => {
                                let sub = scopes.borrow_and_update().message();
                                if let Ok(text) = serde_json::to_string(&sub) {
                                    if write.send(Message::Text(text)).await.is_err() { break; }
                                }
                            }
                            _ = ping_interval.tick() => {
                                if last_received.elapsed() > Duration::from_secs(75) {
                                    tracing::warn!("WebSocket 心跳超时，重新连接");
                                    break;
                                }
                                let ping_msg = WsClientMessage::Ping {
                                    client_time: chrono::Utc::now().timestamp_millis(),
                                };
                                if let Ok(json) = serde_json::to_string(&ping_msg) {
                                    if write.send(Message::Text(json)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Some(client_msg) = rx.recv() => {
                                if let Ok(json) = serde_json::to_string(&client_msg) {
                                    if write.send(Message::Text(json)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            msg_opt = read.next() => {
                                last_received = tokio::time::Instant::now();
                                match msg_opt {
                                    Some(Ok(Message::Text(text))) => {
                                        self.handle_incoming_text(&text).await;
                                    }
                                    Some(Ok(Message::Binary(bytes))) => {
                                        match decode_gzip_message(&bytes) {
                                            Ok(text) => self.handle_incoming_text(&text).await,
                                            Err(error) => {
                                                tracing::warn!("实时压缩消息无效，保持行情连接并重同步交易: {error}");
                                                self.recover_trader();
                                                let _ = self.app.emit("sequence-gap-detected", self.last_event_seq.load(Ordering::Relaxed));
                                            }
                                        }
                                    }
                                    Some(Ok(Message::Close(_))) | None => {
                                        tracing::warn!("WebSocket 连接由对端关闭");
                                        break;
                                    }
                                    Some(Err(e)) => {
                                        tracing::warn!("WebSocket 传输异常: {e}");
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }

                    *self.tx_sub.write().await = None;
                }
                Ok(Err(e)) => {
                    tracing::warn!("❌ WebSocket 连接失败: {e}");
                    if let tokio_tungstenite::tungstenite::Error::Http(response) = &e {
                        if let Err(error) = n_protocol::version::require_current_peer(
                            "服务端",
                            response
                                .headers()
                                .get(n_protocol::version::RELEASE_HEADER)
                                .and_then(|v| v.to_str().ok()),
                            response
                                .headers()
                                .get(n_protocol::version::API_HEADER)
                                .and_then(|v| v.to_str().ok()),
                        ) {
                            tracing::error!("{error}");
                            self.set_status(ConnectionStatus::VersionMismatch).await;
                        } else {
                            match response.status().as_u16() {
                                401 | 403 => self.set_status(ConnectionStatus::Unauthorized).await,
                                426 => self.set_status(ConnectionStatus::VersionMismatch).await,
                                _ => {}
                            }
                        }
                    }
                }
                Err(_) => {
                    tracing::warn!("WebSocket 连接/握手超过 8 秒，准备重试");
                }
            }

            let status = self.status.read().await.clone();
            if status == ConnectionStatus::VersionMismatch {
                // A release mismatch cannot be repaired by network retries.
                // Wait for explicit reconnection after upgrading/reconfiguring.
                reconnect.await;
                backoff_idx = 0;
                continue;
            }
            if !matches!(
                status,
                ConnectionStatus::Unauthorized | ConnectionStatus::VersionMismatch
            ) {
                self.set_status(ConnectionStatus::Reconnecting).await;
            }
            if reconnect_requested {
                backoff_idx = 0;
                continue;
            }
            let wait_secs = backoffs[backoff_idx];
            if backoff_idx + 1 < backoffs.len() {
                backoff_idx += 1;
            }
            tracing::info!("⏱️ 将在 {wait_secs} 秒后重试连接...");
            tokio::select! {
                _ = &mut reconnect => { backoff_idx = 0; }
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
            }
        }
    }

    async fn handle_incoming_text(&self, text: &str) {
        if text.len() > 16 * 1024 * 1024 {
            self.recover_trader();
            return;
        }
        if let Ok(msg) = serde_json::from_str::<WsServerMessage>(text) {
            match msg {
                WsServerMessage::Pong {
                    client_time,
                    server_time,
                } => {
                    let now = chrono::Utc::now().timestamp_millis();
                    let rtt = (now - client_time).max(1) as u64;
                    self.quote_delay_ms.store(rtt, Ordering::Relaxed);
                    let _ = self.app.emit("server-delay", Some(rtt));
                    let _ = self.app.emit("server-pong", server_time);
                }
                WsServerMessage::Subscribed {
                    symbols,
                    timeframes,
                } => {
                    tracing::info!("已订阅品种: {:?}, 周期: {:?}", symbols, timeframes);
                }
                WsServerMessage::Error { code, message } => {
                    tracing::warn!("收到服务端 WebSocket 错误 [{code}]: {message}");
                    if code == "UNAUTHORIZED" {
                        self.set_status(ConnectionStatus::Unauthorized).await;
                    }
                }
                WsServerMessage::Event {
                    event_seq,
                    topic,
                    payload,
                } => {
                    if topic == "trader.subscribed" || topic == "trader.resync" {
                        self.recover_trader();
                        return;
                    }
                    let prev_seq = self.last_event_seq.swap(event_seq, Ordering::Relaxed);
                    // 服务端先分配全局序号，再按订阅过滤 K 线事件。
                    // 已订阅客户端看到的跳号是正常现象，不能当作丢包。
                    let filtered = !self.subscribed_symbols.read().await.is_empty()
                        || !self.subscribed_timeframes.read().await.is_empty();
                    if !filtered && prev_seq > 0 && event_seq > prev_seq + 1 {
                        tracing::warn!(
                            "⚠️ WebSocket 跳号检测: 预期序号 {}, 收到序号 {}",
                            prev_seq + 1,
                            event_seq
                        );
                        let _ = self.app.emit("sequence-gap-detected", event_seq);
                    }

                    // Forward based on topic
                    match topic.as_str() {
                        "trader.updated" => {
                            if let Some(snapshot) = self.trader_cache.write().await.replace(payload)
                            {
                                let _ = self.app.emit("trader-updated", &snapshot);
                            }
                        }
                        "trader.delta" => {
                            let result = match TraderDelta::deserialize(&payload) {
                                Ok(delta) => self.trader_cache.write().await.apply_delta(delta),
                                Err(_) => Err("invalid trader delta"),
                            };
                            match result {
                                Ok(true) => {
                                    let _ = self.app.emit("trader-delta", &payload);
                                }
                                Ok(false) => {}
                                Err(error) => {
                                    tracing::warn!(error, "交易状态增量不连续，单独重同步交易");
                                    self.recover_trader();
                                }
                            }
                        }
                        "trader.instance.delta" | "trader.instance.heartbeat" => {
                            let Some(event) = instance_event(&topic, &payload) else {
                                self.recover_trader();
                                return;
                            };
                            if let Err(error) = self.app.emit(event, &payload) {
                                tracing::warn!(%error, event, "交易实例事件转发失败");
                                self.recover_trader();
                            }
                        }
                        "trader.heartbeat" => {
                            self.trader_cache.write().await.update_metadata(&payload);
                            let _ = self.app.emit("trader-heartbeat", &payload);
                        }
                        "quote.updated" => {
                            let _ = self.app.emit("quote-updated", &payload);
                        }
                        "kline.partial" => {
                            if let (Some(sym), Some(tf)) = (
                                payload.get("symbol").and_then(|v| v.as_str()),
                                payload.get("timeframe").and_then(|v| v.as_str()),
                            ) {
                                if let Some(bar_val) = payload.get("bar") {
                                    if let Ok(bar) =
                                        serde_json::from_value::<KlineDto>(bar_val.clone())
                                    {
                                        self.kline_cache.update_partial_bar(sym, tf, bar);
                                    }
                                }
                            }
                            let _ = self.app.emit("kline-partial", &payload);
                        }
                        "kline.history" => {
                            let _ = self.app.emit("kline-history", &payload);
                        }
                        "kline.closed" => {
                            if let (Some(sym), Some(tf)) = (
                                payload.get("symbol").and_then(|v| v.as_str()),
                                payload.get("timeframe").and_then(|v| v.as_str()),
                            ) {
                                if let Some(bar_val) = payload.get("bar") {
                                    if let Ok(bar) =
                                        serde_json::from_value::<KlineDto>(bar_val.clone())
                                    {
                                        self.kline_cache.merge_closed_bar(sym, tf, bar);
                                    }
                                }
                            }
                            let _ = self.app.emit("kline-closed", &payload);
                        }
                        "data.updated" => {
                            let _ = self.app.emit("data-updated", &payload);
                        }
                        "scan.completed" => {
                            let _ = self.app.emit("scan-completed", &payload);
                        }
                        "scan.symbol_completed" => {
                            let _ = self.app.emit("scan-symbol-completed", &payload);
                        }
                        "entry.triggered" => {
                            let _ = self.app.emit("entry-trigger", &payload);
                        }
                        "manual_level.triggered" => {
                            let _ = self.app.emit("manual-level-alert", &payload);
                        }
                        "notification.created" => {
                            let _ = self.app.emit("notification-created", &payload);
                        }
                        "state.changed" => {
                            let _ = self.app.emit("state-changed", &payload);
                        }
                        "server.status" => {
                            if let Some(delay) =
                                payload.get("quoteDelayMs").and_then(|v| v.as_u64())
                            {
                                self.quote_delay_ms.store(delay, Ordering::Relaxed);
                                let _ = self.app.emit("server-delay", Some(delay));
                            }
                            let _ = self.app.emit("server-status", &payload);
                        }
                        "preclose.signal" | "preclose-signal" => {
                            let _ = self.app.emit("preclose-signal", &payload);
                        }
                        "preclose.candidate" | "preclose-candidate" => {
                            let _ = self.app.emit("preclose-candidate", &payload);
                        }
                        _ => {
                            let _ = self.app.emit(&topic, &payload);
                        }
                    }
                }
            }
        } else {
            tracing::warn!("实时消息格式错误，保持连接并请求交易同步");
            self.recover_trader();
        }
    }
}
