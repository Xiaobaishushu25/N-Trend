//! 实例级行情健康观测。
//!
//! 这里只回答一个问题：**这个策略实例现在还能不能拿到实时行情**。
//! 配置里写着 `ctp`、桥接显示"已登录"，都不代表数据在流动；
//! 因此这里同时记录两条链路：
//!
//! 1. 实例消费侧：该实例的行情队列最后一次真正出队的时间（天勤/CTP 通用）。
//! 2. 桥接生产侧：该实例专属 CTP 桥接的 `/market/health`（序列号、订阅数、最近 tick）。
//!
//! 两者结合才能区分"前置没数据"和"实例没订阅/没消费"。

use chrono::Local;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use tokio::sync::RwLock;

/// 交易时段内，最近一笔行情不超过该秒数视为正常。
pub const OK_SECONDS: f64 = 5.0;
/// 超过该秒数仍未收到行情，视为异常。
pub const LAG_SECONDS: f64 = 15.0;
/// 桥接采样超过该秒数未更新，视为观测失效（不代表行情失效）。
const SAMPLE_STALE_SECONDS: f64 = 12.0;

fn now_secs() -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs_f64()
}

/// 交易时段内的采样间隔（秒）。
pub const TRADING_SAMPLE_SECONDS: u64 = 2;
/// 休市时的采样间隔（秒）：界面在休市只显示灰态，没必要保持交易时段的频率。
pub const IDLE_SAMPLE_SECONDS: u64 = 15;

/// 桥接侧一次采样。
#[derive(Clone, Debug)]
pub struct BridgeSample {
    pub port: u16,
    pub stream_id: String,
    pub connected: bool,
    pub logged_in: bool,
    pub last_tick_at: f64,
    pub latest_seq_id: u64,
    pub subscribed_count: usize,
}

/// 由调用方提供的实例静态信息。
#[derive(Clone, Debug)]
pub struct InstanceMeta {
    pub id: String,
    pub quote_source: String,
    pub paused: bool,
    pub contracts: usize,
    pub port: Option<u16>,
}

struct Feed {
    last_quote_at: f64,
    last_instrument: String,
    /// 60 个 1 秒桶，用于"最近一分钟收到多少笔行情"。
    slot_second: [i64; 60],
    slot_count: [u32; 60],
    bridge: Option<Bridge>,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            last_quote_at: 0.0,
            last_instrument: String::new(),
            slot_second: [-1; 60],
            slot_count: [0; 60],
            bridge: None,
        }
    }
}

struct Bridge {
    sample: BridgeSample,
    sampled_at: f64,
    failures: u32,
    seq_history: VecDeque<(f64, u64)>,
}

impl Bridge {
    fn new(sample: BridgeSample, now: f64) -> Self {
        let mut history = VecDeque::new();
        history.push_back((now, sample.latest_seq_id));
        Self {
            sample,
            sampled_at: now,
            failures: 0,
            seq_history: history,
        }
    }

    fn push(&mut self, sample: BridgeSample, now: f64) {
        // 桥接进程重启会换 stream_id 并让序列号归零，历史必须丢弃。
        if sample.stream_id != self.sample.stream_id {
            self.seq_history.clear();
        }
        self.sample = sample;
        self.sampled_at = now;
        self.failures = 0;
        self.seq_history.push_back((now, self.sample.latest_seq_id));
        while self
            .seq_history
            .front()
            .is_some_and(|(at, _)| now - at > 90.0)
        {
            self.seq_history.pop_front();
        }
    }

    /// 最近 10 秒序列号是否在增长（桥接仍在产出事件）。
    fn seq_advancing(&self, now: f64) -> bool {
        let mut min = u64::MAX;
        let mut max = 0u64;
        for (at, seq) in self.seq_history.iter() {
            if now - at <= 10.0 {
                min = min.min(*seq);
                max = max.max(*seq);
            }
        }
        min != u64::MAX && max > min
    }

