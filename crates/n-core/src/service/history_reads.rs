use super::*;
use crate::storage::cache_revisions::{
    market_series_boundary, market_series_change_start, market_series_revisions, SeriesRevision,
    SeriesRevisions,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct BarHistoryStamp {
    series: SeriesRevision,
    raw: Option<SeriesRevision>,
    rollovers: i64,
    visible: Option<String>,
}

impl BarHistoryStamp {
    pub(super) fn new(revisions: SeriesRevisions, visible: Option<String>, uses_raw: bool) -> Self {
        Self {
            series: revisions.series,
            raw: uses_raw.then_some(revisions.raw),
            rollovers: revisions.rollovers,
            visible,
        }
    }

    pub(super) fn uses_raw(&self) -> bool {
        self.raw.is_some()
    }

    async fn patch_start(
        &self,
        previous: &Self,
        db: &impl ConnectionTrait,
        symbol: &str,
        timeframe: &str,
    ) -> Result<Option<String>> {
        if self.uses_raw() || previous.uses_raw() || self.rollovers != previous.rollovers {
            return Ok(None);
        }
        let (Some(current_visible), Some(previous_visible)) =
            (self.visible.as_deref(), previous.visible.as_deref())
        else {
            return Ok(None);
        };
        let boundary = current_visible.min(previous_visible);
        match self.series.revision.checked_sub(previous.series.revision) {
            Some(0) => Ok(Some(boundary.to_owned())),
            Some(_) => Ok(market_series_change_start(
                db,
                symbol,
                timeframe,
                previous.series.revision,
                self.series.revision,
            )
            .await?
            .map(|changed| boundary.min(changed.as_str()).to_owned())),
            None => Ok(None),
        }
    }
}

impl Services {
    /// Backing array bytes for raw, analysis and chart history. Excludes
    /// nested strings and older revisions. A busy cache is reported as None.
    pub fn history_buffer_bytes(&self) -> [Option<usize>; 3] {
        [
            self.raw_history.buffer_bytes(),
            self.analysis_history.buffer_bytes(),
            self.chart_history.buffer_bytes(),
        ]
    }

    // Only explicit offline datasets and individual contract codes use the
    // file-backed series. A missing live head must never expose continuous bars.
    pub(super) async fn actual_stamp(&self, symbol: &str) -> Result<Option<SeriesRevision>> {
        if !symbol.ends_with('0') || symbol.chars().filter(char::is_ascii_digit).count() != 1 {
            return Ok(None);
        }
        if let Some((contract, revision, _)) =
            crate::storage::actual::head(&self.chart_db, symbol).await?
        {
            return Ok(Some(SeriesRevision {
                revision: -revision,
                changed_at: contract,
            }));
        }
        if self.config.read().await.data_source.primary_source == "offline" {
            return Ok(None);
        }
        Ok(Some(SeriesRevision {
            revision: i64::MIN,
            changed_at: String::new(),
        }))
    }

    pub async fn shared_bars_for(&self, symbol: &str, timeframe: &str) -> Result<Arc<Vec<Bar>>> {
        let tf = Timeframe::parse(timeframe).ok_or_else(|| anyhow!("不支持的级别 {timeframe}"))?;
        let timeframe = tf.as_str();
        let started = Instant::now();
        let mut slot = self
            .analysis_history
            .lock((symbol.to_owned(), timeframe.to_owned()))
            .await;
        if let Some(series) = self.actual_stamp(symbol).await? {
            let stamp = BarHistoryStamp {
                series,
                raw: None,
                rollovers: 0,
                visible: None,
            };
            if let Some((prev, rows)) = slot.as_ref() {
                if *prev == stamp {
                    return Ok(rows.clone());
                }
            }
            let _read = self.history_reads.acquire().await?;
            let rows = match tf {
                Timeframe::M15 | Timeframe::M60 | Timeframe::M5 => {
                    crate::storage::actual::feed(
                        &self.chart_db,
                        symbol,
                        tf.minutes().unwrap(),
                        false,
                    )
                    .await?
                }
                _ => aggregate(
                    &crate::storage::actual::feed(&self.chart_db, symbol, 5, false).await?,
                    tf,
                ),
            };
            let mut bars: Vec<_> = rows.iter().filter_map(fetch_to_bar).collect();
            if let Some((_, revision, first)) =
                crate::storage::actual::head(&self.chart_db, symbol).await?
            {
                anyhow::ensure!(
                    stamp.series.revision == -revision,
                    "{symbol} 合约行情已更新，请重试"
                );
                if !first.is_empty() {
                    let marker = if tf == Timeframe::M5 {
                        (NaiveDateTime::parse_from_str(&first, "%Y-%m-%d %H:%M:%S")?
                            - ChronoDuration::minutes(10))
                        .to_string()
                    } else {
                        first
                    };
                    if let Some(bar) = bars.iter_mut().find(|b| bar_ts(b) >= marker) {
                        bar.rollover = true;
                    }
                }
            }
            let bars = Arc::new(bars);
            *slot = Some((stamp, bars.clone()));
            return Ok(bars);
        }
        if let Some((stamp, rows)) = slot.as_ref() {
            let current = market_series_boundary(&self.chart_db, symbol, timeframe).await?;
            if *stamp == BarHistoryStamp::new(current.versions, current.visible, stamp.uses_raw()) {
                return Ok(rows.clone());
            }
        }
        let _read = self.history_reads.acquire().await?;
        let conn = self.chart_db.begin().await?;
        let current = market_series_boundary(&conn, symbol, timeframe).await?;
        let cutoff = current.cutoff;
        let with_raw =
            BarHistoryStamp::new(current.versions.clone(), current.visible.clone(), true);
        let derived = BarHistoryStamp::new(current.versions, current.visible, false);
        if let Some((stamp, rows)) = slot.as_ref() {
            if *stamp == derived || *stamp == with_raw {
                conn.commit().await?;
                return Ok(rows.clone());
            }
        }

        let patch = if let Some((stamp, rows)) = slot.as_ref() {
            derived
                .patch_start(stamp, &conn, symbol, timeframe)
                .await?
                .map(|start| (rows, start))
        } else {
            None
        };
        let (mut bars, incremental) = if let Some((rows, start)) = patch {
            let start_dt = parse_dt(&start);
            match start_dt {
                Some(start_dt) if rows.windows(2).all(|pair| pair[0].dt < pair[1].dt) => {
                    let prefix = rows.partition_point(|bar| bar.dt < start_dt);
                    let tail =
                        repo::series_window(&conn, symbol, timeframe, &start, &cutoff).await?;
                    // Extending a full prefix Vec by even one new bar can double
                    // the allocation kept for the lifetime of this revision.
                    let mut bars = Vec::with_capacity(prefix + tail.len());
                    bars.extend_from_slice(&rows[..prefix]);
                    bars.extend(tail.iter().filter_map(model_to_bar));
                    (bars, true)
                }
                _ => (
                    read_derived(&conn, symbol, timeframe, &cutoff).await?,
                    false,
                ),
            }
        } else {
            (
                read_derived(&conn, symbol, timeframe, &cutoff).await?,
                false,
            )
        };
        let stamp = if bars.len() < ATR_PERIOD + 2 {
            let raw = repo::raw_klines(&conn, symbol).await?;
            let raw: Vec<_> = raw.iter().map(model_to_fetch).collect();
            let fallback: Vec<_> = aggregate(&raw, tf)
                .iter()
                .filter(|row| row.datetime <= cutoff)
                .filter_map(fetch_to_bar)
                .collect();
            if fallback.len() > bars.len() {
                bars = fallback;
            }
            with_raw
        } else {
            derived
        };
        let rollovers = repo::symbol_rollovers(&conn, symbol).await?;
        conn.commit().await?;
        // A correction can move the rollover marker to a different bar.
        for bar in &mut bars {
            bar.rollover = false;
        }
        mark_rollover_bars(&mut bars, &rollovers, timeframe);
        let bars = Arc::new(bars);
        if started.elapsed() >= Duration::from_millis(500) {
            tracing::info!(target: "scan_perf", symbol, timeframe, incremental, rows = bars.len(),
                total_ms = started.elapsed().as_millis(), "后台分析历史读取较慢");
        }
        *slot = Some((stamp, bars.clone()));
        Ok(bars)
    }

    pub async fn shared_raw_for(&self, symbol: &str) -> Result<Arc<Vec<Kline>>> {
        let mut slot = self
            .raw_history
            .lock((symbol.to_owned(), "5m".into()))
            .await;
        if let Some(stamp) = self.actual_stamp(symbol).await? {
            if let Some((prev, rows)) = slot.as_ref() {
                if *prev == stamp {
                    return Ok(rows.clone());
                }
            }
            let _read = self.history_reads.acquire().await?;
            let rows =
                Arc::new(crate::storage::actual::feed(&self.chart_db, symbol, 5, false).await?);
            *slot = Some((stamp, rows.clone()));
            return Ok(rows);
        }
        if let Some((stamp, rows)) = slot.as_ref() {
            if *stamp
                == market_series_revisions(&self.chart_db, symbol, "5m")
                    .await?
                    .raw
            {
                return Ok(rows.clone());
            }
        }
        let _read = self.history_reads.acquire().await?;
        let conn = self.chart_db.begin().await?;
        let stamp = market_series_revisions(&conn, symbol, "5m").await?.raw;
        if let Some((old, rows)) = slot.as_ref() {
            if *old == stamp {
                conn.commit().await?;
                return Ok(rows.clone());
            }
        }
        let patch = if let Some((old, rows)) = slot.as_ref() {
            market_series_change_start(&conn, symbol, "5m", old.revision, stamp.revision)
                .await?
                .map(|start| (rows, start))
        } else {
            None
        };
        let rows = match patch {
            Some((rows, start)) => {
                let prefix = rows.partition_point(|bar| bar.datetime.as_str() < start.as_str());
                let last = repo::latest_raw_ts(&conn, symbol)
                    .await?
                    .unwrap_or_default();
                let tail = repo::raw_klines_window(&conn, symbol, &start, &last).await?;
                let mut bars = Vec::with_capacity(prefix + tail.len());
                bars.extend_from_slice(&rows[..prefix]);
                bars.extend(tail.iter().map(model_to_fetch));
                bars
            }
            _ => repo::raw_klines(&conn, symbol)
                .await?
                .iter()
                .map(model_to_fetch)
                .collect(),
        };
        conn.commit().await?;
        let rows = Arc::new(rows);
        *slot = Some((stamp, rows.clone()));
        Ok(rows)
    }
}

async fn read_derived(
    db: &impl ConnectionTrait,
    symbol: &str,
    timeframe: &str,
    cutoff: &str,
) -> Result<Vec<Bar>> {
    let rows = repo::klines(db, symbol, timeframe, None, Some(cutoff)).await?;
    let mut bars = Vec::with_capacity(rows.len());
    bars.extend(rows.iter().filter_map(model_to_bar));
    Ok(bars)
}
