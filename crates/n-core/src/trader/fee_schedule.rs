//! Versioned, server-wide fee schedule.
//!
//! Fee profiles are no longer baked into each strategy revision as the only
//! source of truth: the server keeps an immutable version history in SQLite,
//! loads the active version into memory at startup, and applies updates to all
//! candidate instances in one client action.

use super::candidates::{FeeProfile, Fees, Parameters};
use crate::storage::{entities, repo};
use anyhow::{ensure, Context, Result};
use sea_orm::sea_query::OnConflict;
use sea_orm::{DatabaseConnection, EntityTrait, Set, TransactionTrait};
use serde::{Deserialize, Serialize};

/// `settings` key pointing at the active fee schedule version.
pub const ACTIVE_SETTING: &str = "fee_schedule_active";
pub const BUILTIN_SOURCE: &str = "builtin";

/// A validated fee schedule plus its provenance.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeeSchedule {
    pub fees: FeeProfile,
    pub source: Option<String>,
    pub created_at: i64,
}

impl FeeSchedule {
    pub fn version(&self) -> &str {
        &self.fees.id
    }

    pub fn builtin() -> Self {
        Self {
            fees: Parameters::reference_snapshot().fees,
            source: Some(BUILTIN_SOURCE.into()),
            created_at: chrono::Utc::now().timestamp(),
        }
    }
}

/// Version ids are persisted as keys and echoed into decision diagnostics, so
/// keep them short and URL/CLI friendly.
pub fn validate(fees: &FeeProfile) -> Result<()> {
    ensure!(!fees.id.trim().is_empty(), "费用表版本号不能为空");
    ensure!(fees.id.len() <= 160, "费用表版本号过长");
    ensure!(
        fees.id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "费用表版本号只能包含字母、数字、短横线、下划线和点"
    );
    ensure!(!fees.products.is_empty(), "费用表至少需要一个品种");
    ensure!(
        fees.products.keys().all(|code| {
            !code.is_empty()
                && code
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        }),
        "费用表品种代码必须使用大写字母/数字（如 PB、OI、FU2701）"
    );
    ensure!(fees.products.values().all(Fees::valid), "费用表存在无效费率");
    Ok(())
}

/// Load the active version; seed from the compiled reference when the database
/// has no schedule yet.
pub async fn load_active(db: &DatabaseConnection) -> Result<FeeSchedule> {
    if let Some(version) = repo::get_setting(db, ACTIVE_SETTING).await? {
        if let Some(row) = entities::fee_schedules::Entity::find_by_id(version.clone())
            .one(db)
            .await?
        {
            let fees: FeeProfile =
                serde_json::from_str(&row.payload).context("费用表版本内容损坏")?;
            validate(&fees)?;
            return Ok(FeeSchedule {
                fees,
                source: row.source,
                created_at: row.created_at,
            });
        }
    }
    let schedule = FeeSchedule::builtin();
    validate(&schedule.fees)?;
    persist(db, &schedule).await?;
    Ok(schedule)
}

/// Append a new immutable version and make it active. Re-using an existing
/// version id with a different payload is rejected so audit history stays
/// reproducible. Re-submitting the same version returns the stored metadata.
pub async fn persist(db: &DatabaseConnection, schedule: &FeeSchedule) -> Result<FeeSchedule> {
    validate(&schedule.fees)?;
    let payload = serde_json::to_string(&schedule.fees)?;
    let txn = db.begin().await?;
    let (source, created_at) =
        if let Some(existing) = entities::fee_schedules::Entity::find_by_id(schedule.version())
            .one(&txn)
            .await?
        {
            ensure!(
                existing.payload == payload,
                "费用表版本 {} 已存在且内容不同，请使用新的版本号",
                schedule.version()
            );
            (existing.source, existing.created_at)
        } else {
            entities::fee_schedules::Entity::insert(entities::fee_schedules::ActiveModel {
                version: Set(schedule.version().to_owned()),
                payload: Set(payload),
                source: Set(schedule.source.clone()),
                created_at: Set(schedule.created_at),
            })
            .exec(&txn)
            .await
            .context("写入费用表版本失败")?;
            (schedule.source.clone(), schedule.created_at)
        };
    entities::settings::Entity::insert(entities::settings::ActiveModel {
        key: Set(ACTIVE_SETTING.into()),
        value: Set(schedule.version().to_owned()),
    })
    .on_conflict(
        OnConflict::column(entities::settings::Column::Key)
            .update_column(entities::settings::Column::Value)
            .to_owned(),
    )
    .exec(&txn)
    .await
    .context("切换活动费用表失败")?;
    txn.commit().await?;
    Ok(FeeSchedule {
        fees: schedule.fees.clone(),
        source,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::connect;

    fn schedule(id: &str) -> FeeSchedule {
        let mut fees = Parameters::reference_snapshot().fees;
        fees.id = id.into();
        FeeSchedule {
            fees,
            source: Some("test".into()),
            created_at: 1,
        }
    }

    #[tokio::test]
    async fn active_schedule_is_seeded_persisted_and_immutable() {
        let db = connect(std::path::Path::new(":memory:")).await.unwrap();
        let seeded = load_active(&db).await.unwrap();
        assert_eq!(seeded.version(), Parameters::reference_snapshot().fees.id);
        assert_eq!(load_active(&db).await.unwrap().version(), seeded.version());

        let next = schedule("test-fee-v2");
        persist(&db, &next).await.unwrap();
        assert_eq!(load_active(&db).await.unwrap().version(), "test-fee-v2");

        let mut changed = schedule("test-fee-v2");
        changed
            .fees
            .products
            .get_mut("PB")
            .expect("参考费用表包含 PB")
            .open
            .as_mut()
            .expect("PB 有开仓费率")
            .fixed_yuan_per_lot += 1.0;
        assert!(persist(&db, &changed).await.is_err());
        assert_eq!(load_active(&db).await.unwrap().version(), "test-fee-v2");
    }

    #[test]
    fn fee_schedule_validation_rejects_missing_or_unsafe_versions() {
        let mut fees = Parameters::reference_snapshot().fees;
        fees.id = "  ".into();
        assert!(validate(&fees).is_err());
        fees.id = "坏版本".into();
        assert!(validate(&fees).is_err());
        fees.id = "ok-version_1.2".into();
        assert!(validate(&fees).is_ok());
    }
}
