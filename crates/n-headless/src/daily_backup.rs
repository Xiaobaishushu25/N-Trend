//! Produce one verified SQLite snapshot per Shanghai afternoon, independent of PC uptime.
//! Only completed files are visible. Temporary generation never touches older archives.
use crate::state::ServerContext;
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDateTime, Utc};
use n_core::backup::{generate_database_snapshot, SnapshotResult};
use n_protocol::{BACKUP_KEEP, BACKUP_STAMP};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc, time::Duration};

pub(crate) fn local(now: DateTime<Utc>) -> NaiveDateTime {
    (now + chrono::Duration::hours(8)).naive_utc()
}

pub(crate) fn trading(now: DateTime<Utc>) -> bool {
    n_core::session::SessionCalendar::get("AU0").is_in_trading_time_naive(&local(now))
}

fn due(now: DateTime<Utc>, uptime: Duration) -> bool {
    uptime >= Duration::from_secs(180)
        && n_protocol::automatic_backup_window(now)
        && n_protocol::backup_transfer_window(now, true)
        && !trading(now)
}

pub(crate) fn spawn(ctx: &Arc<ServerContext>) {
    let weak = Arc::downgrade(ctx);
    tokio::spawn(async move {
        let mut completed = None;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let Some(ctx) = weak.upgrade() else { break };
            if ctx
                .is_shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            let now = Utc::now();
            let day = local(now).date();
            if completed == Some(day) || !due(now, ctx.start_time.elapsed()) {
                continue;
            }
            // Also serialize with manual generation and archive downloads.
            let Ok(permit) = ctx.backup_download.try_acquire() else {
                continue;
            };
            let result = ensure_daily(&ctx, now).await;
            drop(permit);
            match result {
                Ok(_) => completed = Some(day),
                Err(error) => {
                    tracing::warn!(%error, "每日数据库快照失败，五分钟后在维护窗口内重试");
                    drop(ctx);
                    tokio::time::sleep(Duration::from_secs(240)).await;
                }
            }
        }
    });
}

fn archives(root: &Path) -> Result<Vec<(NaiveDateTime, SnapshotResult)>> {
    let dir = root.join("backups_daily");
    let mut rows = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(rows),
        Err(e) => return Err(e.into()),
    };
    for item in entries {
        let item = item?;
        let name = item.file_name();
        let Some((stamp, sha)) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".sqlite.gz"))
            .and_then(|s| s.rsplit_once('-'))
        else {
            continue;
        };
        let Ok(time) = NaiveDateTime::parse_from_str(stamp, BACKUP_STAMP) else {
            continue;
        };
        if sha.len() != 64
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || !item.file_type()?.is_file()
        {
            continue;
        }
        rows.push((
            time,
            SnapshotResult {
                file_path: item.path(),
                sha256: sha.to_owned(),
                size_bytes: item.metadata()?.len(),
            },
        ));
    }
    rows.sort_unstable_by_key(|(time, _)| std::cmp::Reverse(*time));
    Ok(rows)
}

pub(crate) async fn ensure_daily(
    ctx: &ServerContext,
    now: DateTime<Utc>,
) -> Result<SnapshotResult> {
    let time = local(now);
    let root = ctx.data_dir.clone();
    let (existing, invalid) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut invalid = Vec::new();
        // On restart verify the published bytes, not just the filename.
        for (stamp, snapshot) in archives(&root)? {
            if stamp.date() != time.date() {
                continue;
            }
            let mut hash = Sha256::new();
            std::io::copy(&mut std::fs::File::open(&snapshot.file_path)?, &mut hash)?;
            if format!("{:x}", hash.finalize()) == snapshot.sha256 {
                return Ok((Some(snapshot), invalid));
            }
            tracing::warn!(%stamp, "已有每日快照校验失败，重新生成");
            invalid.push(snapshot.file_path);
        }
        Ok((None, invalid))
    })
    .await??;
    if let Some(snapshot) = existing {
        return Ok(snapshot);
    }

    let dir = ctx.data_dir.join("backups_daily");
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&dir)?;
    let mut snapshot =
        generate_database_snapshot(&ctx.db, &ctx.data_dir, &dir.join("staging")).await?;
    let path = dir.join(format!(
        "{}-{}.sqlite.gz",
        time.format(BACKUP_STAMP),
        snapshot.sha256
    ));
    tokio::fs::rename(&snapshot.file_path, &path)
        .await
        .context("发布每日快照失败")?;
    snapshot.file_path = path;
    tracing::info!(%time, bytes=snapshot.size_bytes, "每日数据库快照已保存");
    // A failed copy must not occupy a retention slot or be offered for catch-up.
    for bad in invalid {
        if bad != snapshot.file_path {
            tokio::fs::remove_file(bad).await?;
        }
    }
    for (_, old) in archives(&ctx.data_dir)?.into_iter().skip(BACKUP_KEEP) {
        if let Err(error) = tokio::fs::remove_file(old.file_path).await {
            tracing::warn!(%error, "过期每日快照清理失败");
        }
    }
    Ok(snapshot)
}

/// Prefer the latest missing backup. Never send a file that PC retention
/// would immediately discard. Legacy clients can only label today's copy.
pub(crate) fn pending(
    root: &Path,
    now: DateTime<Utc>,
    known: Option<&str>,
) -> Result<Option<(String, SnapshotResult)>> {
    let mut have: Vec<_> = known
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| NaiveDateTime::parse_from_str(s, BACKUP_STAMP).ok())
        .collect();
    have.sort_unstable();
    have.dedup();
    for (stamp, snapshot) in archives(root)?.into_iter().take(BACKUP_KEEP) {
        if known.is_none() && stamp.date() != local(now).date() {
            continue;
        }
        if !have.contains(&stamp) && have.iter().filter(|&&t| t > stamp).count() < BACKUP_KEEP {
            return Ok(Some((stamp.format(BACKUP_STAMP).to_string(), snapshot)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn generation_waits_for_startup_and_skips_trading_and_late_starts() {
        let at = |h, m| Utc.with_ymd_and_hms(2026, 12, 21, h, m, 0).unwrap();
        let warm = Duration::from_secs(180);
        assert!(!due(at(8, 30), Duration::from_secs(179)));
        assert!(due(at(8, 30), warm));
        assert!(due(at(11, 19), warm));
        for time in [at(8, 29), at(11, 20), at(1, 30), at(4, 0), at(13, 30)] {
            assert!(!due(time, warm));
        }
    }
}
