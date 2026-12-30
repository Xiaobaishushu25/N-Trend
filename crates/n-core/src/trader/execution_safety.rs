//! Shared entry lifetime, sizing and partial-exit lifecycle. No strategy signals.
use super::*;

/// 废单闸：窗口长度（秒）。
const FLOOD_WINDOW_SECONDS: i64 = 60;
/// 废单闸：窗口内触发退避的最少拒单数。
const FLOOD_MIN_REJECTIONS: usize = 5;
/// 废单闸：退避时长（秒）。只退避，不暂停。
const FLOOD_BACKOFF_SECONDS: i64 = 30;

impl ExecutionOrder {
    fn clean_rejection(&self) -> bool {
        self.phase == OrderPhase::Rejected && self.filled == 0 && self.reported_filled == 0
    }

    pub(super) fn settled(&self) -> bool {
        matches!(self.phase, OrderPhase::Terminal | OrderPhase::Rejected)
            && self.filled >= self.reported_filled
    }

    pub(super) fn reserved_quantity(&self) -> i32 {
        if self.settled() {
            0
        } else if matches!(self.phase, OrderPhase::Terminal | OrderPhase::Rejected) {
            (self.reported_filled - self.filled).max(0)
        } else {
            (self.request.volume - self.filled).max(0)
        }
    }
}

pub(super) enum RejectionWait {
    Seat {
        submitted_at: i64,
    },
    Price {
        submitted_at: i64,
        rejected_price: f64,
        rejected_trading_day: String,
        is_exit: bool,
    },
    Position {
        submitted_at: i64,
    },
    /// 交易所状态类拒单：`26:已撤单报单被拒绝...当前状态禁止此项操作`。
    ///
    /// 最常见成因是**非报单时段**（开盘集合竞价的撮合分钟）、以及 DCE 的
    /// `40052 该合约当前是集合竞价`。这两类都必须退避到"有新行情"再试。
    Closed {
        submitted_at: i64,
    },
    /// 结算数据未同步：`23:已撤单报单被拒绝...结算组数据没有同步`。
    ///
    /// 日盘/夜盘切换后柜台结算组尚未就绪，通常几十秒内自愈；不分类会让它
    /// 每个盘口重发一次（2026-12-08 15:17:47–15:18:01 连发 16 笔废单）。
    Settlement {
        submitted_at: i64,
    },
}

impl RejectionWait {
    pub(super) fn submitted_at(&self) -> i64 {
        match self {
            Self::Seat { submitted_at }
            | Self::Price { submitted_at, .. }
            | Self::Position { submitted_at }
            | Self::Closed { submitted_at }
            | Self::Settlement { submitted_at } => *submitted_at,
        }
    }