    /// 最近一分钟桥接产生的事件条数（含状态事件，用于粗略判断活跃度）。
    fn seq_delta_60s(&self, now: f64) -> u64 {
        let mut oldest: Option<u64> = None;
        let mut latest = self.sample.latest_seq_id;
        for (at, seq) in self.seq_history.iter() {
            if now - at <= 60.0 {
                oldest = Some(oldest.map_or(*seq, |v: u64| v.min(*seq)));
                latest = latest.max(*seq);
            }
        }
        oldest.map_or(0, |base| latest.saturating_sub(base))
    }
}

pub struct MarketWatch {
    feeds: RwLock<HashMap<String, Feed>>,
    route: RwLock<Value>,
}

impl Default for MarketWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketWatch {
    pub fn new() -> Self {
        Self {
            feeds: RwLock::new(HashMap::new()),
            route: RwLock::new(Value::Null),
        }
    }

    /// 实例行情队列真正消费到一批行情时调用。
    pub async fn record_quotes(&self, instance_id: &str, instrument: &str, count: usize) {
        if count == 0 {
            return;
        }
        let now = now_secs();
        let secs = now as i64;
        let mut feeds = self.feeds.write().await;
        // 热路径：命中时不做 String 分配（每批行情都会走到这里）。
        if !feeds.contains_key(instance_id) {
            feeds.insert(instance_id.to_string(), Feed::default());
        }
        let Some(feed) = feeds.get_mut(instance_id) else {
            return;
        };
        feed.last_quote_at = now;
        if !instrument.is_empty() {
            feed.last_instrument = instrument.to_string();
        }
        let idx = secs.rem_euclid(60) as usize;
        if feed.slot_second[idx] != secs {
            feed.slot_second[idx] = secs;
            feed.slot_count[idx] = 0;
        }
        feed.slot_count[idx] = feed.slot_count[idx].saturating_add(count as u32);
    }

    /// 桥接采样成功。
    pub async fn update_bridge(&self, instance_id: &str, sample: BridgeSample) {
        let now = now_secs();
        let mut feeds = self.feeds.write().await;
        let feed = feeds.entry(instance_id.to_string()).or_default();
        match feed.bridge.as_mut() {
            Some(bridge) => bridge.push(sample, now),
            None => feed.bridge = Some(Bridge::new(sample, now)),
        }
    }

    /// 桥接采样失败：连续两次失败才判定断开，避免桥接重启瞬间误报。
    pub async fn bridge_unreachable(&self, instance_id: &str, port: u16, reason: &str) {
        let now = now_secs();
        let mut feeds = self.feeds.write().await;
        let feed = feeds.entry(instance_id.to_string()).or_default();
        let bridge = feed.bridge.get_or_insert_with(|| {
            Bridge::new(
                BridgeSample {
                    port,
                    stream_id: String::new(),
                    connected: false,
                    logged_in: false,
                    last_tick_at: 0.0,
                    latest_seq_id: 0,
                    subscribed_count: 0,
                },
                now,
            )
        });
        bridge.failures = bridge.failures.saturating_add(1);
        bridge.sampled_at = now;
        if bridge.failures >= 2 {
            bridge.sample.connected = false;
            bridge.sample.logged_in = false;
        }
        if !reason.is_empty() && bridge.failures <= 1 {
            tracing::debug!(instance_id, port, %reason, "行情健康检查失败");
        }
    }

    /// 记录当前执行行情流真正使用的源（全局单流，未必属于该实例自己的桥接）。
    pub async fn set_route(&self, route: Value) {
        *self.route.write().await = route;
    }

