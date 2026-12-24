//! Transport-only projections. The immutable published snapshot is shared by
//! REST and the delta publisher. Never prune the execution engine's records.
use anyhow::{ensure, Result};
use n_protocol::trader_stream::{SharedTraderSnapshot, TraderDelta};
use serde_json::{json, Value};

fn visible(row: &Value) -> bool {
    visible_state(row["state"].as_str())
}

fn visible_state(state: Option<&str>) -> bool {
    // Rejected rows are fetched separately for the historical rejection list.
    // Filled rows carry the origin for open managed positions.
    !matches!(
        state,
        Some("closed" | "expired" | "invalidated" | "canceled" | "rejected")
    )
}

// Read only the top-level state. Serde skips nested evidence without allocating
// a Value tree. Unknown or missing states stay visible as in the legacy view.
#[derive(serde::Deserialize, Default)]
struct ConditionHeader<'a> {
    #[serde(borrow)]
    state: Option<std::borrow::Cow<'a, str>>,
}

fn condition_header(raw: &serde_json::value::RawValue) -> ConditionHeader<'_> {
    serde_json::from_str(raw.get()).unwrap_or_default()
}

fn open(row: &Value) -> bool {
    row["is_closed"] == false && row["volume"].as_i64().is_some_and(|n| n > 0)
}

fn project_rows(key: &str, value: &Value) -> Value {
    match (key, value.as_array()) {
        ("conditions", Some(rows)) => {
            Value::Array(rows.iter().filter(|v| visible(v)).cloned().collect())
        }
        ("managed_positions", Some(rows)) => {
            Value::Array(rows.iter().filter(|v| open(v)).cloned().collect())
        }
        _ => value.clone(),
    }
}

pub fn live(mut snapshot: SharedTraderSnapshot) -> SharedTraderSnapshot {
    snapshot.remove_field("history");
    // Avoid materializing a full Value tree for every historical row on login.
    if let Some(rows) = snapshot.condition_rows() {
        let active = rows
            .iter()
            .filter(|(_, raw)| visible_state(condition_header(raw).state.as_deref()))
            .map(|(id, raw)| (id.clone(), raw.clone()))
            .collect();
        snapshot.insert_conditions(std::sync::Arc::new(active));
    } else if let Some(rows) = snapshot.get("conditions").and_then(Value::as_array) {
        snapshot.insert(
            "conditions",
            Value::Array(rows.iter().filter(|row| visible(row)).cloned().collect()),
        );
    }
    if let Some(rows) = snapshot.get("managed_positions").and_then(Value::as_array) {
        snapshot.insert(
            "managed_positions",
            Value::Array(rows.iter().filter(|row| open(row)).cloned().collect()),
        );
    }
    snapshot
}

pub fn project(delta: &TraderDelta, overview: bool) -> TraderDelta {
    let mut out = TraderDelta {
        stream_id: delta.stream_id.clone(),
        base_revision: delta.base_revision,
        revision: delta.revision,
        changes: Default::default(),
        conditions_patch: None,
    };
    for (key, value) in &delta.changes {
        if key == "history"
            || (overview
                && !matches!(
                    key.as_str(),
                    "health"
                        | "account"
                        | "broker_positions"
                        | "managed_positions"
                        | "position_quotes"
                        | "statistics"
                        | "bridge_online"
                        | "paused"
                        | "execution_error"
                        | "strategy"
                ))
        {
            continue;
        }
        let mut value = project_rows(key, value);
        if overview {
            if key == "strategy" {
                if let Some(obj) = value.as_object_mut() {
                    obj.retain(|k, _| {
                        matches!(k.as_str(), "strategy_id" | "code_version" | "revision")
                    });
                }
            }
            if key == "managed_positions" {
                for position in value.as_array_mut().into_iter().flatten() {
                    if let Some(obj) = position.as_object_mut() {
                        obj.retain(|k, _| {
                            matches!(
                                k.as_str(),
                                "id" | "instrument_id"
                                    | "symbol"
                                    | "direction"
                                    | "volume"
                                    | "fill_price"
                                    | "initial_stop_price"
                                    | "current_stop_price"
                                    | "target_price"
                                    | "risk"
                                    | "is_closed"
                            )
                        });
                    }
                }
            }
        }
        out.changes.insert(key.clone(), value);
    }
    if !overview {
        if let Some(mut patch) = delta.conditions_patch.clone() {
            // Moving out of the live set is a deletion, not a silently lost update.
            patch.upsert.retain(|row| {
                if visible(row) {
                    return true;
                }
                if let Some(id) = row["id"].as_str() {
                    patch.remove.push(id.to_owned());
                }
                false
            });
            out.conditions_patch = Some(patch);
        }
    }
    // Empty changes still advance the cursor for summary-only subscribers.
    out
}

#[derive(serde::Deserialize, Default)]
pub struct ArchiveQuery {
    pub kind: String,
    pub page: Option<usize>,
    pub page_size: Option<usize>,
    pub version: Option<String>,
    pub indices: Option<String>,
}

