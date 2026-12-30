//! 期货品种最小变动价位（tick）默认表。
//!
//! `symbols.tick_size` 存用户显式设置（0 表示未设置）；查询时用
//! [`effective_tick`] 兜底到内置默认表，保证扫描时始终有可用的 tick。

/// 常见期货品种默认 tick（与行情报价同精度；元/吨 或 指数点）。
/// key 可以是品种中文名（新浪节点表里的 variety），也可以是合约代码前缀（字母部分）。
pub const DEFAULT_TICKS: &[(&str, f64)] = &[
    ("A", 1.0),
    ("B", 1.0),
    ("PX", 2.0),
    ("BR", 5.0),
    ("NR", 5.0),
    ("LU", 1.0),
    ("SH", 1.0),
    // 黑色系
    ("螺纹钢", 1.0),
    ("RB", 1.0),
    ("热卷", 1.0),
    ("HC", 1.0),
    ("线材", 1.0),
    ("WR", 1.0),
    ("铁矿", 0.5),
    ("I", 0.5),
    ("焦炭", 0.5),
    ("J", 0.5),
    ("焦煤", 0.5),
    ("JM", 0.5),
    ("硅铁", 2.0),
    ("SF", 2.0),
    ("锰硅", 2.0),
    ("SM", 2.0),
    ("不锈钢", 5.0),
    ("SS", 5.0),
    // 有色
    ("沪铜", 10.0),
    ("CU", 10.0),
    ("沪铝", 5.0),
    ("AL", 5.0),
    ("沪锌", 5.0),
    ("ZN", 5.0),
    ("沪铅", 5.0),
    ("PB", 5.0),
    ("沪镍", 10.0),
    ("NI", 10.0),
    ("沪锡", 10.0),
    ("SN", 10.0),
    ("氧化铝", 1.0),
    ("AO", 1.0),
    // 贵金属
    ("黄金", 0.02),
    ("沪金", 0.02),
    ("AU", 0.02),
    ("白银", 1.0),
    ("沪银", 1.0),
    ("AG", 1.0),
    // 能源化工
    ("原油", 0.1),
    ("SC", 0.1),
    ("燃料油", 1.0),
    ("FU", 1.0),
    ("沥青", 1.0),
    ("BU", 1.0),
    ("液化石油气", 1.0),
    ("PG", 1.0),
    ("橡胶", 5.0),
    ("RU", 5.0),
    ("纸浆", 2.0),
    ("SP", 2.0),
    ("塑料", 1.0),
    ("L", 1.0),
    ("聚丙烯", 1.0),
    ("PP", 1.0),
    ("PVC", 1.0),
    ("V", 1.0),
    ("苯乙烯", 1.0),
    ("EB", 1.0),
    ("乙二醇", 1.0),
    ("EG", 1.0),
    ("短纤", 2.0),
    ("PF", 2.0),
    ("PTA", 2.0),
    ("TA", 2.0),
    ("甲醇", 1.0),
    ("MA", 1.0),
    ("玻璃", 1.0),
    ("FG", 1.0),
    ("纯碱", 1.0),
    ("SA", 1.0),
    ("尿素", 1.0),
    ("UR", 1.0),
    ("动力煤", 0.2),
    ("ZC", 0.2),
    // 农产品
    ("豆粕", 1.0),
    ("M", 1.0),
    ("豆油", 1.0),
    ("Y", 1.0),
    ("棕榈油", 1.0),
    ("P", 1.0),
    ("菜粕", 1.0),
    ("RM", 1.0),
    ("菜籽油", 1.0),
    ("OI", 1.0),
    ("菜籽", 1.0),
    ("RS", 1.0),
    ("白糖", 1.0),
    ("SR", 1.0),
    ("棉花", 5.0),
    ("CF", 5.0),
    ("棉纱", 5.0),
    ("CY", 5.0),
    ("玉米", 1.0),
    ("C", 1.0),
    ("淀粉", 1.0),
    ("CS", 1.0),
    ("鸡蛋", 1.0),
    ("JD", 1.0),
    ("生猪", 5.0),
    ("LH", 5.0),
    ("苹果", 1.0),
    ("AP", 1.0),
    ("红枣", 5.0),
    ("CJ", 5.0),
    ("花生", 2.0),
    ("PK", 2.0),
    // 新能源/其他
    ("工业硅", 5.0),
    ("SI", 5.0),
    ("碳酸锂", 20.0),
    ("LC", 20.0),
    ("集运指数", 0.5),
    ("EC", 0.5),
    // 金融期货（指数点）
    ("沪深300", 0.2),
    ("IF", 0.2),
    ("上证50", 0.2),
    ("IH", 0.2),
    ("中证500", 0.2),
    ("IC", 0.2),
    ("中证1000", 0.2),
    ("IM", 0.2),
    // 国债（元）
    ("2年期国债", 0.002),
    ("5年期国债", 0.005),
    ("10年期国债", 0.005),
    ("30年期国债", 0.01),
    ("TS", 0.002),
    ("TF", 0.005),
    ("T", 0.005),
    ("TL", 0.01),
];

