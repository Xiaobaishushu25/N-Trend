use super::{atomic_json, execution_timing, ExecutionOrder, ExecutionOrdersPage, ExecutionState};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

const VERSION: u32 = 1;
const DB_NAME: &str = "trader_execution.sqlite3";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Orders {
    records: Arc<HashMap<String, ExecutionOrder>>,
    #[serde(skip)]
    dirty: HashSet<String>,
    #[serde(skip)]
    archived_rules: Arc<HashSet<String>>,
    #[serde(skip)]
    revision: u64,
    #[serde(skip)]
    pub(super) rejections: OnceLock<Arc<super::execution_safety::Rejections>>,
    #[serde(skip)]
    pub(super) progress: OnceLock<Arc<HashMap<String, super::OrderProgress>>>,
    #[serde(skip)]
    funding_rejections: OnceLock<Arc<Vec<String>>>,
}

impl Deref for Orders {
    type Target = HashMap<String, ExecutionOrder>;

    fn deref(&self) -> &Self::Target {
        &self.records
    }
}

impl Orders {
    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.rejections.take();
        self.progress.take();
        self.funding_rejections.take();
    }

    pub(super) fn funding_rejections(&self) -> Arc<Vec<String>> {
        self.funding_rejections
            .get_or_init(|| {
                let mut latest = HashMap::<&str, (&String, &ExecutionOrder)>::new();
                for (reference, order) in self
                    .records
                    .iter()
                    .filter(|(_, order)| order.reason.is_none())
                {
                    let old = latest
                        .entry(&order.condition_id)
                        .or_insert((reference, order));
                    if (order.action_at, &order.request.order_ref)
                        > (old.1.action_at, &old.1.request.order_ref)
                    {
                        *old = (reference, order);
                    }
                }
                Arc::new(
                    latest
                        .into_values()
                        .filter_map(|(reference, order)| {
                            (order.phase == super::OrderPhase::Rejected
                                && super::insufficient_funds(&order.note))
                            .then(|| reference.clone())
                        })
                        .collect(),
                )
            })
            .clone()
    }

    pub(super) fn dirty_references(&self) -> Vec<String> {
        self.dirty.iter().cloned().collect()
    }

    pub(super) fn mark_saved(&mut self) {
        self.dirty.clear();
    }

    pub(super) fn release_settled_rule_details(&mut self) {
        let references = self.dirty_references();
        self.release_rules_for(references);
    }

    fn release_rules_for(&mut self, references: impl IntoIterator<Item = String>) {
        for reference in references {
            if self.records[&reference].settled() && self.records[&reference].entry_rules.is_some()
            {
                Arc::make_mut(&mut self.records)
                    .get_mut(&reference)
                    .unwrap()
                    .entry_rules = None;
                Arc::make_mut(&mut self.archived_rules).insert(reference);
            }
        }
    }

    pub(super) fn insert(&mut self, reference: String, order: ExecutionOrder) {
        self.invalidate();
        self.dirty.insert(reference.clone());
        if self.archived_rules.contains(&reference) {
            Arc::make_mut(&mut self.archived_rules).remove(&reference);
        }
        Arc::make_mut(&mut self.records).insert(reference, order);
    }

    pub(super) fn get_mut(&mut self, reference: &str) -> Option<&mut ExecutionOrder> {
        if !self.records.contains_key(reference) {
            return None;
        }
        self.invalidate();
        self.dirty.insert(reference.to_owned());
        Arc::make_mut(&mut self.records).get_mut(reference)
    }

    #[cfg(test)]
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut ExecutionOrder> {
        self.invalidate();
        self.dirty.extend(self.records.keys().cloned());
        Arc::make_mut(&mut self.records).values_mut()
    }
}

#[derive(Serialize, Deserialize)]
struct StoreMarker {
    execution_storage_version: u32,
    store_id: String,
    // Older executables must fail to load this file so they cannot trade with
    // an empty order map or silently resume from a stale migration backup.
    orders: (),
}

pub(super) struct ExecutionStore {
    connection: Connection,
    previous: ExecutionState,
}

