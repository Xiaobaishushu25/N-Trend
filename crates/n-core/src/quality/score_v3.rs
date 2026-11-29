//! Frozen research formulas over stored warning-time quality features.
use super::{hash, research::write_json, up, weighted, Rules, SignalQualityDto, FEATURE_VERSION};
use anyhow::{ensure, Context, Result};
use chrono::NaiveDateTime;
use n_protocol::quality::V3ScoreDto;
use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{BufWriter, Write},
    path::Path,
};

#[derive(Serialize)]
struct Profile {
    version: &'static str,
    factors: [&'static str; 4],
    warning_ma_atr_bounds: [f64; 2],
    v3_clean_weights: [f64; 4],
    v3_equal_weights: [f64; 4],
    v3_two_factor_weights: [f64; 4],
}

const PROFILE: Profile = Profile {
    version: "quality-v3-clean-research-01",
    factors: [
        "trend_score",
        "warning_ma_score",
        "B_part_1_score",
        "B_part_3_score",
    ],
    warning_ma_atr_bounds: [-0.5, 1.5],
    v3_clean_weights: [0.25, 0.25, 0.30, 0.20],
    v3_equal_weights: [0.25; 4],
    v3_two_factor_weights: [0., 0.5, 0.5, 0.],
};

pub(crate) fn score(quality: &SignalQualityDto) -> V3ScoreDto {
    let valid_score = |value: Option<f64>| {
        value
            .filter(|x| (-1e-9..=100. + 1e-9).contains(x))
            .map(|x| x.clamp(0., 100.))
    };
    let feature = |name: &str| quality.features.get(name).copied().flatten();
    let factor_scores = if quality.status == "ok" {
        [
            valid_score(quality.trend_score),
            feature("warning_close_ma_atr")
                .filter(|x| x.is_finite())
                .map(|x| 100. * up(x, PROFILE.warning_ma_atr_bounds)),
            valid_score(feature("B_part_1_score")),
            valid_score(feature("B_part_3_score")),
        ]
    } else {
        [None; 4]
    };
    let combine = |weights: &[f64; 4]| {
        let mut values = [0.; 4];
        for ((value, score), weight) in values.iter_mut().zip(factor_scores).zip(weights) {
            if *weight > 0. {
                *value = score?;
            }
        }
        Some(weighted(&values, weights).clamp(0., 100.))
    };
    V3ScoreDto {
        version: PROFILE.version.into(),
        v3_clean: combine(&PROFILE.v3_clean_weights),
        v3_equal: combine(&PROFILE.v3_equal_weights),
        v3_two_factor: combine(&PROFILE.v3_two_factor_weights),
        factor_scores,
        b_decay_observed: quality
            .features
            .get("b_decay")
            .map(|value| value.is_some_and(f64::is_finite)),
    }
}

pub(super) fn export(
    source: &Path,
    out: &Path,
    since: Option<&str>,
    include_recomputed: bool,
) -> Result<()> {
    if let Some(since) = since {
        let format = "%Y-%m-%d %H:%M:%S";
        let parsed = NaiveDateTime::parse_from_str(since, format)
            .context("--since must be YYYY-MM-DD HH:MM:SS in the warning timestamp timezone")?;
        ensure!(
            parsed.format(format).to_string() == since,
            "invalid --since format"
        );
    }
    let source = source.canonicalize().context("locate scoring snapshot")?;
    let mut db = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let snapshot = db.transaction()?;
    let has_table = |name: &str| -> rusqlite::Result<bool> {
        snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [name],
            |row| row.get(0),
        )
    };
    let (legacy_source, legacy_column, legacy_join) = if has_table("pattern_events")? {
        (
            Some("pattern_events"),
            "legacy.entry_score",
            "LEFT JOIN pattern_events legacy ON legacy.id=s.event_id AND legacy.warning_ts=s.warning_ts",
        )
    } else if has_table("review_current")? && has_table("review_results")? {
        (
            Some("review_current"),
            "legacy.old",
            "LEFT JOIN review_current rc ON rc.event_id=s.event_id
             LEFT JOIN review_results legacy ON legacy.result_version=rc.result_version
                AND legacy.event_id=s.event_id AND legacy.warning_ts=s.warning_ts",
        )
    } else {
        (None, "NULL", "")
    };
    let rules = Rules::default();
    let parameter_hash = rules.hash();
    let sql = format!(
        "WITH candidates AS (
            SELECT *, row_number() OVER (
                PARTITION BY generation, event_key
                ORDER BY CASE origin WHEN 'live_frozen' THEN 0 ELSE 1 END,
                    CASE WHEN origin='live_frozen' THEN id END ASC, id DESC
            ) AS priority
            FROM signal_quality_evaluations
            WHERE feature_version=?1 AND rules_version=?2 AND parameter_hash=?3
                AND (?4 IS NULL OR warning_ts>=?4)
                AND (origin='live_frozen' OR (?5 AND origin='historical_recompute'))
        )
        SELECT s.id, s.generation, s.created_at, s.evaluation_json, {legacy_column}
        FROM candidates s {legacy_join}
        WHERE s.priority=1
        ORDER BY s.warning_ts, s.generation, s.event_key"
    );
    let mut stmt = snapshot
        .prepare(&sql)
        .context("read stored quality evaluations")?;
    let mut rows = stmt.query(params![
        FEATURE_VERSION,
        rules.version,
        parameter_hash,
        since,
        include_recomputed
    ])?;
    let mut output = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(out.join("scores.jsonl"))?,
    );
    let mut origin_counts = BTreeMap::new();
    let mut status_counts = BTreeMap::new();
    let mut complete = 0;
    let mut two_factor = 0;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let raw: String = row.get(3)?;
        let quality: SignalQualityDto = serde_json::from_str(&raw)
            .with_context(|| format!("invalid quality evaluation JSON at row {id}"))?;
        let scores = match &quality.v3 {
            Some(frozen) if frozen.version == PROFILE.version => frozen.clone(),
            _ => score(&quality),
        };
        complete += usize::from(scores.v3_clean.is_some());
        two_factor += usize::from(scores.v3_two_factor.is_some());
        *origin_counts
            .entry(quality.origin.clone())
            .or_insert(0usize) += 1;
        *status_counts
            .entry(quality.status.clone())
            .or_insert(0usize) += 1;
        serde_json::to_writer(
            &mut output,
            &json!({
                "event_id": quality.event_id,
                "event_key": quality.event_key,
                "warning_ts": quality.warning_ts,
                "generation": row.get::<_, String>(1)?,
                "source_quality_id": id,
                "source_quality_created_at": row.get::<_, String>(2)?,
                "source_input_hash": quality.input_hash,
                "source_origin": quality.origin,
                "source_status": quality.status,
                "old": row.get::<_, Option<f64>>(4)?,
                "morphology_v1": quality.morphology_score,
                "quality_v1": quality.quality_score,
                "scores": scores,
            }),
        )?;
        output.write_all(b"\n")?;
    }
    output.flush()?;
    write_json(
        &out.join("manifest.json"),
        &json!({
            "schema": "quality-v3-research-export-1",
            "profile": PROFILE,
            "profile_sha256": hash(&serde_json::to_vec(&PROFILE)?),
            "source": source,
            "source_feature_version": FEATURE_VERSION,
            "source_rules_version": rules.version,
            "source_parameter_hash": parameter_hash,
            "legacy_score_source": legacy_source,
            "since_warning_ts_inclusive": since,
            "include_recomputed": include_recomputed,
            "records": origin_counts.values().sum::<usize>(),
            "counts_by_origin": origin_counts,
            "counts_by_source_status": status_counts,
            "records_with_v3_clean_and_equal": complete,
            "records_with_v3_two_factor": two_factor,
        }),
    )?;
    println!(
        "V3 scores calculated for {complete} warnings; results: {}",
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v3_keeps_percent_scale_and_rust_decay_fallback() {
        let mut evaluation: SignalQualityDto = serde_json::from_value(json!({
            "event_id": 10, "event_key": "test", "warning_ts": "2026-11-30 14:45:00",
            "timeframe": "15m", "feature_version": FEATURE_VERSION,
            "rules_version": "quality-rules-v1", "parameter_hash": "test", "input_hash": "test",
            "origin": "live_frozen", "status": "ok", "trend_score": 80.0,
            "features": {"warning_close_ma_atr": 0.5, "B_part_1_score": 40.0,
                "B_part_3_score": 50.0, "b_decay": null},
            "contributions": [], "explanations": [], "flags": ["b_decay_unavailable"]
        }))
        .unwrap();
        let scores = score(&evaluation);
        assert_eq!(
            scores.factor_scores,
            [Some(80.), Some(50.), Some(40.), Some(50.)]
        );
        assert_eq!(scores.v3_clean, Some(54.5));
        assert_eq!(scores.v3_equal, Some(55.));
        assert_eq!(scores.v3_two_factor, Some(45.));
        assert_eq!(scores.b_decay_observed, Some(false));

        evaluation.features.remove("B_part_3_score");
        assert_eq!(score(&evaluation).v3_clean, None);
        assert_eq!(score(&evaluation).v3_equal, None);
        assert_eq!(score(&evaluation).v3_two_factor, Some(45.));

        evaluation.status = "missing_data".into();
        assert_eq!(score(&evaluation).v3_two_factor, None);
    }
}