    /// 生成给前端的一次快照。
    pub async fn view(&self, metas: Vec<InstanceMeta>) -> Value {
        let now = now_secs();
        let session_open = n_core::scheduler::is_trading_time(&Local::now());
        // 先取路由再取 feeds：避免持锁顺序与其它调用方相反。
        let route = self.route.read().await.clone();
        let route_source = route["source"].as_str().unwrap_or_default().to_string();
        let route_port = route["port"].as_u64().map(|p| p as u16);
        let feeds = self.feeds.read().await;
        let mut rows = Vec::with_capacity(metas.len());

        for meta in metas {
            let feed = feeds.get(&meta.id);
            let last_quote_at = feed.map(|f| f.last_quote_at).unwrap_or(0.0);
            let age = (last_quote_at > 0.0).then(|| (now - last_quote_at).max(0.0));
            let quotes_last_minute = feed
                .map(|f| {
                    f.slot_second
                        .iter()
                        .zip(f.slot_count.iter())
                        .filter(|(sec, _)| **sec > now as i64 - 60)
                        .map(|(_, count)| *count as u64)
                        .sum::<u64>()
                })
                .unwrap_or(0);

            // 只有"本实例的桥接就是当前执行行情流的供数方"时，桥接状态才能决定红绿；
            // 否则（用天勤、或由别的实例端口供数）桥接好坏只作参考，不能误报。
            let bridge_is_feed = meta.quote_source == "ctp"
                && route_source == "ctp"
                && (route_port.is_none() || route_port == meta.port);

            let bridge = feed.and_then(|f| f.bridge.as_ref()).map(|b| {
                let sampled_fresh = now - b.sampled_at <= SAMPLE_STALE_SECONDS;
                let tick_age =
                    (b.sample.last_tick_at > 0.0).then(|| (now - b.sample.last_tick_at).max(0.0));
                json!({
                    "port": b.sample.port,
                    "stream_id": b.sample.stream_id,
                    "connected": b.sample.connected,
                    "logged_in": b.sample.logged_in,
                    "last_tick_at": b.sample.last_tick_at,
                    "secs_since_tick": tick_age,
                    "latest_seq_id": b.sample.latest_seq_id,
                    "seq_advancing": b.seq_advancing(now),
                    "seq_delta_60s": b.seq_delta_60s(now),
                    "subscribed_count": b.sample.subscribed_count,
                    "sampled_age": now - b.sampled_at,
                    "observed": sampled_fresh,
                    "is_feed": bridge_is_feed,
                })
            });

            let (level, label) =
                classify(&meta, age, session_open, bridge.as_ref(), bridge_is_feed);
            rows.push(json!({
                "instance_id": meta.id,
                "quote_source": meta.quote_source,
                "paused": meta.paused,
                "contracts": meta.contracts,
                "port": meta.port,
                "bridge_is_feed": bridge_is_feed,
                "level": level,
                "label": label,
                "session_open": session_open,
                "last_quote_at": last_quote_at,
                "secs_since_quote": age,
                "quotes_last_minute": quotes_last_minute,
                "last_instrument": feed.map(|f| f.last_instrument.clone()).unwrap_or_default(),
                "bridge": bridge,
            }));
        }

        json!({
            "server_time": now,
            "session_open": session_open,
            "ok_seconds": OK_SECONDS,
            "lag_seconds": LAG_SECONDS,
            "route": route,
            "instances": rows,
        })
    }

    /// 清理已删除实例的观测状态，避免长期运行时无界增长。
    pub async fn prune(&self, live: &std::collections::HashSet<String>) {
        let mut feeds = self.feeds.write().await;
        feeds.retain(|id, _| live.contains(id));
    }
}

fn human_age(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{}s", seconds.round() as i64)
    } else if seconds < 3600.0 {
        let minutes = (seconds / 60.0).floor() as i64;
        let rest = (seconds % 60.0).round() as i64;
        format!("{minutes}分{rest}秒")
    } else {
        format!("{}小时", (seconds / 3600.0).floor() as i64)
    }
}

