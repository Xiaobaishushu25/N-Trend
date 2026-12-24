//! Derived under the engine state lock. A Weak never keeps a snapshot alive.
//! SharedState writes use Arc::make_mut: even a sole owner dissociates weak
//! pointers before mutation. Thus clones, rollback and same-size edits are safe.
use super::*;
use std::sync::Weak;

#[derive(Default, Clone)]
pub(super) struct QuoteIndex {
    source: Weak<HashMap<String, ConditionOrder>>,
    stops: Weak<HashMap<String, EntryStop>>,
    held: Weak<HashMap<String, ManagedPosition>>,
    pub(super) conditions: Arc<Vec<String>>,
    pub(super) positions: Arc<Vec<String>>,
    scope: Option<Arc<Vec<String>>>,
    orders_revision: u64,
    unsettled: HashSet<String>,
    subscriptions: Option<Subscriptions>,
}

#[derive(Clone)]
struct Subscriptions {
    authorized: Weak<HashSet<String>>,
    definition: StrategyDefinition,
    versions: [u64; 3],
    primary: Arc<Vec<String>>,
    snapshot: Arc<QuoteRoutingSnapshot>,
}

fn matches_source<T>(cached: &Weak<T>, current: &SharedState<T>) -> bool {
    cached.as_ptr() == Arc::as_ptr(&current.0)
}

impl ExecutionState {
    pub(super) fn shadow_contracts(&self) -> impl Iterator<Item = String> + '_ {
        self.comparison
            .contracts()
            .into_iter()
            .chain(self.target_ak.contracts().map(str::to_owned))
            .chain(self.p3_runner.contracts().into_iter().map(str::to_owned))
    }

    pub(super) fn refresh_quote_index(&mut self) {
        let index = &mut self.quote_index;
        if !matches_source(&index.source, &self.conditions)
            || !matches_source(&index.stops, &self.entry_stops)
        {
            index.conditions = Arc::new(
                self.conditions
                    .iter()
                    .filter(|(id, c)| !c.state.is_terminal() || !self.entry_stops.contains_key(*id))
                    .map(|(id, _)| id.clone())
                    .collect(),
            );
            index.source = Arc::downgrade(&self.conditions.0);
            index.stops = Arc::downgrade(&self.entry_stops.0);
            index.scope = None;
            index.subscriptions = None;
        }
        if !matches_source(&index.held, &self.positions) {
            let live = self
                .positions
                .iter()
                .filter(|(_, p)| !p.is_closed || p.volume > 0)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            index.held = Arc::downgrade(&self.positions.0);
            if live != *index.positions {
                index.positions = Arc::new(live);
                index.scope = None;
            }
            index.subscriptions = None;
        }
    }

    // Quote updates change stops and excursions frequently. Keep the live
    // membership and route snapshot only when their inputs provably match.
    pub(super) fn replace_observed_position(&mut self, id: String, pos: ManagedPosition) {
        let current = matches_source(&self.quote_index.held, &self.positions);
        let same = current
            && self.positions.get(&id).is_some_and(|old| {
                old.is_closed == pos.is_closed
                    && (old.volume > 0) == (pos.volume > 0)
                    && old.instrument_id == pos.instrument_id
                    && old.symbol == pos.symbol
            });
        self.positions.insert(id, pos);
        if same {
            self.quote_index.held = Arc::downgrade(&self.positions.0);
        }
    }

    // Only exclude stopped terminal history without exposure. Keep all live
    // positions and unsettled exits, even for a canceled condition (late fills).
    pub(super) fn quote_scope(&mut self) -> Arc<Vec<String>> {
        self.refresh_quote_index();
        let index = &self.quote_index;
        if let Some(scope) = &index.scope {
            if index.orders_revision == self.orders.revision()
                && index.unsettled == self.unsettled_orders
            {
                return scope.clone();
            }
        }
        let mut ids = self.unsettled_condition_ids();
        ids.extend(index.conditions.iter().cloned());
        ids.extend(index.positions.iter().cloned());
        let mut scope = ids
            .into_iter()
            .filter(|id| self.conditions.contains_key(id))
            .collect::<Vec<_>>();
        scope.sort_unstable_by(|a, b| {
            let (a, b) = (&self.conditions[a], &self.conditions[b]);
            (&a.warning_bar_ts, &a.origin.signal_id, &a.id).cmp(&(
                &b.warning_bar_ts,
                &b.origin.signal_id,
                &b.id,
            ))
        });
        let index = &mut self.quote_index;
        index.unsettled.clone_from(&self.unsettled_orders);
        index.orders_revision = self.orders.revision();
        index.scope = Some(Arc::new(scope));
        index.scope.as_ref().unwrap().clone()
    }
}

