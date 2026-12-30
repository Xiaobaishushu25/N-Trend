use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use super::model::*;

#[derive(Clone, Debug)]
pub struct CtpTraderClient {
    base_url: String,
    expected_identity: std::sync::Arc<std::sync::RwLock<Option<(String, String)>>>,
    http: Client,
    contracts: std::sync::Arc<
        std::sync::RwLock<
            std::collections::HashMap<
                String,
                (
                    crate::storage::instrument_specs::Contract,
                    bool,
                    std::time::Instant,
                ),
            >,
        >,
    >,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[tokio::test]
    async fn stream_handles_fragmented_unicode_multiple_frames_and_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).unwrap();
            let body = "data: {\"revision\":1,\"message\":\"持仓\"}\n\ndata: {\"revision\":2}\n\n";
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            // Include UTF-8 splits and several events on one connection.
            for fragment in body.as_bytes().chunks(2) {
                socket.write_all(fragment).unwrap();
            }
        });
        let client = CtpTraderClient::new(format!("http://{address}"));
        let mut stream = client.event_stream().await.unwrap();
        assert_eq!(stream.next_snapshot().await.unwrap()["message"], "持仓");
        assert_eq!(stream.next_snapshot().await.unwrap()["revision"], 2);
        assert!(stream.next_snapshot().await.is_err());
        worker.join().unwrap();
    }

    #[test]
    fn test_ctp_market_event_deserialization_and_quote_conversion() {
        let json_data = r#"{
            "type": "tick",
            "seq_id": 42,
            "stream_id": "stream_1",
            "instrument_id": "rb2501",
            "exchange_id": "SHFE",
            "last_price": 3500.0,
            "volume": 1000,
            "turnover": 35000000.0,
            "open_interest": 5000.0,
            "bid_price1": 3499.0,
            "bid_volume1": 10,
            "ask_price1": 3501.0,
            "ask_volume1": 20,
            "upper_limit_price": 3800.0,
            "lower_limit_price": 3200.0,
            "price_tick": 1.0,
            "action_day": "20261113",
            "trading_day": "20261113",
            "update_time": "14:30:00",
            "update_millisec": 500,
            "datetime": "2026-11-13T14:30:00.500+08:00",
            "timestamp": 1763015400.5,
            "recv_time": 1763015400.501
        }"#;

        let event: CtpMarketEvent = serde_json::from_str(json_data).unwrap();
        assert_eq!(event.seq_id(), 42);
        assert_eq!(event.stream_id(), "stream_1");

        let quote = event.to_execution_quote().unwrap();
        assert_eq!(quote.instrument_id, "rb2501");
        assert_eq!(quote.exchange_id, "SHFE");
        assert_eq!(quote.underlying_symbol, "rb2501");
        assert_eq!(quote.last, 3500.0);
        assert_eq!(quote.bid, 3499.0);
        assert_eq!(quote.ask, 3501.0);
        assert_eq!(quote.tick, 1.0);
        assert_eq!(quote.lower, 3200.0);
        assert_eq!(quote.upper, 3800.0);
        assert_eq!(quote.timestamp, 1763015400);

        // Valid within 15s age
        assert!(quote.valid_at(1763015405));
        // Stale after 16s age
        assert!(!quote.valid_at(1763015420));

        // Zero price_tick falls back cleanly via precision::effective_tick
        let mut zero_tick_ev = event.clone();
        if let CtpMarketEvent::Tick {
            ref mut price_tick,
            ref mut instrument_id,
            ..
        } = zero_tick_ev
        {
            *instrument_id = "bu2701".into();
            *price_tick = 0.0;
        }
        assert_eq!(zero_tick_ev.to_execution_quote().unwrap().tick, 1.0);
    }

    #[tokio::test]
    async fn test_ctp_market_stream_buffered_parsing_skips_keepalives() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            let payload = concat!(
                ": keepalive\n\n",
                "data: {\"type\":\"md_status\",\"seq_id\":1,\"stream_id\":\"s1\",\"status\":\"logged_in\"}\n\n",
                "data: {\"type\":\"gap\",\"stream_id\":\"s1\",\"reason\":\"ring_buffer_overflow\",\"oldest_seq\":5}\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            );
            std::io::Write::write_all(&mut stream, resp.as_bytes()).unwrap();
        });

        let client = CtpTraderClient::new(format!("http://{addr}"));
        let mut sse = client.market_event_stream("", None).await.unwrap();
        let first = sse.next_event().await.unwrap();
        assert!(
            matches!(first, CtpMarketEvent::Status { ref status, .. } if status == "logged_in")
        );
        let second = sse.next_event().await.unwrap();
        assert!(
            matches!(second, CtpMarketEvent::Gap { ref reason, .. } if reason == "ring_buffer_overflow")
        );
        server.join().unwrap();
    }

    /// 旧桥（无 capability / instruments）必须仍能解析，并降级为 legacy。
    #[test]
    fn legacy_health_without_telemetry_stays_compatible() {
        let json = r#"{
            "connected": true, "logged_in": true, "stream_id": "s1",
            "latest_seq_id": 42, "buffer_size": 3, "subscribed_count": 2,
            "subscribed": ["rb2701", "MA701"], "last_tick_time": 1763015400.5
        }"#;
        let health: CtpMarketHealth = serde_json::from_str(json).unwrap();
        assert_eq!(health.capability, Capability::Legacy);
        assert!(health.instruments.is_empty());
        assert!(!health.has_telemetry());
    }

    #[test]
    fn full_health_carries_per_instrument_telemetry() {
        let json = r#"{
            "connected": true, "logged_in": true, "stream_id": "s1",
            "latest_seq_id": 12345, "buffer_size": 3, "subscribed_count": 2,
            "subscribed": ["rb2701", "MA701"], "last_tick_time": 1796220799.1,
            "capability": "full",
            "instruments": [
                {"id": "rb2701", "exchange": "SHFE", "subscribed_at": 1796220700.1,
                 "last_recv_at": 1796220799.1, "last_exchange_ts": 1796220795.3,
                 "last_volume": 80101.0, "last_price": 3079.0, "seq": 12340, "count": 218},
                {"id": "MA701", "exchange": "CZCE", "subscribed_at": 1796220700.1,
                 "last_recv_at": 1796220700.2, "last_exchange_ts": 1796219700.0,
                 "last_volume": 0.0, "last_price": 2100.0, "seq": 12341, "count": 1}
            ]
        }"#;
        let health: CtpMarketHealth = serde_json::from_str(json).unwrap();
        assert_eq!(health.capability, Capability::Full);
        assert!(health.has_telemetry());
        let rb = health.instrument("RB2701").unwrap();
        assert_eq!(rb.exchange, "SHFE");
        assert_eq!(rb.count, 218);
        assert!(rb.touched_since_subscribe());

        // 陈旧缓存：订阅后只推过 1 条，交易所时间停在订阅前。
        let stale = health.instrument("MA701").unwrap();
        assert!(stale.last_recv_at > stale.subscribed_at);
        assert!(stale.last_exchange_ts < stale.subscribed_at);

        // 未知能力值不能被当成 full。
        let unknown: CtpMarketHealth =
            serde_json::from_str(&json.replace("\"full\"", "\"turbo\"")).unwrap();
        assert_eq!(unknown.capability, Capability::Legacy);
    }

    #[test]
    fn advanced_since_requires_sequence_and_exchange_time_progress() {
        let base = InstrumentHealth {
            id: "RB2701".into(),
            subscribed_at: 100.0,
            last_recv_at: 100.5,
            last_exchange_ts: 99.0,
            last_volume: 10.0,
            last_price: 3000.0,
            seq: 10,
            count: 1,
            ..InstrumentHealth::default()
        };
        // 只有本地接收时间前进：陈旧快照重推，不算有效新行情。
        let only_recv = InstrumentHealth {
            last_recv_at: 130.0,
            ..base.clone()
        };
        assert!(!only_recv.advanced_since(&base));
        // 交易所时间前进了才算。
        let fresh = InstrumentHealth {
            count: 2,
            seq: 11,
            last_recv_at: 131.0,
            last_exchange_ts: 130.0,
            last_volume: 12.0,
            ..base.clone()
        };
        assert!(fresh.advanced_since(&base));
    }
}