/// 判定规则（与前端展示保持一致）：
/// - 非交易时段 / 暂停 / 无订阅 → 灰色，避免误报
/// - 最近行情 ≤5s → 绿色
/// - 5~15s → 黄色
/// - >15s → 红色（区分"前置仍在推但本实例没数据"和"前置也停了"）
///
/// `bridge_is_feed` 为假时（用天勤、或由别的实例端口供数），
/// 桥接状态不参与判定——否则会出现"CTP 桥接挂了但天勤行情正常"的假红。
fn classify(
    meta: &InstanceMeta,
    age: Option<f64>,
    session_open: bool,
    bridge: Option<&Value>,
    bridge_is_feed: bool,
) -> (&'static str, String) {
    if !session_open {
        return ("closed", "休市".into());
    }
    if meta.paused {
        return ("paused", "实例已暂停".into());
    }
    if meta.contracts == 0 {
        return ("idle", "无订阅合约".into());
    }
    if bridge_is_feed {
        if let Some(bridge) = bridge {
            if bridge["observed"] == true
                && (bridge["connected"] != true || bridge["logged_in"] != true)
            {
                return ("disconnected", "行情断开".into());
            }
        }
    }
    let Some(age) = age else {
        return ("stalled", "尚未收到行情".into());
    };
    if age <= OK_SECONDS {
        return ("ok", format!("行情正常 {}s", age.round() as i64));
    }
    if age <= LAG_SECONDS {
        return ("lagging", format!("行情延迟 {}", human_age(age)));
    }
    let advancing = bridge_is_feed && bridge.is_some_and(|b| b["seq_advancing"] == true);
    if advancing {
        return ("silent", format!("本实例无行情 {}", human_age(age)));
    }
    ("stalled", format!("已登录但行情停更 {}", human_age(age)))
}

/// 轮询每个 CTP 实例专属桥接的行情健康，写入观测状态。
///
/// 采样是"辅助观测"，不能反过来拖累交易：
/// - 按**端口**采样，不按实例：同一桥接只请求一次，再分发给绑定它的实例；
/// - 客户端按端口缓存复用（不每轮新建连接池）；
/// - 单轮内并发采样，某个桥接卡住不会阻塞其它实例；
/// - 单请求 800ms 超时（本机回环，正常响应在毫秒级）；
/// - 休市期间降频，避免整夜空转；
/// - 每轮清理已删除实例的观测状态与回收端口的客户端。
pub fn spawn_bridge_poller(ctx: std::sync::Arc<crate::state::ServerContext>) {
    tokio::spawn(async move {
        let mut clients: HashMap<u16, n_core::trader::CtpTraderClient> = HashMap::new();
        loop {
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let trading = n_core::scheduler::is_trading_time(&Local::now());
            tokio::time::sleep(Duration::from_secs(if trading {
                TRADING_SAMPLE_SECONDS
            } else {
                IDLE_SAMPLE_SECONDS
            }))
            .await;
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            sample_once(&ctx, &mut clients).await;
        }
    });
}

