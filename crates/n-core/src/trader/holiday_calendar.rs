//! Versioned, server-wide holiday calendar.
//!
//! Mirrors `fee_schedule`: immutable versions are persisted in SQLite, the
//! active version is loaded into memory at startup, and operators explicitly
//! apply updates to instances (never silently rewriting frozen calendars on
//! boot, and always keeping B5 pinned to its frozen schedule).

use super::candidates::{validate_holiday_calendar, HolidayCalendar, Parameters};
use crate::storage::{entities, repo};
use anyhow::{ensure, Context, Result};
use sea_orm::sea_query::OnConflict;
use sea_orm::{DatabaseConnection, EntityTrait, Set, TransactionTrait};
use serde::{Deserialize, Serialize};

/// `settings` key pointing at the active holiday calendar version.
pub const ACTIVE_SETTING: &str = "holiday_calendar_active";
pub const BUILTIN_SOURCE: &str = "builtin";

/// A validated holiday calendar plus its provenance.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HolidayCalendarRecord {
    pub calendar: HolidayCalendar,
    pub source: Option<String>,
    pub created_at: i64,
}

impl HolidayCalendarRecord {
    pub fn version(&self) -> &str {
        &self.calendar.id
    }

    pub fn builtin() -> Self {
        Self {
            calendar: Parameters::reference_snapshot().calendar,
            source: Some(BUILTIN_SOURCE.into()),
            created_at: chrono::Utc::now().timestamp(),
        }
    }
}

/// Keep version ids URL/CLI friendly and safe as immutable primary keys.
pub fn validate(calendar: &HolidayCalendar) -> Result<()> {
    ensure!(!calendar.id.trim().is_empty(), "交易日历版本号不能为空");
    ensure!(calendar.id.len() <= 160, "交易日历版本号过长");
    ensure!(
        calendar
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "交易日历版本号只能包含字母、数字、短横线、下划线和点"
    );
    ensure!(
        !calendar.id.starts_with("p3-10m-"),
        "全局交易日历版本号请勿使用 p3-10m- 前缀（P3 策略刷新时会自动派生）"
    );
    validate_holiday_calendar(calendar)
}

/// Load the active version; seed from the compiled reference when the database
/// has no holiday calendar yet.
pub async fn load_active(db: &DatabaseConnection) -> Result<HolidayCalendarRecord> {
    if let Some(version) = repo::get_setting(db, ACTIVE_SETTING).await? {
        if let Some(row) = entities::holiday_calendars::Entity::find_by_id(version.clone())
            .one(db)
            .await?
        {
            let calendar: HolidayCalendar =
                serde_json::from_str(&row.payload).context("交易日历版本内容损坏")?;
            validate(&calendar)?;
            return Ok(HolidayCalendarRecord {
                calendar,
                source: row.source,
                created_at: row.created_at,
            });
        }
    }
    let record = HolidayCalendarRecord::builtin();
    validate(&record.calendar)?;
    persist(db, &record).await?;
    Ok(record)
}

