//! 开盘检查复用路由采样，不额外请求行情或发送测试委托。
use super::*;
use chrono::Timelike;
use serde_json::{json, Value};

pub(super) struct Sample<'a> {
    pub local: &'a DateTime<Local>,
    pub active: Option<SourceId>,
    pub expected: &'a [ContractExpectation],
    pub health: &'a BTreeMap<u16, CtpMarketHealth>,
    pub verdicts: &'a BTreeMap<SourceId, BTreeMap<String, TickVerdict>>,
}

#[derive(Default)]
pub(super) struct LiveQuality {
    streaks: HashMap<SourceId, (String, u32)>,
}

impl LiveQuality {
    pub fn rank(
        &mut self,
        sample: &Sample,
        ports: &[PortCandidate],
        candidates: &mut [Candidate],
        coverage: &mut Coverage,
    ) {
        let broker = |source: SourceId| {
            ports
                .iter()
                .find(|p| Some(p.port) == source.ctp_port() && p.enabled)
                .map(|p| p.broker_id.trim())
        };
        coverage.active_simnow = sample.active.and_then(broker).is_some_and(is_simnow);
        let now = sample.local.timestamp_millis() as f64 / 1000.;
        let required: Vec<_> = sample
            .expected
            .iter()
            .filter(|r| {
                (r.sentinel || r.key)
                    && n_core::scheduler::is_symbol_trading_time(&r.contract, sample.local)
            })
            .collect();
        let mut verified = BTreeSet::new();
        let mut next = HashMap::new();
        for c in candidates.iter().filter(|c| c.eligible) {
            let Some(id) = broker(c.source) else { continue };
            if id.is_empty() || is_simnow(id) || required.is_empty() {
                continue;
            }
            let Some(h) = c.source.ctp_port().and_then(|p| sample.health.get(&p)) else {
                continue;
            };
            let Some(v) = sample.verdicts.get(&c.source) else {
                continue;
            };
            // 关键合约可低频，但必须新鲜。哨兵还必须连续推进，禁止用重放证明质量。
            if h.stream_id.is_empty()
                || !required.iter().any(|r| r.sentinel)
                || !required.iter().all(|r| {
                    h.instrument(&r.contract).is_some_and(|tick| {
                        fresh_contract_quote(tick, now)
                            && (!r.sentinel
                                || (v.get(&r.contract) == Some(&TickVerdict::Valid)
                                    && now - tick.last_exchange_ts <= 3.0))
                    })
                })
            {
                continue;
            }
            let streak = self
                .streaks
                .get(&c.source)
                .filter(|(stream, _)| stream == &h.stream_id)
                .map_or(1, |(_, n)| n.saturating_add(1));
            next.insert(c.source, (h.stream_id.clone(), streak));
            if streak >= 3 {
                verified.insert(c.source);
            }
        }
        self.streaks = next;
        candidates.sort_by_key(|c| !verified.contains(&c.source));
        coverage.verified_live = candidates
            .first()
            .map(|c| c.source)
            .filter(|s| verified.contains(s));
    }
}

fn next_open(local: &DateTime<Local>) -> Option<DateTime<Local>> {
    let minutes = match (local.hour(), local.minute()) {
        (8 | 20, m @ 55..=59) => 60 - m,
        (13, m @ 25..=29) => 30 - m,
        _ => return None,
    };
    let open =
        local.with_second(0)?.with_nanosecond(0)? + chrono::Duration::minutes(minutes.into());
    n_core::scheduler::is_trading_time(&open).then_some(open)
}

fn preflight(
    sample: &Sample,
    open: &DateTime<Local>,
    candidates: &[Candidate],
    cfg: &QuoteRouteConfig,
) -> Value {
    let contracts: Vec<_> = sample
        .expected
        .iter()
        .filter(|r| {
            (r.key || r.sentinel) && n_core::scheduler::is_symbol_trading_time(&r.contract, open)
        })
        .collect();
    let mut sources = Vec::new();
    for c in candidates {
        if c.source == SourceId::Tianqin {
            // 天勤客户端可用不代表已经收到合约推送。
            sources.push(json!({"source":c.source.label(),"client_available":true,
                "push":"unconfirmed","missing":null,"needs_attention":false}));
            continue;
        }
        let Some(port) = c.source.ctp_port() else {
            continue;
        };
        if cfg.market_port_disabled(port) {
            continue;
        }
        let health = sample.health.get(&port);
        let missing: Vec<_> = contracts
            .iter()
            .filter(|r| !health.is_some_and(|h| h.subscribed.contains(&r.wire)))
            .map(|r| r.wire.as_str())
            .collect();
        let advancing = contracts
            .iter()
            .filter(|r| {
                sample
                    .verdicts
                    .get(&c.source)
                    .and_then(|v| v.get(&r.contract))
                    == Some(&TickVerdict::Valid)
                    && health
                        .and_then(|h| h.instrument(&r.contract))
                        .is_some_and(|tick| {
                            fresh_contract_quote(
                                tick,
                                sample.local.timestamp_millis() as f64 / 1000.,
                            )
                        })
            })
            .count();
        let transport = c.connected
            && c.logged_in
            && health.is_some_and(|h| !h.stream_id.is_empty() && h.capability == Capability::Full);
        let required = Some(c.source) == sample.active || cfg.hot_standby;
        sources.push(
            json!({"source":c.source.label(),"connected":c.connected,"logged_in":c.logged_in,
            "stream_ready":transport,"missing":missing,"advancing":advancing,
            "push":if advancing>0 {"observed"} else {"unconfirmed"},
            "needs_attention":required && (!transport || !missing.is_empty())}),
        );
    }
    json!({"open_at":open.timestamp(),"active":sample.active.map(SourceId::label),"checked":contracts.len(),"sources":sources})
}