// This is the durable subset of ExecutionState, excluding the separately
// indexed order table. Maps/sets and vectors use one row per record.
macro_rules! state_fields {
    ($apply:ident) => {
        $apply!(scalar: definition, active_config, paused, strategy_error,
            time_normalization_version, last_ref, account, trading_day, loss_r,
            comparison, p3_runner);
        $apply!(scalar_default: p3_stall, target_ak, shadow_gap_since, shadow_market_checkpoint);
        $apply!(map: strategy_states, strategy_bars, conditions, positions, closes,
            trade_times, fill_links, settlement_days, entry_timeouts, entry_stops, last_bars, overnight_snapshots, entry_funding_waits,
            quote_sequences, entry_trigger_sequences, symbol_slots, symbol_release_after,
            entry_decisions);
        $apply!(set: seen_trades, aborted_entries, authorized_entries, recorded_checkpoints);
        $apply!(list: quote_gaps, history, strategy_revisions, execution_incidents,
            execution_assessment_audit);
    };
}

impl ExecutionStore {
    pub(super) fn open(state_path: &Path) -> Result<(Self, ExecutionState)> {
        let source = match fs::read(state_path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let marker = source.as_deref().map(read_marker).transpose()?.flatten();
        let db_path = state_path.with_file_name(DB_NAME);
        if let Some(marker) = marker {
            let connection =
                Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            configure(&connection)?;
            check_marker(&connection, &marker)?;
            return Self::load(connection, true);
        }

        let backup = state_path.with_file_name("trader_execution.legacy.json");
        ensure!(
            source.is_some() || !backup.exists(),
            "执行状态标记丢失，保留原始备份并停止迁移"
        );
        let mut expected: ExecutionState = source
            .as_deref()
            .map(serde_json::from_slice)
            .transpose()?
            .unwrap_or_default();
        expected.migrate_entry_stops();
        expected.migrate_execution_assessments();
        let source_hash = source
            .as_deref()
            .map(|bytes| blake3::hash(bytes).to_hex().to_string());
        if let Some(bytes) = &source {
            if backup.exists() {
                ensure!(
                    fs::read(&backup)? == *bytes,
                    "执行状态迁移备份与原文件不一致"
                );
            } else {
                write_backup(&backup, bytes)?;
            }
        }
        let mut connection = Connection::open(&db_path)?;
        configure(&connection)?;
        let initialized: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='execution_meta' AND type='table')",
            [], |row| row.get(0),
        )?;
        let store_id = if initialized {
            let (version, id, imported, advanced) = metadata(&connection)?;
            ensure!(
                version == VERSION && imported == source_hash && !advanced,
                "执行状态数据库已独立更新或与原文件不一致，停止迁移"
            );
            id
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            let tx = connection.transaction()?;
            tx.execute_batch(
                "CREATE TABLE execution_meta (id INTEGER PRIMARY KEY CHECK(id=1),
                    version INTEGER NOT NULL, store_id TEXT NOT NULL, source_hash TEXT,
                    advanced INTEGER NOT NULL);
                 CREATE TABLE execution_fields (field TEXT NOT NULL, key TEXT NOT NULL,
                    value BLOB NOT NULL, PRIMARY KEY(field,key)) WITHOUT ROWID;
                 CREATE TABLE execution_orders (reference TEXT PRIMARY KEY,
                    settled INTEGER NOT NULL, trading_day TEXT NOT NULL,
                    ref_number TEXT NOT NULL, wire_ref TEXT NOT NULL, value BLOB NOT NULL);
                 CREATE INDEX execution_orders_page ON execution_orders
                    (trading_day DESC, ref_number DESC, wire_ref DESC, reference DESC);
                 CREATE INDEX execution_orders_unsettled ON execution_orders(reference) WHERE settled=0;",
            )?;
            tx.execute(
                "INSERT INTO execution_meta VALUES(1,?1,?2,?3,0)",
                params![VERSION, id, source_hash],
            )?;
            write_fields(&tx, None, &expected)?;
            write_orders(&tx, &expected.orders, true)?;
            tx.commit()?;
            id
        };
        let (store, mut state) = Self::load(connection, false)?;
        verify_import(&expected, &state)?;
        let references: Vec<_> = state.orders.keys().cloned().collect();
        state.orders.release_rules_for(references);
        atomic_json(
            state_path,
            &StoreMarker {
                execution_storage_version: VERSION,
                store_id,
                orders: (),
            },
        )?;
        sync_parent(state_path)?;
        Ok((store, state))
    }

    fn load(connection: Connection, omit_settled_rules: bool) -> Result<(Self, ExecutionState)> {
        // The comparison baseline contains no orders or transient state.
        let previous = read_fields(&connection)?;
        let mut state = previous.clone();
        read_orders(&connection, &mut state, omit_settled_rules)?;
        let entry_stops_migrated = state.migrate_entry_stops();
        let assessments_migrated = state.migrate_execution_assessments();
        if assessments_migrated {
            backup_before_assessment_migration(&connection)?;
        }
        let migrated = entry_stops_migrated | assessments_migrated;
        let mut store = Self {
            connection,
            previous,
        };
        if migrated {
            store.save(&state)?;
        }
        Ok((store, state))
    }

    pub(super) fn save(&mut self, state: &ExecutionState) -> Result<()> {
        let write_started = Instant::now();
        let tx = self.connection.transaction()?;
        let changed = write_fields(&tx, Some(&self.previous), state)?;
        let order_changed = write_orders(&tx, &state.orders, false)?;
        if changed || order_changed {
            tx.execute(
                "UPDATE execution_meta SET advanced=1 WHERE id=1 AND advanced=0",
                [],
            )?;
        }
        execution_timing::record(|timings| timings.sqlite_write += write_started.elapsed());
        let commit_started = Instant::now();
        let result = tx.commit();
        execution_timing::record(|timings| timings.sqlite_commit += commit_started.elapsed());
        result?;
        if changed {
            update_baseline(&mut self.previous, state);
        }
        Ok(())
    }

    pub(super) fn page(&self, page: usize, page_size: usize) -> Result<ExecutionOrdersPage> {
        let total =
            self.connection
                .query_row("SELECT COUNT(*) FROM execution_orders", [], |row| {
                    row.get(0)
                })?;
        let offset = page.saturating_sub(1).saturating_mul(page_size);
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let mut select = self.connection.prepare_cached(
            "SELECT value FROM execution_orders
             ORDER BY trading_day DESC, ref_number DESC, wire_ref DESC, reference DESC
             LIMIT ?1 OFFSET ?2",
        )?;
        let mut rows = select.query(params![page_size as i64, offset])?;
        let mut items = Vec::with_capacity(page_size);
        while let Some(row) = rows.next()? {
            items.push(serde_json::from_slice(row.get_ref(0)?.as_blob()?)?);
        }
        Ok(ExecutionOrdersPage {
            items,
            total,
            page,
            page_size,
        })
    }

    pub(super) fn list_orders(&self) -> Result<Vec<ExecutionOrder>> {
        let mut query = self
            .connection
            .prepare_cached("SELECT value FROM execution_orders ORDER BY ref_number, reference")?;
        let mut rows = query.query([])?;
        let mut orders = Vec::new();
        while let Some(row) = rows.next()? {
            orders.push(serde_json::from_slice(row.get_ref(0)?.as_blob()?)?);
        }
        Ok(orders)
    }

    #[cfg(test)]
    pub(super) fn set_read_only(&self) {
        self.connection
            .pragma_update(None, "query_only", true)
            .unwrap();
    }
}

