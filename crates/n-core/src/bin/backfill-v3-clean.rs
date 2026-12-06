//! 一次性回填：为存量 review_results.summary_json.scores 补上 v3_clean，
//! 并把 v3 分数写回 signal_quality_evaluations.evaluation_json。
//!
//! 用法：n-core backfill-v3-clean <db-path> [--apply] [--progress N]
//! 默认为 dry-run，只统计可回填数量；加 --apply 才写库。

use anyhow::{Context, Result};
use n_core::{quality, storage};
use n_protocol::quality::SignalQualityDto;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use serde_json::Value;
use std::{env, path::Path, process::ExitCode};

fn parse_args() -> Result<(String, bool, usize)> {
    let mut args = env::args().skip(1);
    let db = args
        .next()
        .context("usage: backfill-v3-clean <db-path> [--apply] [--progress N]")?;
    let mut apply = false;
    let mut progress = 500usize;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--apply" => apply = true,
            "--progress" => {
                let raw = args.next().context("--progress needs a number")?;
                progress = raw.parse().context("invalid --progress")?;
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    anyhow::ensure!(progress >= 1, "--progress must be >= 1");
    Ok((db, apply, progress))
}

fn statement(sql: &str) -> Statement {
    Statement::from_string(DatabaseBackend::Sqlite, sql.to_owned())
}

fn v3_clean(value: &Value) -> Option<f64> {
    value
        .get("scores")
        .and_then(|s| s.get("v3_clean"))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("backfill-v3-clean failed: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<String> {
    let (db_path, apply, progress) = parse_args()?;
    let db = storage::connect(Path::new(&db_path)).await?;

    let rows = db
        .query_all(statement(
            "SELECT result_version,event_id,summary_json FROM review_results ORDER BY result_version",
        ))
        .await?;

    let tx = db.begin().await?;
    let mut updated_summary = 0usize;
    let mut missing_quality = 0usize;
    let mut already = 0usize;
    let mut processed = 0usize;

    for row in &rows {
        let version: String = row.try_get("", "result_version")?;
        let event_id: i64 = row.try_get("", "event_id")?;
        let raw: String = row.try_get("", "summary_json")?;
        let mut summary: Value = serde_json::from_str(&raw)
            .with_context(|| format!("invalid summary_json for {version}"))?;
        if v3_clean(&summary).is_some() {
            already += 1;
            continue;
        }

        // 与读取端同优先级：live_frozen > review_recompute > 其他。
        let quality_row = tx
            .query_one(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "SELECT evaluation_json FROM signal_quality_evaluations WHERE event_id=? \
                 ORDER BY CASE origin WHEN 'live_frozen' THEN 0 WHEN 'review_recompute' THEN 1 ELSE 2 END, id DESC LIMIT 1",
                vec![event_id.into()],
            ))
            .await?;
        let Some(quality_raw) = quality_row
            .and_then(|r| r.try_get::<String>("", "evaluation_json").ok())
        else {
            missing_quality += 1;
            continue;
        };
        let mut evaluation: SignalQualityDto = match serde_json::from_str(&quality_raw) {
            Ok(q) => q,
            Err(_) => {
                missing_quality += 1;
                continue;
            }
        };
        // 即便库里已有 v3 也按当前冻结公式重算，保证口径一致。
        let v3 = quality::score_v3_clean(&evaluation);
        let Some(score) = v3.v3_clean.filter(|v| v.is_finite()) else {
            missing_quality += 1;
            continue;
        };
        if let Some(scores) = summary.get_mut("scores").and_then(|s| s.as_object_mut()) {
            scores.insert("v3_clean".into(), serde_json::json!(score));
        } else {
            missing_quality += 1;
            continue;
        }
        let new_summary = serde_json::to_string(&summary)?;
        evaluation.v3 = Some(v3);
        let new_evaluation = serde_json::to_string(&evaluation)?;

        if apply {
            tx.execute(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "UPDATE review_results SET summary_json=? WHERE result_version=?",
                vec![new_summary.clone().into(), version.clone().into()],
            ))
            .await?;
            // review_current 是查询入口，其 summary_json 由 trigger 在换版时同步；
            // 回填只改 review_results 不会触发，必须显式同步当前生效的那一行。
            tx.execute(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "UPDATE review_current SET summary_json=? WHERE result_version=?",
                vec![new_summary.into(), version.clone().into()],
            ))
            .await?;
            tx.execute(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "UPDATE signal_quality_evaluations SET evaluation_json=? WHERE event_id=? AND evaluation_json=?",
                vec![new_evaluation.into(), event_id.into(), quality_raw.into()],
            ))
            .await?;
        }
        updated_summary += 1;
        processed += 1;
        if processed % progress == 0 {
            println!("processed {processed} / {}", rows.len());
        }
    }

    if apply {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(format!(
        "backfill-v3-clean {} db={db_path} rows={} updated={} already={} missing_quality={}",
        if apply { "APPLIED" } else { "DRY-RUN" },
        rows.len(),
        updated_summary,
        already,
        missing_quality,
    ))
}