fn linked(snapshot: &SharedTraderSnapshot, trade: &Value) -> Option<Value> {
    let raw = snapshot
        .condition_rows()?
        .get(trade["condition_order_id"].as_str()?)?;
    serde_json::from_str(raw.get()).ok()
}

fn index_row(snapshot: &SharedTraderSnapshot, trade: &Value, index: usize) -> Value {
    let mut row = json!({"_index":index});
    for key in [
        "id",
        "condition_order_id",
        "strategy_id",
        "strategy_version",
        "symbol",
        "instrument_id",
        "direction",
        "volume",
        "open_ts",
        "exit_ts",
        "exit_reason",
        "realized_pnl_pts",
        "realized_pnl_amount",
        "fee_reconciliation",
        "execution_assessment",
    ] {
        if let Some(value) = trade.get(key) {
            row[key] = value.clone();
        }
    }
    if row["strategy_id"].as_str().unwrap_or("").is_empty()
        || row["strategy_version"].as_str().unwrap_or("").is_empty()
    {
        if let Some(condition) = linked(snapshot, trade) {
            let def = &condition["frozen"]["definition"];
            let origin = condition["strategy_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
                && condition["strategy_version"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty());
            row["strategy_id"] = if origin {
                &condition["strategy_id"]
            } else {
                &def["strategy_id"]
            }
            .clone();
            row["strategy_version"] = if origin {
                &condition["strategy_version"]
            } else {
                &def["revision"]
            }
            .clone();
        }
    }
    row
}

pub fn archive(snapshot: &SharedTraderSnapshot, q: ArchiveQuery) -> Result<Value> {
    let size = q.page_size.unwrap_or(100).clamp(1, 250);
    let start = q.page.unwrap_or(1).saturating_sub(1).saturating_mul(size);
    let version = snapshot
        .get(if q.kind == "rejected" {
            "rejected_version"
        } else {
            "history_version"
        })
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut conditions = Vec::<Value>::new();
    let (total, items): (usize, Vec<Value>) = match q.kind.as_str() {
        "index" | "history" => {
            ensure!(
                !version.is_empty() && q.version.as_deref() == Some(version),
                "流水已更新，请重新同步"
            );
            let rows = snapshot
                .get("history")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow::anyhow!("流水未就绪"))?;
            let items = if q.kind == "index" {
                rows.iter()
                    .enumerate()
                    .skip(start)
                    .take(size)
                    .map(|(i, t)| index_row(snapshot, t, i))
                    .collect()
            } else {
                // Client sorts and filters its lightweight index, then asks for
                // only the visible page, pinned to that exact immutable version.
                let mut result = Vec::new();
                for raw in q.indices.as_deref().unwrap_or("").split(',') {
                    ensure!(result.len() < 100, "单页最多100条明细");
                    let i = raw.parse::<usize>()?;
                    let row = rows.get(i).ok_or_else(|| anyhow::anyhow!("无效流水索引"))?;
                    if let Some(c) = linked(snapshot, row) {
                        conditions.push(c);
                    }
                    result.push(row.clone());
                }
                result
            };
            (rows.len(), items)
        }
        "closed_ids" => {
            let ids = snapshot
                .get("managed_positions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| p["is_closed"] == true || p["volume"] == 0)
                .filter_map(|p| p.get("id"));
            (
                ids.clone().count(),
                ids.skip(start).take(size).cloned().collect(),
            )
        }
        "positions" => {
            let rows = snapshot
                .get("managed_positions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| !open(p));
            (
                rows.clone().count(),
                rows.skip(start).take(size).cloned().collect(),
            )
        }
        "conditions" | "rejected" => {
            let rejected = q.kind == "rejected";
            if rejected {
                ensure!(
                    !version.is_empty() && q.version.as_deref() == Some(version),
                    "拒单记录已更新"
                );
            }
            let mut total = 0;
            let mut page = Vec::new();
            for raw in snapshot
                .condition_rows()
                .into_iter()
                .flat_map(|r| r.values())
            {
                let header = condition_header(raw);
                let state = header.state.as_deref();
                if !visible_state(state) && (!rejected || state == Some("rejected")) {
                    if total >= start && page.len() < size {
                        page.push(serde_json::from_str::<Value>(raw.get())?);
                    }
                    total += 1;
                }
            }
            (total, page)
        }
        _ => anyhow::bail!("无效归档类型"),
    };
    Ok(json!({"version":version,"items":items,"conditions":conditions,"total":total}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use n_protocol::trader_stream::{ConditionRows, ConditionsPatch};
    use std::sync::Arc;

    #[test]
    fn raw_live_rows_match_legacy_and_archive_only_materializes_requested_page() {
        let rows = [
            "working",
            "closed",
            "filled",
            "rejected",
            "expired",
            "rejected",
            "invalidated",
            "canceled",
            "unknown",
        ]
        .into_iter()
        .enumerate()
        .map(|(id, state)| {
            json!({
                "id": id.to_string(), "state": state, "frozen":{"state":"closed","price":1.125}
            })
        })
        .chain([json!({"id":"9"}), json!({"id":"a","state":null})])
        .collect::<Vec<_>>();
        let legacy = SharedTraderSnapshot::from_value(json!({"conditions":rows}));
        let mut snapshot = SharedTraderSnapshot::from_value(json!({"rejected_version":"v"}));
        let raw: ConditionRows = rows
            .iter()
            .map(|row| {
                (
                    row["id"].as_str().unwrap().to_owned(),
                    Arc::from(serde_json::value::to_raw_value(row).unwrap()),
                )
            })
            .collect();
        snapshot.insert_conditions(Arc::new(raw));
        let active = live(snapshot.clone());
        assert!(Arc::ptr_eq(
            &active.condition_rows().unwrap()["2"],
            &snapshot.condition_rows().unwrap()["2"]
        ));
        assert_eq!(
            serde_json::to_value(active).unwrap()["conditions"],
            serde_json::to_value(live(legacy)).unwrap()["conditions"]
        );
        for (kind, total, expected) in [("conditions", 6, 3), ("rejected", 2, 5)] {
            let page = archive(
                &snapshot,
                ArchiveQuery {
                    kind: kind.into(),
                    page: Some(2),
                    page_size: Some(1),
                    version: Some("v".into()),
                    indices: None,
                },
            )
            .unwrap();
            assert_eq!(page["total"], total);
            assert_eq!(page["items"], json!([rows[expected]]));
        }
    }

    #[test]
    fn transition_to_terminal_removes_live_row_without_losing_revision() {
        let delta = TraderDelta {
            stream_id: "s".into(),
            base_revision: 1,
            revision: 2,
            changes: Default::default(),
            conditions_patch: Some(ConditionsPatch {
                upsert: vec![
                    json!({"id":"x","state":"expired"}),
                    json!({"id":"y","state":"waiting_confirm"}),
                ],
                remove: vec!["z".into()],
            }),
        };
        let patch = project(&delta, false).conditions_patch.unwrap();
        assert_eq!(patch.upsert.len(), 1);
        assert_eq!(patch.remove, ["z", "x"]);
        let overview = project(&delta, true);
        assert_eq!(overview.revision, 2);
        assert!(overview.conditions_patch.is_none() && overview.changes.is_empty());
    }

    #[test]
    fn archive_pages_preserve_origin_filtering_and_reject_mixed_versions() {
        let mut snapshot = SharedTraderSnapshot::from_value(json!({
            "history_version":"v1",
            "history":[{"id":"a","condition_order_id":"c","signal_evidence":{"id":15}},{"id":"b","condition_order_id":"b"}],
            "managed_positions":[{"id":"x","is_closed":true,"volume":0},{"id":"y","is_closed":false,"volume":3}]
        }));
        let mut conditions = ConditionRows::new();
        for (id, state) in [("c", "closed"), ("b", "working")] {
            conditions.insert(id.into(),Arc::from(serde_json::value::to_raw_value(&json!({
                "id":id,"state":state,"frozen":{"definition":{"strategy_id":"p3","revision":"2"}}
            })).unwrap()));
        }
        snapshot.insert_conditions(Arc::new(conditions));
        let view = serde_json::to_value(live(snapshot.clone())).unwrap();
        assert!(view.get("history").is_none());
        assert_eq!(view["managed_positions"].as_array().unwrap().len(), 1);
        assert_eq!(view["conditions"].as_array().unwrap().len(), 1);
        let query = |kind: &str| ArchiveQuery {
            kind: kind.into(),
            version: Some("v1".into()),
            page_size: Some(1),
            ..Default::default()
        };
        let page = archive(&snapshot, query("index")).unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["items"][0]["strategy_version"], "2");
        assert!(page["items"][0].get("signal_evidence").is_none());
        let second = archive(
            &snapshot,
            ArchiveQuery {
                page: Some(2),
                ..query("index")
            },
        )
        .unwrap();
        assert_eq!(second["items"][0]["_index"], 1);
        let page = archive(
            &snapshot,
            ArchiveQuery {
                indices: Some("1,0".into()),
                ..query("history")
            },
        )
        .unwrap();
        assert_eq!(page["items"][1]["signal_evidence"]["id"], 15);
        assert_eq!(page["conditions"][1]["id"], "c");
        assert_eq!(
            archive(&snapshot, query("closed_ids")).unwrap()["items"],
            json!(["x"])
        );
        assert_eq!(
            archive(&snapshot, query("conditions")).unwrap()["items"][0]["id"],
            "c"
        );
        assert_eq!(
            archive(&snapshot, query("positions")).unwrap()["items"][0]["id"],
            "x"
        );
        assert!(archive(
            &snapshot,
            ArchiveQuery {
                version: Some("v2".into()),
                ..query("index")
            }
        )
        .is_err());
        assert!(archive(
            &snapshot,
            ArchiveQuery {
                indices: Some("3".into()),
                ..query("history")
            }
        )
        .is_err());
    }
}