fn backup_before_assessment_migration(connection: &Connection) -> Result<()> {
    let Some(source) = connection.path().map(Path::new) else {
        return Ok(());
    };
    let backup = source.with_file_name("trader_execution.pre-assessment.sqlite3");
    if backup.exists() {
        return Ok(());
    }
    let escaped = backup.to_string_lossy().replace('\'', "''");
    connection.execute_batch(&format!("VACUUM INTO '{escaped}'"))?;
    sync_parent(&backup)?;
    Ok(())
}

fn configure(connection: &Connection) -> Result<()> {
    connection.busy_timeout(std::time::Duration::from_secs(1))?;
    connection.pragma_update(None, "synchronous", "FULL")?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    Ok(())
}

fn metadata(connection: &Connection) -> Result<(u32, String, Option<String>, bool)> {
    Ok(connection.query_row(
        "SELECT version,store_id,source_hash,advanced FROM execution_meta WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?)
}

fn read_marker(bytes: &[u8]) -> Result<Option<StoreMarker>> {
    #[derive(Deserialize)]
    struct Probe {
        execution_storage_version: Option<u32>,
    }
    if serde_json::from_slice::<Probe>(bytes)?
        .execution_storage_version
        .is_some()
    {
        return Ok(Some(serde_json::from_slice(bytes)?));
    }
    Ok(None)
}

fn check_marker(connection: &Connection, marker: &StoreMarker) -> Result<()> {
    let (version, id, _, _) = metadata(connection)?;
    ensure!(
        version == VERSION && version == marker.execution_storage_version && id == marker.store_id,
        "执行状态标记与数据库不匹配"
    );
    Ok(())
}

fn write_backup(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let temporary = path.with_extension("tmp");
    let mut file = fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(temporary, path)?;
    sync_parent(path)
}

fn sync_parent(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(
        _path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?
    .sync_all()?;
    Ok(())
}

#[derive(Serialize)]
#[serde(untagged)]
enum Export {
    Legacy(serde_json::Value),
    Stored(Box<ExecutionState>),
}

pub(super) fn export(state_path: &Path) -> Result<serde_json::Value> {
    match load_export(state_path)? {
        Export::Legacy(value) => Ok(value),
        Export::Stored(state) => Ok(serde_json::to_value(state)?),
    }
}

pub(super) fn write_export(state_path: &Path, writer: impl std::io::Write) -> Result<()> {
    // Release the SQLite snapshot before waiting on a potentially slow pipe.
    // Emit the typed state directly without also retaining a full JSON tree.
    let data = load_export(state_path)?;
    serde_json::to_writer(writer, &data)?;
    Ok(())
}

fn load_export(state_path: &Path) -> Result<Export> {
    let bytes = fs::read(state_path)?;
    let Some(marker) = read_marker(&bytes)? else {
        return Ok(Export::Legacy(serde_json::from_slice(&bytes)?));
    };
    let mut connection = Connection::open_with_flags(
        state_path.with_file_name(DB_NAME),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    connection.busy_timeout(std::time::Duration::from_secs(3))?;
    let snapshot = connection.transaction()?;
    check_marker(&snapshot, &marker)?;
    Ok(Export::Stored(Box::new(read_state(&snapshot)?)))
}

fn read_state(connection: &Connection) -> Result<ExecutionState> {
    let mut state = read_fields(connection)?;
    read_orders(connection, &mut state, false)?;
    state.migrate_entry_stops();
    state.migrate_execution_assessments();
    Ok(state)
}

fn read_orders(
    connection: &Connection,
    state: &mut ExecutionState,
    omit_settled_rules: bool,
) -> Result<()> {
    // Settled orders still supply reconciliation metadata. The immutable
    // submission rule details are only needed by the historical order API.
    let query = if omit_settled_rules {
        "SELECT reference,
                CASE WHEN settled=1 THEN CAST(json_remove(CAST(value AS TEXT), '$.entry_rules') AS BLOB)
                     ELSE value END,
                settled=1 AND COALESCE(json_type(CAST(value AS TEXT), '$.entry_rules')='object', 0)
         FROM execution_orders"
    } else {
        "SELECT reference,value,0 FROM execution_orders"
    };
    let mut select = connection.prepare(query)?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let reference: String = row.get(0)?;
        let order = serde_json::from_slice(row.get_ref(1)?.as_blob()?)
            .with_context(|| format!("读取委托 {reference} 失败"))?;
        if row.get::<_, bool>(2)? {
            Arc::make_mut(&mut state.orders.archived_rules).insert(reference.clone());
        }
        Arc::make_mut(&mut state.orders.records).insert(reference, order);
    }
    Ok(())
}

fn read_fields(connection: &Connection) -> Result<ExecutionState> {
    let mut state = ExecutionState::default();
    macro_rules! load {
        (scalar: $($field:ident),+) => {$(
            state.$field = read_scalar(connection, stringify!($field))?;
        )+};
        (scalar_default: $($field:ident),+) => {$(
            state.$field = read_optional_scalar(connection, stringify!($field))?.unwrap_or_default();
        )+};
        ($kind:ident: $($field:ident),+) => {$(
            state.$field = read_records(connection, stringify!($field), ReadRecord::$kind)?;
        )+};
    }
    state_fields!(load);
    Ok(state)
}

fn read_scalar<T: DeserializeOwned>(db: &Connection, field: &str) -> Result<T> {
    read_optional_scalar(db, field)?.with_context(|| format!("缺少执行状态 {field}"))
}

fn read_optional_scalar<T: DeserializeOwned>(db: &Connection, field: &str) -> Result<Option<T>> {
    let bytes: Option<Vec<u8>> = db
        .query_row(
            "SELECT value FROM execution_fields WHERE field=?1 AND key=''",
            [field],
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("读取执行状态 {field}"))?;
    bytes
        .map(|bytes| {
            serde_json::from_slice(&bytes).with_context(|| format!("解析执行状态 {field}"))
        })
        .transpose()
}

// Each collection has its own representation in SQLite and decodes directly
// into the corresponding Rust collection.
struct ReadRecord;
impl ReadRecord {
    fn map<T: DeserializeOwned>(key: String, value: &[u8]) -> Result<(String, T)> {
        Ok((key, serde_json::from_slice(value)?))
    }
    fn set(key: String, _value: &[u8]) -> Result<String> {
        Ok(key)
    }
    fn list<T: DeserializeOwned>(_key: String, value: &[u8]) -> Result<T> {
        Ok(serde_json::from_slice(value)?)
    }
}

fn read_records<T, C: FromIterator<T>>(
    db: &Connection,
    field: &str,
    decode: impl Fn(String, &[u8]) -> Result<T>,
) -> Result<C> {
    let mut select =
        db.prepare_cached("SELECT key,value FROM execution_fields WHERE field=?1 ORDER BY key")?;
    let mut rows = select.query([field])?;
    std::iter::from_fn(|| match rows.next() {
        Ok(Some(row)) => Some((|| decode(row.get(0)?, row.get_ref(1)?.as_blob()?))()),
        Ok(None) => None,
        Err(error) => Some(Err(error.into())),
    })
    .collect()
}

fn write_fields(
    tx: &Transaction,
    previous: Option<&ExecutionState>,
    state: &ExecutionState,
) -> Result<bool> {
    let mut fields = FieldChanges::new(tx)?;
    macro_rules! write {
        (scalar_default: $($field:ident),+) => { write!(scalar: $($field),+); };
        ($kind:ident: $($field:ident),+) => {$(
            fields.$kind(stringify!($field), previous.map(|p| &p.$field as _), &state.$field)?;
        )+};
    }
    state_fields!(write);
    Ok(fields.changed)
}

fn update_baseline(previous: &mut ExecutionState, state: &ExecutionState) {
    macro_rules! update {
        ($kind:ident: $($field:ident),+) => {$(
            if previous.$field != state.$field {
                previous.$field.clone_from(&state.$field);
            }
        )+};
    }
    state_fields!(update);
}

fn verify_import(expected: &ExecutionState, actual: &ExecutionState) -> Result<()> {
    macro_rules! verify {
        ($kind:ident: $($field:ident),+) => {$(
            ensure!(expected.$field == actual.$field,
                "执行状态迁移校验失败 ({})，原文件保留", stringify!($field));
        )+};
    }
    state_fields!(verify);
    ensure!(
        expected.orders.len() == actual.orders.len(),
        "迁移前后委托数量不一致"
    );
    for (reference, expected) in expected.orders.iter() {
        let actual = actual.orders.get(reference).context("迁移后委托缺失")?;
        ensure!(
            serde_json::to_value(expected)? == serde_json::to_value(actual)?,
            "委托 {reference} 迁移校验失败"
        );
    }
    Ok(())
}

struct FieldChanges<'db> {
    put: rusqlite::CachedStatement<'db>,
    delete: rusqlite::CachedStatement<'db>,
    changed: bool,
}

impl<'db> FieldChanges<'db> {
    fn new(tx: &'db Transaction) -> Result<Self> {
        Ok(Self {
            put: tx.prepare_cached(
                "INSERT INTO execution_fields(field,key,value) VALUES(?1,?2,?3)
                 ON CONFLICT(field,key) DO UPDATE SET value=excluded.value",
            )?,
            delete: tx.prepare_cached("DELETE FROM execution_fields WHERE field=?1 AND key=?2")?,
            changed: false,
        })
    }

    fn put(&mut self, field: &str, key: &str, value: &impl Serialize) -> Result<()> {
        self.put
            .execute(params![field, key, serde_json::to_vec(value)?])?;
        self.changed = true;
        Ok(())
    }

    fn remove(&mut self, field: &str, key: &str) -> Result<()> {
        self.delete.execute(params![field, key])?;
        self.changed = true;
        Ok(())
    }

    fn scalar<T: Serialize + PartialEq>(
        &mut self,
        field: &str,
        old: Option<&T>,
        value: &T,
    ) -> Result<()> {
        if old != Some(value) {
            self.put(field, "", value)?;
        }
        Ok(())
    }

    fn map<T: Serialize + PartialEq>(
        &mut self,
        field: &str,
        old: Option<&HashMap<String, T>>,
        map: &HashMap<String, T>,
    ) -> Result<()> {
        if old.is_some_and(|before| std::ptr::eq(before, map)) {
            return Ok(());
        }
        for (key, value) in map {
            if old.and_then(|old| old.get(key)) != Some(value) {
                self.put(field, key, value)?;
            }
        }
        for key in old
            .into_iter()
            .flat_map(HashMap::keys)
            .filter(|key| !map.contains_key(*key))
        {
            self.remove(field, key)?;
        }
        Ok(())
    }

    fn set(
        &mut self,
        field: &str,
        old: Option<&HashSet<String>>,
        set: &HashSet<String>,
    ) -> Result<()> {
        if old.is_some_and(|before| std::ptr::eq(before, set)) {
            return Ok(());
        }
        for key in set
            .iter()
            .filter(|key| old.is_none_or(|old| !old.contains(*key)))
        {
            self.put(field, key, &())?;
        }
        for key in old.into_iter().flatten().filter(|key| !set.contains(*key)) {
            self.remove(field, key)?;
        }
        Ok(())
    }

    fn list<T: Serialize + PartialEq>(
        &mut self,
        field: &str,
        old: Option<&Vec<T>>,
        list: &[T],
    ) -> Result<()> {
        if old.is_some_and(|before| std::ptr::eq(before.as_slice(), list)) {
            return Ok(());
        }
        for (index, value) in list.iter().enumerate() {
            if old.and_then(|old| old.get(index)) != Some(value) {
                self.put(field, &format!("{index:020}"), value)?;
            }
        }
        for index in list.len()..old.map_or(0, Vec::len) {
            self.remove(field, &format!("{index:020}"))?;
        }
        Ok(())
    }
}

fn write_orders(tx: &Transaction, orders: &Orders, import: bool) -> Result<bool> {
    if !import && orders.dirty.is_empty() {
        return Ok(false);
    }
    let mut put = tx.prepare_cached(
        "INSERT INTO execution_orders(reference,settled,trading_day,ref_number,wire_ref,value)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(reference) DO UPDATE SET settled=excluded.settled,trading_day=excluded.trading_day,
             ref_number=excluded.ref_number,wire_ref=excluded.wire_ref,value=excluded.value
         WHERE execution_orders.value <> excluded.value",
    )?;
    let mut archived_rules = tx.prepare_cached(
        "SELECT CAST(json_extract(CAST(value AS TEXT), '$.entry_rules') AS BLOB)
         FROM execution_orders WHERE reference=?1",
    )?;
    let mut changed = false;
    let mut save = |key: &str, order: &ExecutionOrder| -> Result<()> {
        let reference = order.request.order_ref.as_deref().unwrap_or_default();
        let number = reference.parse::<u64>().unwrap_or(0);
        let mut restored;
        let order = if orders.archived_rules.contains(key) {
            let rules = archived_rules.query_row([key], |row| row.get::<_, Vec<u8>>(0))?;
            restored = order.clone();
            restored.entry_rules = Some(serde_json::from_slice(&rules)?);
            &restored
        } else {
            order
        };
        changed |= put.execute(params![
            key,
            order.settled(),
            order.trading_day,
            format!("{number:020}"),
            reference,
            serde_json::to_vec(order)?
        ])? != 0;
        Ok(())
    };
    if import {
        for (reference, order) in orders.iter() {
            save(reference, order)?;
        }
    } else {
        for reference in &orders.dirty {
            save(reference, &orders[reference])?;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settled_rule_details_stay_on_disk_across_updates_and_restarts() {
        let dir = std::env::temp_dir().join(format!("ntrend_execution_{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("trader_execution.json");
        let (mut store, mut state) = ExecutionStore::open(&path).unwrap();
        let order = |reference: &str, phase: &str, filled: i32| -> ExecutionOrder {
            serde_json::from_value(serde_json::json!({
                "request":{"instrument_id":"MA2701","direction":"buy","offset":"open",
                    "price":2150.0,"volume":1,"order_ref":reference},
                "condition_id":"condition","phase":phase,"reported_filled":1,"filled":filled,
                "action_at":1,"submitted_at":1,"trading_day":"20261124","note":"",
                "entry_rules":{"version":"v1","config":super::super::ExecutionConfig::default(),
                    "planned_risk_ticks":5.0,"comparison_run_id":null}
            }))
            .unwrap()
        };
        for index in 1..=128 {
            let reference = index.to_string();
            state
                .orders
                .insert(reference.clone(), order(&reference, "Terminal", 1));
        }
        state
            .orders
            .insert("129".into(), order("129", "Terminal", 0));
        store.save(&state).unwrap();
        state.orders.release_settled_rule_details();
        state.orders.mark_saved();
        assert!(state.orders["1"].entry_rules.is_none());
        assert!(state.orders["129"].entry_rules.is_some());
        drop(store);

        let (mut store, mut state) = ExecutionStore::open(&path).unwrap();
        assert_eq!(state.orders.len(), 129);
        assert!(state.orders["1"].entry_rules.is_none());
        assert!(state.orders["129"].entry_rules.is_some());
        state.orders.get_mut("1").unwrap().note = "柜台补充回报".into();
        store.save(&state).unwrap();
        let list = store.list_orders().unwrap();
        assert_eq!(list[0].note, "柜台补充回报");
        assert_eq!(
            list[0].entry_rules.as_ref().unwrap().planned_risk_ticks,
            5.0
        );
        assert!(store.page(1, 2).unwrap().items[1].entry_rules.is_some());
        assert_eq!(
            export(&path).unwrap()["orders"]["1"]["entry_rules"]["version"],
            "v1"
        );
        drop(store);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resumes_interrupted_import_and_refuses_to_boot_without_database() {
        let dir = std::env::temp_dir().join(format!("ntrend_execution_{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("trader_execution.json");
        let old = br#"{"account":"9999:12345","last_ref":42,"seen_trades":["a","b","c"]}"#;
        fs::write(&path, old).unwrap();
        fs::create_dir(path.with_extension("tmp")).unwrap();
        assert!(ExecutionStore::open(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), old);
        assert_eq!(
            fs::read(path.with_file_name("trader_execution.legacy.json")).unwrap(),
            old
        );
        fs::remove_dir(path.with_extension("tmp")).unwrap();

        let (mut store, mut state) = ExecutionStore::open(&path).unwrap();
        assert_eq!(state.last_ref, 42);
        assert_eq!(state.seen_trades.len(), 3);
        assert!(state.shadow_market_checkpoint.is_none());
        assert!(state.shadow_gap_since.is_none());
        assert!(serde_json::from_slice::<ExecutionState>(&fs::read(&path).unwrap()).is_err());
        state.last_ref = 43;
        state.shadow_market_checkpoint = Some(123);
        state.shadow_gap_since = Some(456);
        store.save(&mut state).unwrap();
        assert_eq!(export(&path).unwrap()["last_ref"], 43);
        drop(store);

        let (store, state) = ExecutionStore::open(&path).unwrap();
        assert_eq!(state.shadow_market_checkpoint, Some(123));
        assert_eq!(state.shadow_gap_since, Some(456));
        drop(store);
        let db_path = path.with_file_name(DB_NAME);
        fs::remove_file(&db_path).unwrap();
        assert!(ExecutionStore::open(&path).is_err());
        assert!(!db_path.exists());
        fs::remove_file(path.with_file_name("trader_execution.legacy.json")).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod export_stream_tests {
    use super::*;
    #[test]
    fn legacy_export_preserves_unknown_fields_and_reports_write_errors() {
        let path =
            std::env::temp_dir().join(format!("ntrend-export-{}.json", uuid::Uuid::new_v4()));
        fs::write(
            &path,
            br#"{"unknown":[null,1,true],"orders":{"o":{"entry_rules":{"price":101.5}}}}"#,
        )
        .unwrap();
        let mut bytes = Vec::new();
        write_export(&path, &mut bytes).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            export(&path).unwrap()
        );
        assert!(write_export(&path, &mut [0u8; 1][..]).is_err());
        fs::remove_file(&path).unwrap();
    }
}