/// Immutable view shared by source subscription planning and tick filtering.
/// No execution objects (orders, positions, strategy state) are retained.
pub struct QuoteRoutingSnapshot {
    pub contracts: Arc<Vec<String>>,
    pub mapping: Arc<HashMap<String, String>>,
    pub subscriptions: Arc<Vec<MarketSubscription>>,
    pub symbols: Arc<HashSet<String>>,
}

fn routes(registry: &StrategyRegistry, s: &mut ExecutionState) -> Arc<QuoteRoutingSnapshot> {
    s.refresh_quote_index();
    let versions = [
        s.comparison.version(),
        s.target_ak.version(),
        s.p3_runner.version(),
    ];
    let cached = s.quote_index.subscriptions.as_ref().filter(|c| {
        matches_source(&c.authorized, &s.authorized_entries) && c.definition == s.definition
    });
    let (primary, mapping, subscriptions) = if let Some(c) = cached {
        if c.versions == versions {
            return c.snapshot.clone();
        }
        (
            c.primary.clone(),
            c.snapshot.mapping.clone(),
            c.snapshot.subscriptions.clone(),
        )
    } else {
        (
            Arc::new(ExecutionEngine::primary_contracts(registry, s).collect::<Vec<_>>()),
            Arc::new(ExecutionEngine::contract_map_locked(registry, s)),
            Arc::new(ExecutionEngine::market_subscriptions_locked(registry, s)),
        )
    };
    let mut contracts = primary.as_ref().clone();
    contracts.extend(s.shadow_contracts());
    contracts.sort_unstable();
    contracts.dedup();
    // A shadow book version may advance with no change in live contracts.
    if let Some(c) = &mut s.quote_index.subscriptions {
        if Arc::ptr_eq(&primary, &c.primary) && contracts == *c.snapshot.contracts {
            c.versions = versions;
            return c.snapshot.clone();
        }
    }
    let symbols = contracts
        .iter()
        .chain(subscriptions.iter().map(|sub| &sub.symbol))
        .map(|symbol| symbol.to_uppercase())
        .collect();
    let snapshot = Arc::new(QuoteRoutingSnapshot {
        contracts: Arc::new(contracts),
        mapping,
        subscriptions,
        symbols: Arc::new(symbols),
    });
    s.quote_index.subscriptions = Some(Subscriptions {
        authorized: Arc::downgrade(&s.authorized_entries.0),
        definition: s.definition.clone(),
        versions,
        primary,
        snapshot: snapshot.clone(),
    });
    snapshot
}

use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock, RwLock as SyncRwLock,
};

struct Publisher {
    registry: Arc<StrategyRegistry>,
    current: SyncRwLock<(u64, Arc<QuoteRoutingSnapshot>)>,
}