async fn sample_once(
    ctx: &std::sync::Arc<crate::state::ServerContext>,
    clients: &mut HashMap<u16, n_core::trader::CtpTraderClient>,
) {
    use n_core::trader::{instances::AccountKind, CtpTraderClient};
    let Some(manager) = ctx.instances.get() else {
        return;
    };
    let mut live_ids = std::collections::HashSet::new();
    let mut bindings = Vec::new();
    for runtime in manager.all().await {
        live_ids.insert(runtime.definition.id.clone());
        // 禁用账户没有可采样的桥接，避免刷出假红。
        if matches!(
            runtime.broker,
            n_core::trader::broker::BrokerClient::Disabled(_)
        ) {
            continue;
        }
        let AccountKind::Ctp { port, .. } = runtime.account.kind else {
            continue;
        };
        if port > 0 {
            bindings.push((runtime.definition.id.clone(), port));
        }
    }
    let by_port = group_by_port(bindings);
    clients.retain(|port, _| by_port.contains_key(port));

    let samples = futures_util::future::join_all(by_port.iter().map(|(port, ids)| {
        let client = clients
            .entry(*port)
            .or_insert_with(|| CtpTraderClient::for_port(*port))
            .clone();
        let port = *port;
        let ids = ids.clone();
        async move {
            let result =
                tokio::time::timeout(Duration::from_millis(800), client.market_health()).await;
            (port, ids, result)
        }
    }))
    .await;

    for (port, ids, result) in samples {
        match result {
            Ok(Ok(health)) => {
                let sample = BridgeSample {
                    port,
                    stream_id: health.stream_id,
                    connected: health.connected,
                    logged_in: health.logged_in,
                    last_tick_at: health.last_tick_time,
                    latest_seq_id: health.latest_seq_id,
                    subscribed_count: health.subscribed_count,
                };
                for id in &ids {
                    ctx.market_watch.update_bridge(id, sample.clone()).await;
                }
            }
            Ok(Err(error)) => {
                for id in &ids {
                    ctx.market_watch
                        .bridge_unreachable(id, port, &error.to_string())
                        .await;
                }
            }
            Err(_) => {
                for id in &ids {
                    ctx.market_watch
                        .bridge_unreachable(id, port, "行情健康检查超时")
                        .await;
                }
            }
        }
    }
    ctx.market_watch.prune(&live_ids).await;
}

