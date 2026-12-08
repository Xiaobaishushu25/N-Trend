//! S0/S1 退出可靠性守护的单元测试：撮合冻结、最后有效盘口、废单闸。

use super::execution_safety::flood_backoff;
use super::*;
use std::collections::HashMap;

fn quote(instrument: &str, timestamp: i64) -> ExecutionQuote {
    ExecutionQuote {
        instrument_id: instrument.into(),
        exchange_id: "SHFE".into(),
        underlying_symbol: "FU0".into(),
        last: 3988.0,
        bid: 3987.0,
        ask: 3989.0,
        tick: 1.0,
        lower: 3600.0,
        upper: 4140.0,
        timestamp,
    }
}

/// 2026-12-08 20:59:00 +08 == 1796734740
fn local_at(timestamp: i64) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .unwrap()
        .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
}

#[test]
fn auction_freeze_covers_only_the_matching_minute() {
    assert!(ExecutionEngine::auction_frozen(&local_at(1_796_734_740)));
    assert!(!ExecutionEngine::auction_frozen(&local_at(1_796_734_739)));
    assert!(!ExecutionEngine::auction_frozen(&local_at(1_796_734_800)));
    // 08:59:00 同样冻结（日盘开盘集合竞价）
    assert!(ExecutionEngine::auction_frozen(&local_at(1_796_691_540)));
    assert!(!ExecutionEngine::auction_frozen(&local_at(1_796_691_600)));
}

#[test]
fn last_good_only_advances_on_exchange_time() {
    let mut cache: HashMap<String, ExecutionQuote> = HashMap::new();
    ExecutionEngine::remember_last_good(&mut cache, &quote("fu2701", 1_000), 1_010);
    assert_eq!(cache["FU2701"].timestamp, 1_000);

    // 交易所时间倒退：不覆盖
    ExecutionEngine::remember_last_good(&mut cache, &quote("fu2701", 990), 1_005);
    assert_eq!(cache["FU2701"].timestamp, 1_000);

    // 陈旧快照重放：本地接收时间新，但交易所时间没前进 → 不覆盖
    ExecutionEngine::remember_last_good(&mut cache, &quote("fu2701", 1_000), 1_300);
    assert_eq!(cache["FU2701"].timestamp, 1_000);

    // 超过 15 秒有效期的报价不进缓存
    ExecutionEngine::remember_last_good(&mut cache, &quote("fu2701", 1_200), 1_400);
    assert_eq!(cache["FU2701"].timestamp, 1_000);

    // 有效且交易所时间前进 → 覆盖
    ExecutionEngine::remember_last_good(&mut cache, &quote("fu2701", 1_300), 1_305);
    assert_eq!(cache["FU2701"].timestamp, 1_300);
}

#[test]
fn rejection_flood_backs_off_only_when_five_land_in_a_minute() {
    assert_eq!(flood_backoff(&[1, 2, 3, 4]), None);
    assert_eq!(flood_backoff(&[100, 101, 102, 103, 104]), Some(134));
    // 5 笔但分散在 60 秒窗口之外：不触发
    assert_eq!(flood_backoff(&[0, 20, 40, 60, 200]), None);
}

#[test]
fn protective_price_uses_the_stop_board_and_ignores_age() {
    let q = quote("fu2701", 1_000);
    // 过期 30 秒：valid_at 为假，但盘口结构完好 → 仍可给保护价
    assert!(!q.valid_at(1_030));
    assert!(q.book_sane());
    assert_eq!(q.protective_price(true), Some(4140.0)); // 平空买：涨停
    assert_eq!(q.protective_price(false), Some(3600.0)); // 平多卖：跌停
                                                         // 常规定价仍然拒绝过期盘口
    assert_eq!(q.order_price_at(true, 3988.0, 2, 0, 1_030), None);
    // 只有显式 allow_stale 才放行，且价格仍夹在停板区间内
    let stale = q
        .order_price_at_allow_stale(true, 3988.0, 2, 0, 1_030, true)
        .unwrap();
    assert!(stale >= q.lower && stale <= q.upper);
}

#[test]
fn protective_price_refuses_a_broken_book() {
    let mut q = quote("fu2701", 1_000);
    q.upper = 1000.0; // 涨停低于现价：结构非法
    assert!(!q.book_sane());
    assert_eq!(q.protective_price(true), None);
    // 非真实合约代码同样拒绝
    let mut q = quote("FU0", 1_000);
    q.upper = 4140.0;
    assert_eq!(q.protective_price(true), None);
}

#[test]
fn only_stop_like_exits_may_use_the_protective_channel() {
    for reason in ["stop", "trailing", "breakeven", "market_gap", "no_follow"] {
        assert!(
            PROTECTIVE_EXIT_REASONS.contains(&reason),
            "{reason} 应走保护价"
        );
    }
    // 止盈与人工绝不适用：用跌停价强平会把盈利单做成亏损单
    for reason in [
        "target",
        "target_atr",
        "manual",
        "manual_cancel",
        "risk_budget",
    ] {
        assert!(
            !PROTECTIVE_EXIT_REASONS.contains(&reason),
            "{reason} 不得走保护价"
        );
    }
}

#[test]
fn stale_quote_exit_age_defaults_to_two_minutes_and_is_configurable() {
    // 默认 120 秒（跨节余量）：老实例配置里没有这个字段时必须补回默认值。
    let mut value = serde_json::to_value(ExecutionConfig::default()).unwrap();
    assert_eq!(value["exit_quote_max_age_seconds"], 120);
    assert_eq!(value["exit_on_stale_quote"], "alert_only");
    value
        .as_object_mut()
        .unwrap()
        .remove("exit_quote_max_age_seconds");
    let legacy: ExecutionConfig = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(legacy.exit_quote_max_age_seconds, 120);

    // 显式配置可覆盖，且能同时打开保护价通道。
    value["exit_quote_max_age_seconds"] = serde_json::json!(300);
    value["exit_on_stale_quote"] = serde_json::json!("protective_limit");
    let custom: ExecutionConfig = serde_json::from_value(value).unwrap();
    assert_eq!(custom.exit_quote_max_age_seconds, 300);
    assert_eq!(custom.exit_on_stale_quote, StaleQuoteExit::ProtectiveLimit);
}
