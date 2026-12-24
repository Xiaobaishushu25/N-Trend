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
    base: Arc<HashSet<String>>,
    symbols: Arc<HashSet<String>>,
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

impl ExecutionEngine {
    /// One coherent routing snapshot for the whole delivery. Keep the original
    /// subscription rules (including legacy rejected entries and shadow books).
    pub async fn quote_route_symbols(&self) -> Arc<HashSet<String>> {
        let mut s = self.state.lock().await;
        s.refresh_quote_index();
        let versions = [
            s.comparison.version(),
            s.target_ak.version(),
            s.p3_runner.version(),
        ];
        let cached = s.quote_index.subscriptions.as_ref().filter(|c| {
            matches_source(&c.authorized, &s.authorized_entries) && c.definition == s.definition
        });
        let base = if let Some(c) = cached {
            if c.versions == versions {
                return c.symbols.clone();
            }
            c.base.clone()
        } else {
            Arc::new(
                self.primary_contracts(&s)
                    .chain(
                        self.market_subscriptions_locked(&s)
                            .into_iter()
                            .map(|sub| sub.symbol),
                    )
                    .map(|symbol| symbol.to_uppercase())
                    .collect::<HashSet<_>>(),
            )
        };
        let mut symbols = base.clone();
        for code in s.shadow_contracts() {
            let code = code.to_uppercase();
            if !symbols.contains(&code) {
                Arc::make_mut(&mut symbols).insert(code);
            }
        }
        s.quote_index.subscriptions = Some(Subscriptions {
            authorized: Arc::downgrade(&s.authorized_entries.0),
            definition: s.definition.clone(),
            versions,
            base,
            symbols: symbols.clone(),
        });
        symbols
    }
}