/// 合约代码的字母前缀（数字前的部分，如 RB0 → RB、MA0 → MA、I0 → I）。
fn code_prefix(code: &str) -> &str {
    let end = code
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(code.len());
    &code[..end]
}

/// 品种默认 tick：优先按品种中文名匹配，其次按代码前缀，未收录兜底 1.0。
pub fn default_tick(code: &str, variety: &str) -> f64 {
    if !variety.is_empty() {
        if let Some((_, tick)) = DEFAULT_TICKS.iter().find(|(name, _)| *name == variety) {
            return *tick;
        }
    }
    let prefix = code_prefix(code).to_ascii_uppercase();
    DEFAULT_TICKS
        .iter()
        .find(|(name, _)| name.to_ascii_uppercase() == prefix)
        .map(|(_, tick)| *tick)
        .unwrap_or(1.0)
}

/// 行内有效 tick：显式设置（>0）优先，否则用内置默认。
pub fn effective_tick(tick_size: f64, code: &str, variety: &str) -> f64 {
    if tick_size > 0.0 {
        tick_size
    } else {
        default_tick(code, variety)
    }
}

/// 国内期货主流品种默认合约乘数（吨/手、克/手、桶/手、指数点元/手）。
pub const DEFAULT_MULTIPLIERS: &[(&str, f64)] = &[
    ("A", 10.0),
    ("B", 10.0),
    ("CY", 5.0),
    ("ZC", 100.0),
    ("RS", 10.0),
    // 黑色系
    ("螺纹钢", 10.0),
    ("RB", 10.0),
    ("热卷", 10.0),
    ("HC", 10.0),
    ("线材", 10.0),
    ("WR", 10.0),
    ("铁矿", 100.0),
    ("铁矿石", 100.0),
    ("I", 100.0),
    ("焦炭", 100.0),
    ("J", 100.0),
    ("焦煤", 60.0),
    ("JM", 60.0),
    ("硅铁", 5.0),
    ("SF", 5.0),
    ("锰硅", 5.0),
    ("SM", 5.0),
    ("不锈钢", 5.0),
    ("SS", 5.0),
    // 有色
    ("沪铜", 5.0),
    ("CU", 5.0),
    ("沪铝", 5.0),
    ("AL", 5.0),
    ("沪锌", 5.0),
    ("ZN", 5.0),
    ("沪铅", 5.0),
    ("PB", 5.0),
    ("沪镍", 1.0),
    ("NI", 1.0),
    ("沪锡", 1.0),
    ("SN", 1.0),
    ("氧化铝", 20.0),
    ("AO", 20.0),
    // 贵金属
    ("黄金", 1000.0),
    ("沪金", 1000.0),
    ("AU", 1000.0),
    ("白银", 15.0),
    ("沪银", 15.0),
    ("AG", 15.0),
    // 能源化工
    ("原油", 1000.0),
    ("SC", 1000.0),
    ("燃料油", 10.0),
    ("燃油", 10.0),
    ("FU", 10.0),
    ("低硫燃料油", 10.0),
    ("LU", 10.0),
    ("沥青", 10.0),
    ("BU", 10.0),
    ("液化石油气", 20.0),
    ("PG", 20.0),
    ("橡胶", 10.0),
    ("RU", 10.0),
    ("合成橡胶", 5.0),
    ("BR", 5.0),
    ("20号胶", 10.0),
    ("NR", 10.0),
    ("纸浆", 10.0),
    ("SP", 10.0),
    ("塑料", 5.0),
    ("L", 5.0),
    ("聚丙烯", 5.0),
    ("PP", 5.0),
    ("PVC", 5.0),
    ("V", 5.0),
    ("苯乙烯", 5.0),
    ("EB", 5.0),
    ("乙二醇", 10.0),
    ("EG", 10.0),
    ("短纤", 5.0),
    ("PF", 5.0),
    ("PTA", 5.0),
    ("TA", 5.0),
    ("对二甲苯", 5.0),
    ("PX", 5.0),
    ("烧碱", 30.0),
    ("SH", 30.0),
    ("甲醇", 10.0),
    ("MA", 10.0),
    ("玻璃", 20.0),
    ("FG", 20.0),
    ("纯碱", 20.0),
    ("SA", 20.0),
    ("尿素", 20.0),
    ("UR", 20.0),
    // 农产品
    ("豆粕", 10.0),
    ("M", 10.0),
    ("豆油", 10.0),
    ("Y", 10.0),
    ("棕榈油", 10.0),
    ("P", 10.0),
    ("菜粕", 10.0),
    ("RM", 10.0),
    ("菜籽油", 10.0),
    ("菜油", 10.0),
    ("OI", 10.0),
    ("白糖", 10.0),
    ("SR", 10.0),
    ("棉花", 5.0),
    ("CF", 5.0),
    ("玉米", 10.0),
    ("C", 10.0),
    ("淀粉", 10.0),
    ("CS", 10.0),
    // 5 tonnes/lot, quoted in yuan/500 kg: one quoted price point is 10 yuan.
    ("鸡蛋", 10.0),
    ("JD", 10.0),
    ("生猪", 16.0),
    ("LH", 16.0),
    ("苹果", 10.0),
    ("AP", 10.0),
    ("红枣", 5.0),
    ("CJ", 5.0),
    ("花生", 5.0),
    ("PK", 5.0),
    // 新能源/集运
    ("工业硅", 5.0),
    ("SI", 5.0),
    ("碳酸锂", 1.0),
    ("LC", 1.0),
    ("集运指数", 50.0),
    ("集运欧线", 50.0),
    ("EC", 50.0),
    // 金融期货
    ("沪深300", 300.0),
    ("IF", 300.0),
    ("上证50", 300.0),
    ("IH", 300.0),
    ("中证500", 200.0),
    ("IC", 200.0),
    ("中证1000", 200.0),
    ("IM", 200.0),
    // 国债
    ("2年期国债", 20000.0),
    ("5年期国债", 10000.0),
    ("10年期国债", 10000.0),
    ("30年期国债", 10000.0),
    ("TS", 20000.0),
    ("TF", 10000.0),
    ("T", 10000.0),
    ("TL", 10000.0),
];