    /// 阻塞原因文案。**必须稳定**：它会被写进条件备注，带上秒数会导致每轮
    /// `drive()` 都判定备注变化、反复 `save()`。
    pub(super) fn hold_note(&self) -> &'static str {
        match self {
            Self::Seat { .. } => "报单被拒：交易席位未连接交易所，等待席位恢复与新行情后重试",
            Self::Price { .. } => "报单被拒：价格超出涨跌停板，等待行情进入可报区间后重试",
            Self::Position { .. } => "报单被拒：可平数量不足，等待柜台持仓快照刷新后重试",
            Self::Closed { .. } => "报单被拒：当前非报单时段，等待新行情恢复后重试",
            Self::Settlement { .. } => "报单被拒：结算数据未同步，等待同步后重试",
        }
    }

    pub(super) fn waiting(
        &self,
        q: &ExecutionQuote,
        price: f64,
        now: i64,
        orders_synced_at: f64,
        trading_day: &str,
    ) -> bool {
        let can_check_again = |submitted_at: i64| {
            now >= submitted_at.saturating_add(15)
                && orders_synced_at > submitted_at as f64
                && q.timestamp > submitted_at
        };
        match self {
            Self::Seat { submitted_at } => {
                // A healthy local bridge does not prove its trading seat is
                // connected. Recheck at most once per 15s after a fresh query.
                !can_check_again(*submitted_at)
            }
            Self::Price {
                submitted_at,
                rejected_price,
                rejected_trading_day,
                is_exit,
            } => {
                let new_band = !trading_day.is_empty()
                    && !rejected_trading_day.is_empty()
                    && trading_day != rejected_trading_day;
                let repriced = (price - rejected_price).abs() >= q.tick * 0.5;
                // A protective exit must still be able to probe a pinned
                // price after reconciliation, even if the book cannot reprice.
                q.timestamp <= *submitted_at
                    || !(repriced || new_band || *is_exit && can_check_again(*submitted_at))
            }
            Self::Position { submitted_at } => {
                // Error 30 (close quantity exceeds position) is asynchronous and
                // previously retried on every quote. Require a fresh complete
                // broker snapshot and a wider cool-down before trying again.
                now < submitted_at.saturating_add(30)
                    || orders_synced_at <= *submitted_at as f64
                    || q.timestamp <= *submitted_at
            }
            // 与 `Seat` 同构：被拒后必须见到一笔更晚的行情才重新尝试。
            // 收盘后没有新 tick → 一直等待（这正是期望行为），
            // 开盘第一笔行情 → 立刻放行，不会把止损推迟到开盘之后。
            Self::Closed { submitted_at } => !can_check_again(*submitted_at),
            // 结算同步给固定 30 秒冷却，同样要求柜台快照与新行情都前进。
            Self::Settlement { submitted_at } => {
                now < submitted_at.saturating_add(30) || !can_check_again(*submitted_at)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct RejectionWaits {
    pub(super) entry: Option<RejectionWait>,
    pub(super) exit: Option<RejectionWait>,
}

// 只认明确的柜台流控拒单。未知提交、部分成交和其他柜台原因不参与计数。
fn request_limit(note: &str) -> bool {
    note.contains("未处理请求超过许可数") || note.contains("未处理的请求超过许可数")
}

fn throttle_deadline(times: &[i64]) -> Option<i64> {
    let latest = *times.iter().max()?;
    let count = times
        .iter()
        .filter(|&&at| latest.saturating_sub(at) < 30)
        .count();
    Some(latest.saturating_add(match count {
        1 => 2,
        2 => 4,
        _ => 8,
    }))
}

pub(super) struct Rejections {
    pub(super) throttle_until: Option<i64>,
    pub(super) entries: HashSet<String>,
    pub(super) waits: HashMap<String, RejectionWaits>,
    pub(super) latest_exit_rejections: HashMap<String, String>,
    /// 同一条件 60 秒内被拒 ≥5 次 → 退避到该时间戳。
    ///
    /// 只退避、不暂停：实盘止损绝不能因为"废单太多"被永久锁死。
    pub(super) flood: HashMap<String, i64>,
}

impl ExecutionState {
    pub(super) fn rejected_submission_state(&self) -> Arc<Rejections> {
        self.orders
            .rejections
            .get_or_init(|| Arc::new(self.inspect_order_rejections()))
            .clone()
    }

    fn inspect_order_rejections(&self) -> Rejections {
        let mut last = HashMap::new();
        let mut rejected_entries = HashSet::new();
        let mut limited = Vec::new();
        let mut rejected_at: HashMap<&str, Vec<i64>> = HashMap::new();
        for (reference, order) in self.orders.iter() {
            let is_exit = order.reason.is_some();
            if !is_exit && order.clean_rejection() {
                rejected_entries.insert(order.condition_id.as_str());
            }
            let submitted_at = if order.submitted_at > 0 {
                order.submitted_at
            } else {
                order.action_at
            };
            if order.clean_rejection() {
                if request_limit(&order.note) {
                    limited.push(submitted_at);
                }
                rejected_at
                    .entry(order.condition_id.as_str())
                    .or_default()
                    .push(submitted_at);
            }
            let sequence = (
                submitted_at,
                reference.parse::<u64>().unwrap_or_default(),
                reference.as_str(),
            );
            let latest = last
                .entry((order.condition_id.as_str(), is_exit))
                .or_insert((sequence, order));
            if sequence > latest.0 {
                *latest = (sequence, order);
            }
        }
        let mut waits = HashMap::<_, RejectionWaits>::new();
        let mut latest_exit_rejections = HashMap::new();
        for ((id, is_exit), ((submitted_at, _, reference), order)) in last {
            if !order.clean_rejection() {
                continue;
            }
            if is_exit {
                latest_exit_rejections.insert(id.to_owned(), reference.to_owned());
            }
            let wait = if order.note.contains("该交易席位未连接到交易所") {
                RejectionWait::Seat { submitted_at }
            } else if order.note.contains("平仓量超过持仓量") || order.note.contains("[30]")
            {
                RejectionWait::Position { submitted_at }
            } else if order.note.contains("报单价格不在涨跌停板价范围内") {
                RejectionWait::Price {
                    submitted_at,
                    rejected_price: order.request.price,
                    rejected_trading_day: order.trading_day.clone(),
                    is_exit,
                }
            } else if order.note.contains("结算组数据没有同步") || order.note.contains("[23]")
            {
                // 结算组未就绪：给 30 秒冷却，同样要等新行情与柜台快照前进。
                RejectionWait::Settlement { submitted_at }
            } else if order.note.contains("集合竞价")
                || order.note.contains("40052")
                || order.note.contains("当前状态禁止此项操作")
            {
                // 交易所状态位拒绝（撮合分钟 / 集合竞价）。不归类会让它零退避重发，
                // 2026-12-04 的 SM701/eg2701 就是这样连发了 68 笔废单。
                RejectionWait::Closed { submitted_at }
            } else {
                continue;
            };
            let sides = waits.entry(id.to_owned()).or_default();
            if is_exit {
                sides.exit = Some(wait);
            } else {
                sides.entry = Some(wait);
            }
        }
        // 废单闸：窗口内计数，超过阈值统一退避 30 秒。用"最新一笔拒单"作窗口锚点，
        // 这样不依赖墙钟，快照与回放得到同一结论。
        let mut flood = HashMap::new();
        for (id, times) in rejected_at {
            if let Some(until) = flood_backoff(&times) {
                flood.insert(id.to_owned(), until);
            }
        }
        Rejections {
            throttle_until: throttle_deadline(&limited),
            entries: rejected_entries.into_iter().map(str::to_owned).collect(),
            waits,
            latest_exit_rejections,
            flood,
        }
    }

    /// 平仓单的未成交保留量。数据取自 `Orders::condition_progress` 的聚合快照：
    /// drive 的候选循环里必须传入同一份快照，不能在这里重新取缓存——循环内报单会
    /// 让缓存失效，重新取就等于每个候选再扫一遍全部委托。
    pub(super) fn close_reservation(
        progress: &HashMap<String, super::OrderProgress>,
        id: &str,
    ) -> i32 {
        progress
            .get(id)
            .map_or(0, |progress| progress.exit_reserved)
    }
}

/// 废单闸判定：同一条件在 60 秒窗口内被拒 ≥5 次 → 返回退避截止时刻。
///
/// 锚点取"最新一笔拒单"而不是墙钟，因此快照与回放得到同一结论，
/// 也不会因为系统时钟跳变误判。
pub(super) fn flood_backoff(times: &[i64]) -> Option<i64> {
    if times.len() < FLOOD_MIN_REJECTIONS {
        return None;
    }
    let newest = times.iter().copied().max()?;
    let in_window = times
        .iter()
        .filter(|at| **at >= newest.saturating_sub(FLOOD_WINDOW_SECONDS))
        .count();
    (in_window >= FLOOD_MIN_REJECTIONS).then_some(newest.saturating_add(FLOOD_BACKOFF_SECONDS))
}

fn priority(reason: &str) -> u8 {
    match reason {
        "stop"
        | "trailing"
        | "breakeven"
        | "market_gap"
        | "risk_budget"
        | super::super::candidates::p4::AK_STOP => 3,
        "manual" | "pre_weekend" | "pre_holiday" | "late_entry_fill" | "contract_expiry"
        | "pre_calendar_end" => 2,
        _ => 1,
    }
}

impl ExecutionEngine {
    pub(super) fn latch_exit_quantity(
        s: &mut ExecutionState,
        id: &str,
        reason: &str,
        reference: f64,
        volume: Option<i32>,
    ) -> bool {
        let mut changed = s.abort_entry(id, reason);
        let qty = s.positions.get(id).map(|p| p.volume).unwrap_or(0);
        let all = volume.is_none();
        let task = s.closes.entry(id.into()).or_insert_with(|| {
            changed = true;
            CloseTask {
                reason: reason.into(),
                target: volume.unwrap_or(qty).min(qty),
                filled: 0,
                reference,
                attempts: 0,
                all,
                note: None,
            }
        });
        // A repeated partial-close request is the same task, not another lot.
        // A full exit may enlarge the task, but a profit request cannot demote it.
        if all {
            if !task.all || priority(reason) > priority(&task.reason) {
                task.reason = reason.into();
                task.reference = reference;
                changed = true;
            }
            let target = task.target.max(task.filled.saturating_add(qty));
            changed |= !task.all || task.target != target;
            task.all = true;
            task.target = target;
        }
        if let Some(c) = s.conditions.get_mut(id) {
            if c.state != ConditionState::Closing
                || c.note.strip_prefix("退出任务已锁定: ") != Some(task.reason.as_str())
            {
                c.state = ConditionState::Closing;
                c.note = format!("退出任务已锁定: {}", task.reason);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn latch_exit_with_note(
        s: &mut ExecutionState,
        id: &str,
        reason: &str,
        reference: f64,
        volume: Option<i32>,
        note: Option<String>,
    ) {
        Self::latch_exit_quantity(s, id, reason, reference, volume);
        if let Some(task) = s.closes.get_mut(id) {
            if note.is_some() {
                task.note = note;
            }
        }
    }

    pub(super) fn sizing_limit(
        &self,
        s: &ExecutionState,
        c: &ConditionOrder,
        price: f64,
        quote: Option<&ExecutionQuote>,
        phase: SizingPhase,
    ) -> Result<i32> {
        let Some(frozen) = &c.frozen else {
            return Ok(c.volume);
        };
        let (filled_volume, filled_notional) = s
            .orders
            .values()
            .filter(|o| o.condition_id == c.id && o.reason.is_none())
            .fold((0, 0.), |(n, cash), o| {
                // Confirmed entry cash is stored independently of remaining position quantity.
                (n + o.filled, cash + o.entry_fill_notional)
            });
        let context = SizingContext {
            phase,
            quote,
            contract_multiplier: self.client.multiplier(&c.instrument_id),
            proposed_price: price,
            approved_volume: c.volume,
            filled_volume,
            filled_notional,
        };
        let policy = self.registry.sizing(&frozen.definition.sizing_policy)?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            policy.volume_at_price(
                &frozen.plan,
                &frozen.execution,
                &frozen.definition.parameters,
                &context,
            )
        }))
        .map_err(|_| anyhow::anyhow!("报单风险复核模块异常"))??;
        anyhow::ensure!(result >= 0, "报单风险复核不能返回负手数");
        Ok(result.min(c.volume))
    }

    pub(super) fn recheck_filled_sizing(&self, s: &mut ExecutionState) -> bool {
        let mut changed = false;
        for id in s
            .positions
            .values()
            .filter(|p| !p.is_closed && p.volume > 0)
            .map(|p| p.id.clone())
            .collect::<Vec<_>>()
        {
            let c = &s.conditions[&id];
            let filled = s
                .orders
                .values()
                .filter(|o| o.condition_id == id && o.reason.is_none())
                .map(|o| o.filled)
                .sum::<i32>();
            let price = s.positions[&id].fill_price;
            let limit = self.sizing_limit(
                s,
                c,
                price,
                s.quotes.get(&c.instrument_id.to_uppercase()),
                SizingPhase::ConfirmedFill,
            );
            match limit {
                Ok(limit) if limit < filled => {
                    s.p3_runner.invalidate_entry(&id, "risk_budget");
                    Self::latch_exit(s, &id, "risk_budget", price, true);
                    changed = true;
                }
                Err(error) => {
                    // A policy failure must never roll back an observed real fill.
                    s.p3_runner.invalidate_entry(&id, "risk_budget");
                    s.paused = true;
                    s.strategy_error = Some(error.to_string());
                    Self::latch_exit(s, &id, "risk_budget", price, true);
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }

    pub(super) fn complete_partial_exits(&self, s: &mut ExecutionState) -> bool {
        let complete = s
            .closes
            .iter()
            .filter(|(id, task)| {
                !task.all
                    && task.target > 0
                    && task.filled >= task.target
                    && s.orders
                        .values()
                        .filter(|o| &o.condition_id == *id && o.reason.is_some())
                        .all(ExecutionOrder::settled)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let changed = !complete.is_empty();
        for id in complete {
            let task = s.closes.remove(&id).unwrap();
            let Some(p) = s
                .positions
                .get_mut(&id)
                .filter(|p| !p.is_closed && p.volume > 0)
            else {
                continue;
            };
            let frozen = s.conditions[&id].frozen.as_ref();
            let policy_id = frozen
                .map(|f| f.definition.exit_policy.as_str())
                .unwrap_or("n_exit_v1");
            let parameters = frozen
                .map(|f| &f.definition.parameters)
                .unwrap_or(&serde_json::Value::Null);
            let update = self.registry.exit(policy_id).ok().and_then(|policy| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    policy.on_partial_close(
                        p,
                        &task.reason,
                        task.filled,
                        parameters,
                        s.quotes.get(&p.instrument_id.to_uppercase()),
                    )
                }))
                .ok()
            });
            if let Some(update) = update.filter(|u| u.stop.is_finite() && u.stop >= 0.) {
                p.current_stop_price = if p.direction == "up" {
                    p.current_stop_price.max(update.stop)
                } else if update.stop > 0. && p.current_stop_price > 0. {
                    p.current_stop_price.min(update.stop)
                } else {
                    p.current_stop_price.max(update.stop)
                };
                p.lot1_closed |= update.first_target_completed;
                if p.lot1_closed {
                    p.trailing_grade = p.trailing_grade.max(1);
                }
            } else {
                s.paused = true;
                s.strategy_error = Some("部分平仓完成处理异常，保留已有保护价".into());
            }
        }
        changed
    }

    pub(super) async fn request_cancel(&self, reference: String, now: i64) -> Result<()> {
        let mut s = self.state.lock().await;
        let Some(o) = s.orders.get_mut(&reference).filter(|o| !o.settled()) else {
            return Ok(());
        };
        o.phase = OrderPhase::CancelPending;
        o.cancel_attempts += 1;
        o.action_at = now;
        let request = o.request.clone();
        s.last_action_at = now;
        self.save(&mut s)?;
        drop(s);
        let broker_started = Instant::now();
        let result = self
            .client
            .cancel_order(
                &reference,
                &request.instrument_id,
                request.exchange_id.as_deref(),
            )
            .await;
        execution_timing::record(|timings| timings.broker_requests += broker_started.elapsed());
        if let Err(error) = result {
            tracing::warn!("撤单结果待柜台确认: {error}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod rejection_wait_tests {
    use super::*;

    #[test]
    fn request_limit_backoff_is_bounded_and_resets_after_quiet_period() {
        assert!(request_limit("交易所未处理请求超过许可数"));
        assert!(request_limit("未处理的请求超过许可数"));
        assert!(!request_limit("当前状态禁止此项操作"));
        assert_eq!(throttle_deadline(&[]), None);
        assert_eq!(throttle_deadline(&[100]), Some(102));
        assert_eq!(throttle_deadline(&[102, 100]), Some(106));
        assert_eq!(throttle_deadline(&[100, 102, 106, 115]), Some(123));
        assert_eq!(throttle_deadline(&[100, 130]), Some(132));
    }

    fn quote(timestamp: i64) -> ExecutionQuote {
        ExecutionQuote {
            instrument_id: "SM701".into(),
            exchange_id: "CZCE".into(),
            underlying_symbol: "SM701".into(),
            last: 5_800.0,
            bid: 5_798.0,
            ask: 5_800.0,
            tick: 2.0,
            lower: 5_538.0,
            upper: 6_246.0,
            timestamp,
        }
    }

    #[test]
    fn closed_wait_holds_until_a_newer_quote_arrives() {
        let wait = RejectionWait::Closed {
            submitted_at: 1_000,
        };
        // 收盘后：行情时间停在被拒那一刻，时间过去再久也不重试。
        assert!(wait.waiting(
            &quote(1_000),
            5_800.0,
            1_000 + 8 * 3_600,
            1_000.0,
            "20261204"
        ));
        // 开盘第一笔新行情 + 柜台快照已刷新 + 距被拒 ≥15s → 立刻放行。
        assert!(!wait.waiting(&quote(1_020), 5_800.0, 1_021, 1_021.0, "20261204"));
    }

    #[test]
    fn closed_wait_requires_broker_snapshot_to_advance() {
        let wait = RejectionWait::Closed {
            submitted_at: 1_000,
        };
        // 有新行情但柜台快照还停在被拒之前：继续等待。
        assert!(wait.waiting(&quote(1_020), 5_800.0, 1_021, 1_000.0, "20261204"));
    }

    #[test]
    fn closed_wait_keeps_the_same_placeholder_note() {
        let wait = RejectionWait::Closed {
            submitted_at: 1_000,
        };
        assert_eq!(wait.submitted_at(), 1_000);
        assert!(wait.hold_note().starts_with("报单被拒："));
        // 文案必须稳定，否则每轮 drive 都会判定备注变化而反复 save。
        assert_eq!(wait.hold_note(), wait.hold_note());
    }
}