#[derive(Default)]
pub(super) struct OpeningWatch {
    session: Option<i64>,
    incident: Option<Incident>,
    completed: bool,
}

struct Incident {
    original: SourceId,
    missing: Vec<String>,
    alerted: bool,
}

impl Incident {
    fn transition(&mut self, source: SourceId, elapsed: i64, ready: bool) -> Option<&'static str> {
        if ready {
            return Some(if source != self.original {
                "switched"
            } else if self.alerted || elapsed >= SILENT_GRACE_SECS as i64 {
                "recovered"
            } else {
                "transient"
            });
        }
        if elapsed >= SILENT_GRACE_SECS as i64 && !self.alerted {
            self.alerted = true;
            return Some("persistent");
        }
        None
    }
}

impl OpeningWatch {
    pub fn observe(
        &mut self,
        route: &RouteRuntime,
        email: &n_core::notify::email::EmailSettings,
        cfg: &QuoteRouteConfig,
        sample: &Sample,
        candidates: &[Candidate],
        quotes: &mut OpenQuotes,
    ) {
        let local = sample.local;
        if let Some(open) = next_open(local) {
            let report = preflight(sample, &open, candidates, cfg);
            let mut inner = route.lock();
            if inner.preopen.as_ref() != Some(&report) {
                if report["sources"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|r| r["needs_attention"] == true))
                {
                    tracing::warn!(%report,"开盘前连接、登录或订阅存在异常");
                } else {
                    tracing::info!(%report,"开盘前行情检查，未观察到推送时等待开盘验证");
                }
                inner.preopen = Some(report);
            }
            return;
        }
        let Some((session, ts)) = open_session_bounds(local) else {
            return;
        };
        let elapsed = local.timestamp() - ts as i64;
        if elapsed < 5 {
            return;
        }
        if self.session != Some(ts as i64) {
            *self = Self {
                session: Some(ts as i64),
                ..Self::default()
            };
        }
        // R1 在整个判定窗口都依赖此记录，包括检查已经通过之后。
        if elapsed <= 180 || self.incident.is_some() {
            quotes.observe(ts, sample.health);
        }
        if self.completed || (self.incident.is_none() && open_check_window(local).is_none()) {
            return;
        }
        let Some(source) = sample.active else { return };
        let mut inner = route.lock();
        if inner.active != Some(source) {
            return;
        }
        if self.incident.is_none() && source == SourceId::Tianqin {
            return;
        }
        let keys: Vec<_> = sample
            .expected
            .iter()
            .filter(|r| r.key && n_core::scheduler::is_symbol_trading_time(&r.contract, local))
            .map(|r| r.contract.clone())
            .collect();
        if keys.is_empty() && self.incident.is_none() {
            return;
        }
        let mut tracked = keys;
        if let Some(issue) = &self.incident {
            for code in &issue.missing {
                if !tracked.contains(code) {
                    tracked.push(code.clone())
                }
            }
        }
        let missing: Vec<_> = tracked
            .iter()
            .filter(|c| !quotes.contains(source, c))
            .cloned()
            .collect();
        let ready = if source == SourceId::Tianqin {
            !inner.down
                && inner
                    .last_progress_at
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        } else {
            missing.is_empty()
                && !inner.down
                && source
                    .ctp_port()
                    .and_then(|p| sample.health.get(&p))
                    .is_some_and(|h| h.connected && h.logged_in && h.stream_id == inner.stream_id)
        };
        if self.incident.is_none() && !ready {
            self.incident = Some(Incident {
                original: source,
                missing: missing.clone(),
                alerted: false,
            });
        }
        let event = if let Some(issue) = self.incident.as_mut() {
            issue.transition(source, elapsed, ready)
        } else {
            Some("ready")
        };
        let original = self.incident.as_ref().map_or(source, |i| i.original);
        let initial = self
            .incident
            .as_ref()
            .map(|i| i.missing.as_slice())
            .unwrap_or_default();
        let reason = inner
            .evaluator
            .history()
            .back()
            .map(|h| h.reason.clone())
            .unwrap_or_default();
        let phase = event.unwrap_or(if self.incident.as_ref().is_some_and(|i| i.alerted) {
            "persistent"
        } else {
            "delayed"
        });
        let silent =
            !tracked.is_empty() && missing.len() == tracked.len() && source != SourceId::Tianqin;
        let report = json!({"at":local.timestamp(),"session":session,"source":source.label(),
            "original_source":original.label(),"ready":ready,"phase":phase,"elapsed_secs":elapsed,
            "not_ready":if source==SourceId::Tianqin {Value::Null}else{json!(missing)},
            "initial_missing":initial,"checked":tracked.len(),"source_silent":silent,"mode":inner.evaluator.mode().as_str(),
            "switch_reason":reason});
        if inner.open_check.as_ref().is_none_or(|prev| {
            prev["phase"] != phase || prev["session"] != session || prev["source"] != source.label()
        }) {
            tracing::info!(%report,"开盘行情状态变化");
        }
        inner.open_check = Some(report);
        drop(inner);
        let title = match event {
            Some("persistent") if silent => "开盘整源持续静默",
            Some("persistent") => "开盘行情持续未就绪",
            Some("switched")
                if matches!(
                    reason.as_str(),
                    "manual" | "forced_source" | "source_reconnect"
                ) =>
            {
                "开盘行情已换源"
            }
            Some("switched") => "开盘行情自动切换成功",
            Some("recovered") => "开盘行情已恢复",
            _ => "",
        };
        let detail = if source == SourceId::Tianqin {
            if ready {
                "天勤执行流已提交，缺少逐合约遥测".to_string()
            } else {
                "天勤执行流尚无近期有效行情，缺少逐合约遥测".to_string()
            }
        } else if ready {
            "监测合约已收到开盘行情".into()
        } else {
            if missing.is_empty() {
                "开盘报价已到，执行流连接或登录状态尚未确认".to_string()
            } else {
                format!("尚缺行情 {}，请检查连接及订阅", missing.join("、"))
            }
        };
        let body = format!(
            "{}  {}\n开盘后 {} 秒\n原源 {}，当前源 {}\n最初缺行情 {}\n{}",
            local.format("%Y-%m-%d %H:%M:%S"),
            title,
            elapsed,
            original.label(),
            source.label(),
            initial.join("、"),
            detail
        );
        if ready {
            self.completed = true;
            self.incident = None;
        }
        if title.is_empty() {
            return;
        }
        tracing::warn!(%body,"开盘行情通知");
        let email = email.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) =
                n_core::notify::email::send_summary(&format!("【N-Trend】{title}"), &body, &email)
            {
                tracing::warn!(%error,"开盘行情通知发送失败");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn delayed_open_escalates_once_and_reports_resolution() {
        let source = SourceId::Ctp(8766);
        let mut i = Incident {
            original: source,
            missing: vec![],
            alerted: false,
        };
        assert_eq!(i.transition(source, 6, false), None);
        assert_eq!(i.transition(source, 7, true), Some("transient"));
        assert_eq!(i.transition(source, 20, false), Some("persistent"));
        assert_eq!(i.transition(source, 60, false), None);
        assert_eq!(i.transition(source, 185, true), Some("recovered"));
        assert_eq!(i.transition(SourceId::Ctp(8770), 8, true), Some("switched"));
    }

    #[test]
    fn preopen_windows_and_subscription_checks() {
        let at = |h, m| Local.with_ymd_and_hms(2026, 12, 8, h, m, 30).unwrap();
        for (hour, min, open_h, open_m) in [(8, 55, 9, 0), (13, 29, 13, 30), (20, 59, 21, 0)] {
            let open = next_open(&at(hour, min)).unwrap();
            assert_eq!(
                (open.hour(), open.minute(), open.second()),
                (open_h, open_m, 0)
            );
        }
        assert!(next_open(&at(8, 54)).is_none());
        let local = at(8, 56);
        let open = next_open(&local).unwrap();
        let source = SourceId::Ctp(8770);
        let expected = [ContractExpectation::new("BU2701", "SHFE", true, true)];
        let mut h = CtpMarketHealth {
            connected: true,
            logged_in: true,
            stream_id: "s".into(),
            capability: Capability::Full,
            latest_seq_id: 0,
            buffer_size: 0,
            subscribed_count: 0,
            subscribed: vec![],
            last_tick_time: 0.,
            instruments: vec![],
        };
        let candidate = Candidate::from_health(source, Some(&h), false, false);
        for subscribed in [false, true] {
            if subscribed {
                h.subscribed.push("bu2701".into());
            }
            let sample = Sample {
                local: &local,
                active: Some(source),
                expected: &expected,
                health: &BTreeMap::from([(8770, h.clone())]),
                verdicts: &BTreeMap::new(),
            };
            let report = preflight(
                &sample,
                &open,
                std::slice::from_ref(&candidate),
                &QuoteRouteConfig::default(),
            );
            assert_eq!(report["sources"][0]["needs_attention"], !subscribed);
            assert_eq!(report["sources"][0]["push"], "unconfirmed");
        }
    }
}