/// 品种默认乘数：优先按品种中文名匹配，其次按代码前缀（大写），未收录兜底 10.0。
pub fn default_multiplier(code: &str, variety: &str) -> f64 {
    if !variety.is_empty() {
        if let Some((_, mult)) = DEFAULT_MULTIPLIERS
            .iter()
            .find(|(name, _)| *name == variety)
        {
            return *mult;
        }
    }
    let prefix = code_prefix(code).to_ascii_uppercase();
    DEFAULT_MULTIPLIERS
        .iter()
        .find(|(name, _)| name.to_ascii_uppercase() == prefix)
        .map(|(_, mult)| *mult)
        .unwrap_or(10.0)
}

/// 获取品种乘数
pub fn effective_multiplier(code: &str, variety: &str) -> f64 {
    default_multiplier(code, variety)
}

/// Saved JD plans may contain the old tonnes-per-lot value (5), rather than
/// yuan per quoted point (10). Do not silently reinterpret that frozen plan.
pub fn stale_point_value(code: &str, multiplier: f64) -> bool {
    code_prefix(code).eq_ignore_ascii_case("JD")
        && (!multiplier.is_finite() || (multiplier - 10.0).abs() > 1e-7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_by_variety_and_prefix() {
        assert_eq!(default_tick("RB2501", "螺纹钢"), 1.0);
        assert_eq!(default_tick("AU0", ""), 0.02);
        assert_eq!(default_tick("CU0", "沪铜"), 10.0);
        assert_eq!(default_tick("I0", ""), 0.5);
        assert_eq!(default_tick("IF0", ""), 0.2);
        assert_eq!(default_tick("XX9999", "未知品种"), 1.0);
    }

    #[test]
    fn matches_multiplier_correctly() {
        assert_eq!(effective_multiplier("RB2501", "螺纹钢"), 10.0);
        assert_eq!(effective_multiplier("CF0", "棉花连续"), 5.0);
        assert_eq!(effective_multiplier("I0", "铁矿石"), 100.0);
        assert_eq!(effective_multiplier("AU0", "沪金"), 1000.0);
        assert_eq!(effective_multiplier("SA0", "纯碱"), 20.0);
        assert_eq!(effective_multiplier("IF0", ""), 300.0);
    }

    #[test]
    fn egg_quote_unit_is_not_the_contract_tonnage() {
        for code in ["JD0", "jd2701", "JD2612"] {
            assert_eq!(effective_multiplier(code, ""), 10.0);
            assert_eq!(effective_multiplier(code, "鸡蛋"), 10.0);
            // A 43-point gain on one lot is 430 yuan before fees.
            assert_eq!(43.0 * effective_multiplier(code, ""), 430.0);
            assert!(stale_point_value(code, 5.0));
            assert!(!stale_point_value(code, 10.0));
        }
    }

    #[test]
    fn effective_tick_prefers_explicit() {
        assert_eq!(effective_tick(2.0, "RB0", "螺纹钢"), 2.0);
        assert_eq!(effective_tick(0.0, "AU0", "黄金"), 0.02);
        assert_eq!(effective_tick(0.0, "RB0", ""), 1.0);
    }
}