/// Append a new immutable version and make it active. Re-using an existing
/// version id with a different payload is rejected so audit history stays
/// reproducible.
pub async fn persist(
    db: &DatabaseConnection,
    record: &HolidayCalendarRecord,
) -> Result<HolidayCalendarRecord> {
    validate(&record.calendar)?;
    let payload = serde_json::to_string(&record.calendar)?;
    let txn = db.begin().await?;
    let (source, created_at) = if let Some(existing) =
        entities::holiday_calendars::Entity::find_by_id(record.version())
            .one(&txn)
            .await?
    {
        ensure!(
            existing.payload == payload,
            "交易日历版本 {} 已存在且内容不同，请使用新的版本号",
            record.version()
        );
        (existing.source, existing.created_at)
    } else {
        entities::holiday_calendars::Entity::insert(entities::holiday_calendars::ActiveModel {
            version: Set(record.version().to_owned()),
            payload: Set(payload),
            source: Set(record.source.clone()),
            created_at: Set(record.created_at),
        })
        .exec(&txn)
        .await
        .context("写入交易日历版本失败")?;
        (record.source.clone(), record.created_at)
    };
    entities::settings::Entity::insert(entities::settings::ActiveModel {
        key: Set(ACTIVE_SETTING.into()),
        value: Set(record.version().to_owned()),
    })
    .on_conflict(
        OnConflict::column(entities::settings::Column::Key)
            .update_column(entities::settings::Column::Value)
            .to_owned(),
    )
    .exec(&txn)
    .await
    .context("切换活动交易日历失败")?;
    txn.commit().await?;
    Ok(HolidayCalendarRecord {
        calendar: record.calendar.clone(),
        source,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::connect;
    use crate::trader::b5;
    use crate::trader::candidates::{
        derive_calendar_for_strategy, p3, replace_calendar_profile, CalendarProfileOutcome,
        HolidayWindow,
    };

    fn record(id: &str) -> HolidayCalendarRecord {
        let mut calendar = Parameters::reference_snapshot().calendar;
        calendar.id = id.into();
        HolidayCalendarRecord {
            calendar,
            source: Some("test".into()),
            created_at: 1,
        }
    }

    #[tokio::test]
    async fn active_calendar_is_seeded_persisted_and_immutable() {
        let db = connect(std::path::Path::new(":memory:")).await.unwrap();
        let seeded = load_active(&db).await.unwrap();
        assert_eq!(
            seeded.version(),
            Parameters::reference_snapshot().calendar.id
        );
        assert_eq!(load_active(&db).await.unwrap().version(), seeded.version());

        let next = record("test-holiday-2027-v2");
        persist(&db, &next).await.unwrap();
        assert_eq!(
            load_active(&db).await.unwrap().version(),
            "test-holiday-2027-v2"
        );

        let mut changed = record("test-holiday-2027-v2");
        changed.calendar.coverage_end = "2028-01-01 15:00:00".into();
        assert!(persist(&db, &changed).await.is_err());
        assert_eq!(
            load_active(&db).await.unwrap().version(),
            "test-holiday-2027-v2"
        );
    }

    #[test]
    fn calendar_validation_rejects_bad_ids_prefixes_and_windows() {
        let mut cal = Parameters::reference_snapshot().calendar;
        cal.id = " ".into();
        assert!(validate(&cal).is_err());
        cal.id = "p3-10m-holiday-v1".into();
        assert!(validate(&cal).is_err());
        cal.id = "中文版本".into();
        assert!(validate(&cal).is_err());
        cal.id = "ok-holiday_2027.v1".into();
        assert!(validate(&cal).is_ok());

        cal.windows.push(HolidayWindow {
            name: "bad".into(),
            block_from: "2027-01-01 14:00:00".into(),
            flat_at: "2027-01-01 14:00:00".into(),
            last_close: "2027-01-01 15:00:00".into(),
            reopen: "2027-01-02 09:00:00".into(),
        });
        assert!(validate(&cal).is_err());
    }

    #[test]
    fn replace_calendar_preserves_custom_p3_params_derives_cutoff_and_protects_b5() {
        let mut base = Parameters::reference_snapshot().calendar;
        base.id = "holiday-windows-2026-2027-v9".into();

        // P3 V6 custom params (max_lots=1, min_net_rr=0.6) stay untouched
        let mut p3_params = p3::P3Parameters::reference_snapshot();
        p3_params.max_lots = 1;
        p3_params.min_net_rr = 0.6;
        p3_params.calendar.id = "p3-10m-old".into();
        let p3_def = p3::definition_v6(p3_params);
        match replace_calendar_profile(&p3_def, &base).unwrap() {
            CalendarProfileOutcome::Replaced(rep) => {
                assert!(rep.changed);
                assert_eq!(rep.previous_calendar_version.as_deref(), Some("p3-10m-old"));
                assert_eq!(rep.calendar_version, "p3-10m-holiday-windows-2026-2027-v9");
                assert_eq!(rep.definition.parameters["max_lots"], 1);
                assert_eq!(rep.definition.parameters["min_net_rr"], 0.6);
                let derived = derive_calendar_for_strategy(p3::ID, &base);
                assert_eq!(
                    rep.definition.parameters["calendar"]["windows"][0]["block_from"],
                    derived.windows[0].block_from
                );
                assert_eq!(
                    rep.definition.parameters["calendar"]["windows"][0]["flat_at"],
                    derived.windows[0].flat_at
                );
                assert_ne!(
                    rep.definition.parameters["calendar"]["windows"][0]["block_from"],
                    base.windows[0].block_from
                );
            }
            other => panic!("expected Replaced, got {other:?}"),
        }

        // B5 stays explicitly frozen
        let b5_def = b5::definition();
        assert!(matches!(
            replace_calendar_profile(&b5_def, &base).unwrap(),
            CalendarProfileOutcome::Frozen { .. }
        ));
    }
}