/// 同一端口只保留一条采样计划，实例按端口聚合。
fn group_by_port(bindings: Vec<(String, u16)>) -> std::collections::BTreeMap<u16, Vec<String>> {
    let mut by_port: std::collections::BTreeMap<u16, Vec<String>> =
        std::collections::BTreeMap::new();
    for (id, port) in bindings {
        by_port.entry(port).or_default().push(id);
    }
    by_port
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(contracts: usize) -> InstanceMeta {
        InstanceMeta {
            id: "inst".into(),
            quote_source: "ctp".into(),
            paused: false,
            contracts,
            port: Some(8769),
        }
    }

    fn bridge(connected: bool, logged_in: bool, advancing: bool) -> Value {
        json!({
            "observed": true,
            "connected": connected,
            "logged_in": logged_in,
            "seq_advancing": advancing,
        })
    }

    #[test]
    fn levels_follow_the_documented_thresholds() {
        let m = meta(20);
        assert_eq!(classify(&m, Some(0.5), true, None, true).0, "ok");
        assert_eq!(classify(&m, Some(4.9), true, None, true).0, "ok");
        assert_eq!(classify(&m, Some(6.0), true, None, true).0, "lagging");
        assert_eq!(classify(&m, Some(14.0), true, None, true).0, "lagging");
        // 超过 15 秒且桥接序列号不再增长：前置登录着，但行情停更。
        let stalled = classify(
            &m,
            Some(150.0),
            true,
            Some(&bridge(true, true, false)),
            true,
        );
        assert_eq!(stalled.0, "stalled");
        assert!(stalled.1.contains("2分30秒"), "{}", stalled.1);
        // 桥接还在推别的合约，但本实例没有行情。
        assert_eq!(
            classify(&m, Some(150.0), true, Some(&bridge(true, true, true)), true).0,
            "silent"
        );
        // 前置断开优先于新鲜度判定。
        assert_eq!(
            classify(
                &m,
                Some(1.0),
                true,
                Some(&bridge(false, false, false)),
                true
            )
            .0,
            "disconnected"
        );
        // 尚未收到任何行情。
        assert_eq!(classify(&m, None, true, None, true).0, "stalled");
    }

    #[test]
    fn quiet_states_never_alarm() {
        let m = meta(20);
        assert_eq!(classify(&m, Some(0.2), false, None, true).0, "closed");
        let mut paused = meta(20);
        paused.paused = true;
        assert_eq!(
            classify(&paused, Some(3600.0), true, None, true).0,
            "paused"
        );
        assert_eq!(classify(&meta(0), Some(3600.0), true, None, true).0, "idle");
    }

    /// 用天勤、或由别的实例端口供数时，CTP 桥接挂了不能把实例判红。
    #[test]
    fn bridge_that_is_not_the_feed_never_turns_the_row_red() {
        let down = bridge(false, false, false);
        // 桥接断开但本实例行情新鲜 → 绿。
        assert_eq!(
            classify(&meta(20), Some(1.0), true, Some(&down), false).0,
            "ok"
        );
        // 桥接断开且行情陈旧 → 仍按停更判红，但理由不是"行情断开"。
        assert_eq!(
            classify(&meta(20), Some(90.0), true, Some(&down), false).0,
            "stalled"
        );
    }

    #[tokio::test]
    async fn quotes_are_counted_in_the_rolling_minute() {
        let watch = MarketWatch::new();
        watch.record_quotes("inst", "MA701", 3).await;
        watch.record_quotes("inst", "pp2701", 2).await;
        let view = watch.view(vec![meta(20)]).await;
        let row = &view["instances"][0];
        assert_eq!(row["quotes_last_minute"], 5);
        assert_eq!(row["last_instrument"], "pp2701");
        assert!(row["secs_since_quote"].as_f64().unwrap() < 2.0);
    }

    #[tokio::test]
    async fn bridge_sequence_growth_is_detected() {
        let watch = MarketWatch::new();
        let sample = |seq: u64| BridgeSample {
            port: 8769,
            stream_id: "s1".into(),
            connected: true,
            logged_in: true,
            last_tick_at: now_secs(),
            latest_seq_id: seq,
            subscribed_count: 20,
        };
        watch.update_bridge("inst", sample(10)).await;
        watch.update_bridge("inst", sample(40)).await;
        let view = watch.view(vec![meta(20)]).await;
        assert_eq!(view["instances"][0]["bridge"]["seq_advancing"], true);
        assert_eq!(view["instances"][0]["bridge"]["subscribed_count"], 20);

        // 桥接重启：stream_id 变化必须清掉旧序列，不能误判为"在增长"。
        watch
            .update_bridge(
                "inst",
                BridgeSample {
                    stream_id: "s2".into(),
                    ..sample(1)
                },
            )
            .await;
        let view = watch.view(vec![meta(20)]).await;
        assert_eq!(view["instances"][0]["bridge"]["seq_advancing"], false);
    }

    #[tokio::test]
    async fn consecutive_bridge_failures_mark_disconnected() {
        let watch = MarketWatch::new();
        watch
            .update_bridge(
                "inst",
                BridgeSample {
                    port: 8769,
                    stream_id: "s1".into(),
                    connected: true,
                    logged_in: true,
                    last_tick_at: now_secs(),
                    latest_seq_id: 10,
                    subscribed_count: 20,
                },
            )
            .await;
        // 单次失败可能只是桥接重启，仍沿用上一次的成功采样。
        watch.bridge_unreachable("inst", 8769, "timeout").await;
        let first = watch.view(vec![meta(20)]).await;
        assert_eq!(first["instances"][0]["bridge"]["connected"], true);
        assert_ne!(first["instances"][0]["level"], "disconnected");
        // 连续失败才判定断开。
        watch.bridge_unreachable("inst", 8769, "timeout").await;
        let second = watch.view(vec![meta(20)]).await;
        assert_eq!(second["instances"][0]["bridge"]["connected"], false);
    }

    /// 同一端口绑定多个实例时只应产生一次采样，再分发给各实例。
    #[test]
    fn instances_sharing_a_port_collapse_into_one_sample() {
        let plan = group_by_port(vec![
            ("a".into(), 8769),
            ("b".into(), 8769),
            ("c".into(), 8770),
        ]);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[&8769], vec!["a".to_string(), "b".to_string()]);
        assert_eq!(plan[&8770], vec!["c".to_string()]);
    }
}
