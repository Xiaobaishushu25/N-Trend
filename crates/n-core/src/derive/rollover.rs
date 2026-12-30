/// 已确认的换月：from_contract → to_contract。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloverRecord {
    pub symbol: String,
    pub ts: String,
    pub from_contract: String,
    pub to_contract: String,
    pub confirmed: bool,
}