impl Publisher {
    fn read(&self) -> (u64, Arc<QuoteRoutingSnapshot>) {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn publish(&self, state: &mut ExecutionState) {
        let next = routes(&self.registry, state);
        let (revision, old) = self.read();
        if !Arc::ptr_eq(&old, &next) {
            // One writer under the execution lock. Only swap pointers under
            // the publication lock, including when restoring an older state.
            *self.current.write().unwrap_or_else(|e| e.into_inner()) =
                (revision.wrapping_add(1), next);
        }
    }
}

fn recovery_pending(s: &ExecutionState) -> bool {
    s.shadow_gap_since.is_some()
        || s.shadow_restart_at.is_some()
        || s.market_error.as_deref() == Some(MARKET_CONNECTION_ERROR)
}

/// Every state write, including unsaved observations and rollback, passes
/// through the same unlock boundary. Read-only guards skip publication.
pub(super) struct StateCell {
    inner: Mutex<ExecutionState>,
    publisher: OnceLock<Publisher>,
    pub(super) instance: OnceLock<String>,
    recovery: AtomicBool,
}

impl StateCell {
    pub(super) fn new(state: ExecutionState) -> Self {
        Self {
            recovery: AtomicBool::new(recovery_pending(&state)),
            inner: Mutex::new(state),
            publisher: OnceLock::new(),
            instance: OnceLock::new(),
        }
    }

    pub(super) fn needs_recovery(&self) -> bool {
        self.recovery.load(Ordering::Acquire)
    }

    // Exclusive construction only, before the engine is shared.
    pub(super) fn get_mut(&mut self) -> &mut ExecutionState {
        self.inner.get_mut()
    }

    #[track_caller]
    pub(super) fn lock(&self) -> impl std::future::Future<Output = StateGuard<'_>> {
        let site = std::panic::Location::caller();
        async move {
            let started = Instant::now();
            let state = self.inner.lock().await;
            let acquired = Instant::now();
            let wait = acquired.duration_since(started);
            execution_timing::record(|t| t.state_lock_wait += wait);
            StateGuard {
                cell: self,
                state,
                site,
                acquired,
                wait,
                written: false,
            }
        }
    }
}

pub(super) struct StateGuard<'a> {
    cell: &'a StateCell,
    state: tokio::sync::MutexGuard<'a, ExecutionState>,
    site: &'static std::panic::Location<'static>,
    acquired: Instant,
    wait: std::time::Duration,
    written: bool,
}

impl std::ops::Deref for StateGuard<'_> {
    type Target = ExecutionState;
    fn deref(&self) -> &ExecutionState {
        &self.state
    }
}

impl std::ops::DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut ExecutionState {
        self.written = true;
        &mut self.state
    }
}

impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        let before_publish = Instant::now();
        if self.written {
            if let Some(p) = self.cell.publisher.get() {
                p.publish(&mut self.state);
            }
            self.cell
                .recovery
                .store(recovery_pending(&self.state), Ordering::Release);
        }
        let held = self.acquired.elapsed();
        execution_timing::record(|t| t.state_lock_hold += held);
        if held.as_millis() >= 50 || self.wait.as_millis() >= 50 {
            tracing::warn!(instance_id = ?self.cell.instance.get(), site = %self.site, task = ?tokio::task::try_id(),
                wait_ms = self.wait.as_millis(), hold_ms = held.as_millis(),
                publish_us = before_publish.elapsed().as_micros(), "EXEC_STATE_LOCK");
        }
    }
}

impl ExecutionEngine {
    /// InstanceManager initializes this before making the account visible.
    /// Standalone engines initialize lazily, after registry configuration.
    pub async fn quote_routing(&self) -> (u64, Arc<QuoteRoutingSnapshot>) {
        if let Some(p) = self.state.publisher.get() {
            return p.read();
        }
        let mut s = self.state.lock().await;
        let p = self.state.publisher.get_or_init(|| Publisher {
            registry: self.registry.clone(),
            current: SyncRwLock::new((1, routes(&self.registry, &mut s))),
        });
        p.read()
    }

    pub async fn quote_route_symbols(&self) -> Arc<HashSet<String>> {
        self.quote_routing().await.1.symbols.clone()
    }
}