fn trim_ascii_bytes(slice: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < slice.len() && slice[start].is_ascii_whitespace() {
        start += 1;
    }
    let mut end = slice.len();
    while end > start && slice[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &slice[start..end]
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CtpMarketEvent {
    #[serde(rename = "tick")]
    Tick {
        seq_id: u64,
        stream_id: String,
        instrument_id: String,
        exchange_id: String,
        last_price: f64,
        volume: u64,
        turnover: f64,
        open_interest: f64,
        bid_price1: f64,
        bid_volume1: u64,
        ask_price1: f64,
        ask_volume1: u64,
        upper_limit_price: f64,
        lower_limit_price: f64,
        price_tick: f64,
        action_day: String,
        trading_day: String,
        update_time: String,
        update_millisec: u32,
        datetime: String,
        timestamp: f64,
        recv_time: f64,
    },
    #[serde(rename = "md_status")]
    Status {
        seq_id: u64,
        stream_id: String,
        status: String,
        #[serde(default)]
        reason: Option<i32>,
        #[serde(default)]
        error_id: Option<i32>,
        #[serde(default)]
        error_msg: Option<String>,
        #[serde(default)]
        trading_day: Option<String>,
        #[serde(default)]
        timestamp: Option<f64>,
    },
    #[serde(rename = "gap")]
    Gap {
        stream_id: String,
        reason: String,
        #[serde(default)]
        oldest_seq: Option<u64>,
    },
}

impl CtpMarketEvent {
    pub fn seq_id(&self) -> u64 {
        match self {
            Self::Tick { seq_id, .. } => *seq_id,
            Self::Status { seq_id, .. } => *seq_id,
            Self::Gap { .. } => 0,
        }
    }

    pub fn stream_id(&self) -> &str {
        match self {
            Self::Tick { stream_id, .. } => stream_id.as_str(),
            Self::Status { stream_id, .. } => stream_id.as_str(),
            Self::Gap { stream_id, .. } => stream_id.as_str(),
        }
    }

    pub fn to_execution_quote(&self) -> Option<ExecutionQuote> {
        match self {
            Self::Tick {
                instrument_id,
                exchange_id,
                last_price,
                bid_price1,
                ask_price1,
                upper_limit_price,
                lower_limit_price,
                price_tick,
                timestamp,
                ..
            } => Some(ExecutionQuote {
                instrument_id: instrument_id.clone(),
                exchange_id: exchange_id.clone(),
                underlying_symbol: instrument_id.clone(),
                last: *last_price,
                bid: *bid_price1,
                ask: *ask_price1,
                tick: crate::precision::effective_tick(*price_tick, instrument_id, ""),
                lower: *lower_limit_price,
                upper: *upper_limit_price,
                timestamp: *timestamp as i64,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CtpMarketBatch {
    pub stream_id: String,
    pub latest_seq_id: u64,
    pub gap: bool,
    pub events: Vec<CtpMarketEvent>,
}

/// 行情桥接的遥测能力。
///
/// 旧桥只返回全局 `last_tick_time`，无法区分"哪个合约没有行情"；
/// 这样的源可以展示，但**禁止被自动选为新源**（文档 §8.1）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    /// 无逐合约遥测（旧进程）。
    #[default]
    Legacy,
    /// 有逐合约遥测，可参与自动选择。
    Full,
}

impl Capability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Full => "full",
        }
    }
}

impl<'de> Deserialize<'de> for Capability {
    /// 未知取值一律降级为 `Legacy`：新桥加字段不能把旧客户端连带搞崩，
    /// 也不能让一个没被验证过的能力值冒充 `full`。
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = Option::<String>::deserialize(deserializer)?;
        Ok(match raw.as_deref() {
            Some(value) if value.eq_ignore_ascii_case("full") => Self::Full,
            _ => Self::Legacy,
        })
    }
}

/// 桥接侧逐合约遥测（文档 §3.3 / §8.1）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InstrumentHealth {
    /// 合约代码（大写敏感，比较时统一转大写）。
    #[serde(default, alias = "instrument_id")]
    pub id: String,
    #[serde(default)]
    pub exchange: String,
    /// 本地订阅时刻；基线判定的起点。
    #[serde(default)]
    pub subscribed_at: f64,
    /// 本地接收时刻。
    #[serde(default)]
    pub last_recv_at: f64,
    /// 交易所时间戳。
    #[serde(default)]
    pub last_exchange_ts: f64,
    #[serde(default)]
    pub last_volume: f64,
    #[serde(default)]
    pub last_price: f64,
    /// 该合约最后一次出现的全局 seq。
    #[serde(default)]
    pub seq: u64,
    /// 订阅以来累计 tick 数。
    #[serde(default)]
    pub count: u64,
}

impl InstrumentHealth {
    /// 比 `older` 是否是一次"有效新行情"（R1 序号前进 ∧ R2 交易所时间前进）。
    ///
    /// 只比"同一合约的上一份状态"，不与本机时钟对时（文档 §3.4）。
    pub fn advanced_since(&self, older: &InstrumentHealth) -> bool {
        self.count > older.count
            && self.last_exchange_ts > older.last_exchange_ts
            && self.seq >= older.seq
    }

    /// 订阅之后是否有过 tick（用于区分"从未收到"与"最后一次在何时"）。
    pub fn touched_since_subscribe(&self) -> bool {
        self.count > 0 && self.last_recv_at >= self.subscribed_at
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CtpMarketHealth {
    pub connected: bool,
    pub logged_in: bool,
    pub stream_id: String,
    pub latest_seq_id: u64,
    pub buffer_size: usize,
    pub subscribed_count: usize,
    pub subscribed: Vec<String>,
    pub last_tick_time: f64,
    /// 缺省（旧桥）→ `Legacy`：只能展示，不能成为切换目标。
    #[serde(default)]
    pub capability: Capability,
    /// 逐合约遥测；`capability=legacy` 时为空。
    #[serde(default)]
    pub instruments: Vec<InstrumentHealth>,
}

impl CtpMarketHealth {
    pub fn instrument(&self, contract: &str) -> Option<&InstrumentHealth> {
        let wanted = contract.trim().to_ascii_uppercase();
        self.instruments
            .iter()
            .find(|row| row.id.eq_ignore_ascii_case(&wanted))
    }

    /// 是否具备参与自动路由的遥测能力。
    pub fn has_telemetry(&self) -> bool {
        self.capability == Capability::Full
    }
}

pub struct CtpMarketEventStream {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl CtpMarketEventStream {
    pub fn try_next_buffered_event(&mut self) -> Option<Result<CtpMarketEvent>> {
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let trimmed = trim_ascii_bytes(&line);
            if trimmed.is_empty() || trimmed.starts_with(b":") {
                continue;
            }
            if let Some(data) = trimmed.strip_prefix(b"data:") {
                let data = trim_ascii_bytes(data);
                return Some(serde_json::from_slice(data).context("CTP 行情事件格式错误"));
            }
        }
        None
    }

    pub async fn next_event(&mut self) -> Result<CtpMarketEvent> {
        loop {
            if let Some(event) = self.try_next_buffered_event() {
                return event;
            }
            let chunk =
                tokio::time::timeout(Duration::from_secs(30), self.response.chunk()).await??;
            let Some(chunk) = chunk else {
                anyhow::bail!("CTP 行情推送连接已关闭")
            };
            self.buffer.extend_from_slice(&chunk);
            if self.buffer.len() > 4 * 1024 * 1024 {
                anyhow::bail!("CTP 行情推送帧过大");
            }
        }
    }
}

pub struct TraderSnapshotStream {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl TraderSnapshotStream {
    pub async fn next_snapshot(&mut self) -> Result<serde_json::Value> {
        loop {
            if let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                if let Some(data) = line.strip_prefix(b"data: ") {
                    return serde_json::from_slice(data).context("CTP 快照格式错误");
                }
                continue;
            }
            let chunk =
                tokio::time::timeout(Duration::from_secs(40), self.response.chunk()).await??;
            let Some(chunk) = chunk else {
                anyhow::bail!("CTP 快照推送连接关闭")
            };
            self.buffer.extend_from_slice(&chunk);
            if self.buffer.len() > 4 * 1024 * 1024 {
                anyhow::bail!("CTP 推送帧过大");
            }
        }
    }
}

impl CtpTraderClient {
    pub fn new(base_url: String) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            base_url,
            http,
            contracts: Default::default(),
            expected_identity: std::sync::Arc::new(std::sync::RwLock::new(None)),
        }
    }

    pub fn expect_identity(&self, broker: &str, user: &str) {
        let mut current = self.expected_identity.write().unwrap();
        let new = Some((broker.into(), user.into()));
        if *current != new {
            self.contracts.write().unwrap().clear();
            *current = new;
        }
    }
    fn mutation(&self, path: &str) -> reqwest::RequestBuilder {
        let mut request = self.http.post(format!("{}{}", self.base_url, path));
        if let Some((broker, user)) = &*self.expected_identity.read().unwrap() {
            request = request
                .header("X-Ntrend-Broker", broker)
                .header("X-Ntrend-User", user);
        }
        request
    }
    pub fn for_port(port: u16) -> Self {
        Self::new(format!("http://127.0.0.1:{port}"))
    }

    /// A separate client has no total-body timeout for the persistent SSE stream.
    /// The consumer applies an idle timeout to each received chunk instead.
    pub async fn event_stream(&self) -> Result<TraderSnapshotStream> {
        let response = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()?
            .get(format!("{}/events", self.base_url))
            .send()
            .await?
            .error_for_status()
            .context("CTP 快照推送连接失败")?;
        Ok(TraderSnapshotStream {
            response,
            buffer: Vec::new(),
        })
    }

    pub async fn snapshot(&self) -> Result<serde_json::Value> {
        Ok(self
            .http
            .get(format!("{}/snapshot", self.base_url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn health(&self) -> Result<TraderHealth> {
        let url = format!("{}/health", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 健康检查失败: {}", url))?;
        let res = resp.json::<TraderHealth>().await?;
        Ok(res)
    }

    pub async fn account(&self) -> Result<TraderAccount> {
        let url = format!("{}/account", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 账户资金失败: {}", url))?;
        let res = resp.json::<TraderAccount>().await?;
        Ok(res)
    }

    pub async fn settlement(&self, trading_day: &str) -> Result<super::execution::SettlementReply> {
        anyhow::ensure!(
            self.expected_identity
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|(broker, user)| !broker.is_empty() && !user.is_empty()),
            "结算查询缺少柜台账户身份"
        );
        Ok(self
            .mutation("/settlement/query")
            .timeout(Duration::from_secs(30))
            .json(&serde_json::json!({"trading_day": trading_day}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn positions(&self) -> Result<Vec<TraderPosition>> {
        let url = format!("{}/positions", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 持仓列表失败: {}", url))?;
        let res = resp.json::<Vec<TraderPosition>>().await?;
        Ok(res)
    }

    pub async fn orders(&self) -> Result<Vec<TraderOrderRecord>> {
        let url = format!("{}/orders", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 订单列表失败: {}", url))?;
        let res = resp.json::<Vec<TraderOrderRecord>>().await?;
        Ok(res)
    }

    pub async fn trades(&self) -> Result<Vec<TraderTradeRecord>> {
        let url = format!("{}/trades", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 成交列表失败: {}", url))?;
        let res = resp.json::<Vec<TraderTradeRecord>>().await?;
        Ok(res)
    }

    pub async fn updates(&self, since_id: u64) -> Result<UpdatesResponse> {
        let url = format!("{}/updates?since={}", self.base_url, since_id);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 事件更新失败: {}", url))?;
        let res = resp.json::<UpdatesResponse>().await?;
        Ok(res)
    }

    pub async fn query_specs(
        &self,
        ids: &[String],
        refresh: bool,
    ) -> Result<crate::storage::instrument_specs::Report> {
        Ok(self
            .mutation("/instrument/specs")
            .json(&serde_json::json!({"instruments":ids,"refresh":refresh}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    pub fn apply_specs(
        &self,
        report: &crate::storage::instrument_specs::Report,
        specs: &[crate::storage::instrument_specs::Spec],
    ) {
        use crate::storage::instrument_specs::trading_day;
        let day = trading_day();
        let mut cache = self.contracts.write().unwrap();
        cache.clear();
        if report.day != day {
            return;
        }
        for r in &report.rows {
            if !r.valid()
                || r.trading_day != day
                || !(0..=3900).contains(&(chrono::Utc::now().timestamp() - r.updated_at as i64))
            {
                continue;
            }
            let id = r.instrument_id.to_ascii_uppercase();
            let main = specs
                .iter()
                .find(|x| x.symbol.eq_ignore_ascii_case(&format!("{}0", r.product)));
            let allowed = main.is_some_and(|x| {
                x.instrument == r.key()
                    && x.status != "conflict"
                    && x.tick == r.price_tick
                    && x.multiple == Some(r.volume_multiple)
                    && x.sources.iter().any(|o| {
                        o["source"] == "tq"
                            && o["day"] == day
                            && o["multiple"] == r.volume_multiple
                            && chrono::Utc::now().timestamp() - o["at"].as_i64().unwrap_or(0) < 5400
                    })
            });
            cache.insert(id, (r.clone(), allowed, std::time::Instant::now()));
        }
    }
    pub(super) fn contract_multiple(&self, id: &str) -> Option<f64> {
        self.contracts
            .read()
            .unwrap()
            .get(&id.to_ascii_uppercase())
            .map(|(r, _, _)| r.volume_multiple as f64)
    }
    pub(crate) fn verified_spec(
        &self,
        id: &str,
        exchange: &str,
        tick: f64,
    ) -> Option<crate::storage::instrument_specs::Contract> {
        self.expected_identity.read().unwrap().as_ref()?;
        let cache = self.contracts.read().unwrap();
        let (r, ok, at) = cache.get(&id.to_ascii_uppercase())?;
        (*ok && r.is_trading
            && r.exchange_id.eq_ignore_ascii_case(exchange)
            && r.price_tick == tick
            && at.elapsed().as_secs() < 90
            && r.trading_day == crate::storage::instrument_specs::trading_day())
            .then(|| r.clone())
    }
    pub async fn insert_order(&self, req: &OrderInsertRequest) -> Result<OrderInsertResponse> {
        let url = format!("{}/order/insert", self.base_url);
        let resp = self
            .mutation("/order/insert")
            .json(req)
            .send()
            .await
            .with_context(|| format!("发送 CTP 报单请求失败: {}", url))?;
        let res = resp.json::<OrderInsertResponse>().await?;
        Ok(res)
    }

    pub async fn submission_journal(
        &self,
        order_refs: &[String],
    ) -> Result<SubmissionJournalResponse> {
        let url = format!("{}/order/submissions/query", self.base_url);
        let response = self
            .mutation("/order/submissions/query")
            .json(&serde_json::json!({ "order_refs": order_refs }))
            .send()
            .await
            .with_context(|| format!("查询 CTP 报单持久化日志失败: {}", url))?
            .error_for_status()?;
        Ok(response.json().await?)
    }

    pub async fn cancel_order(
        &self,
        order_ref: &str,
        instrument_id: &str,
        exchange_id: Option<&str>,
    ) -> Result<OrderCancelResponse> {
        let url = format!("{}/order/cancel", self.base_url);
        let req = OrderCancelRequest {
            order_ref: order_ref.to_string(),
            instrument_id: instrument_id.to_string(),
            exchange_id: exchange_id.map(|s| s.to_string()),
        };
        let resp = self
            .mutation("/order/cancel")
            .json(&req)
            .send()
            .await
            .with_context(|| format!("发送 CTP 撤单请求失败: {}", url))?;
        let res = resp.json::<OrderCancelResponse>().await?;
        Ok(res)
    }

    pub async fn emergency_cancel_all(&self) -> Result<bool> {
        let resp = self.mutation("/emergency/cancel_all").send().await?;
        let val = resp.json::<serde_json::Value>().await?;
        Ok(val
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    pub async fn emergency_close_all(&self) -> Result<bool> {
        let resp = self.mutation("/emergency/close_all").send().await?;
        let val = resp.json::<serde_json::Value>().await?;
        Ok(val
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    pub async fn sync(&self) -> Result<bool> {
        let resp = self.mutation("/sync").send().await?;
        let val = resp.json::<serde_json::Value>().await?;
        Ok(val
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    pub async fn market_event_stream(
        &self,
        stream_id: &str,
        after_id: Option<u64>,
    ) -> Result<CtpMarketEventStream> {
        let mut url = match after_id {
            Some(seq) => format!("{}/market/events?after_id={}", self.base_url, seq),
            None => format!("{}/market/events?tail=1", self.base_url),
        };
        if !stream_id.is_empty() {
            url.push_str(&format!("&stream_id={}", stream_id));
        }
        let response = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()?
            .get(&url)
            .send()
            .await?
            .error_for_status()
            .context("CTP 行情推送连接失败")?;
        Ok(CtpMarketEventStream {
            response,
            buffer: Vec::new(),
        })
    }

    pub async fn fetch_market_ticks(
        &self,
        stream_id: &str,
        after_id: u64,
        limit: usize,
    ) -> Result<CtpMarketBatch> {
        let mut url = format!(
            "{}/market/ticks?after_id={}&limit={}",
            self.base_url, after_id, limit
        );
        if !stream_id.is_empty() {
            url.push_str(&format!("&stream_id={}", stream_id));
        }
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 行情批次失败: {}", url))?
            .error_for_status()?;
        let batch = resp.json::<CtpMarketBatch>().await?;
        Ok(batch)
    }

    pub async fn subscribe_market(&self, symbols: &[String]) -> Result<Vec<String>> {
        #[derive(Serialize)]
        struct SubReq<'a> {
            symbols: &'a [String],
        }
        #[derive(Deserialize)]
        struct SubResp {
            success: bool,
            subscribed: Vec<String>,
        }
        let url = format!("{}/market/subscribe", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(&SubReq { symbols })
            .send()
            .await
            .with_context(|| format!("请求 CTP 订阅行情失败: {}", url))?
            .error_for_status()?;
        let res = resp.json::<SubResp>().await?;
        anyhow::ensure!(res.success, "CTP 行情桥拒绝订阅请求");
        Ok(res.subscribed)
    }

    pub async fn unsubscribe_market(&self, symbols: &[String]) -> Result<Vec<String>> {
        #[derive(Serialize)]
        struct UnsubReq<'a> {
            symbols: &'a [String],
        }
        #[derive(Deserialize)]
        struct UnsubResp {
            success: bool,
            subscribed: Vec<String>,
        }
        let url = format!("{}/market/unsubscribe", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(&UnsubReq { symbols })
            .send()
            .await
            .with_context(|| format!("请求 CTP 退订行情失败: {}", url))?
            .error_for_status()?;
        let res = resp.json::<UnsubResp>().await?;
        anyhow::ensure!(res.success, "CTP 行情桥拒绝退订请求");
        Ok(res.subscribed)
    }

    pub async fn market_health(&self) -> Result<CtpMarketHealth> {
        let url = format!("{}/market/health", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("请求 CTP 行情健康检查失败: {}", url))?
            .error_for_status()?;
        let res = resp.json::<CtpMarketHealth>().await?;
        Ok(res)
    }
}
