pub mod editable;
pub mod manager;
pub mod mysql;
pub mod pgwire;
pub mod postgres;

use crate::error::{err, Result};
use crate::types::{ColumnInfo, SchemaSnapshot, TableInfo};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

/// Longest wait for a server to answer a new connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The base-table column a result column was read from, as reported by the server.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnOrigin {
    /// Database (MySQL) or schema (PostgreSQL). May be empty when the server omits it.
    pub schema: String,
    pub table: String,
    pub column: String,
    /// Identifies one table reference in the query. MySQL reports the alias, so a self-join gives
    /// two instances; PostgreSQL only reports the table, so it can't.
    pub instance: String,
    /// Alias used in the query, when known.
    pub alias: Option<String>,
}

/// What a driver returns for one user query.
#[derive(Debug, Default)]
pub struct QueryExec {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// Aligned with `columns`; None for expressions / computed columns.
    pub origins: Vec<Option<ColumnOrigin>>,
    pub affected_rows: Option<u64>,
    pub message: Option<String>,
}

/// Result column names made unique so rows can be keyed by name: in `SELECT * FROM a JOIN b` both
/// `id`s would otherwise overwrite each other. Repeated names become `qualifier.name`, then
/// `name (2)`, `name (3)`…
pub fn unique_column_names(cols: &[(String, Option<String>)]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (name, _) in cols {
        *counts.entry(name).or_default() += 1;
    }
    let mut used = HashSet::new();
    cols.iter()
        .map(|(name, qualifier)| {
            let base = match qualifier.as_deref().filter(|q| !q.is_empty()) {
                Some(q) if counts[name.as_str()] > 1 => format!("{q}.{name}"),
                _ => name.clone(),
            };
            let mut unique = base.clone();
            let mut i = 2;
            while !used.insert(unique.clone()) {
                unique = format!("{base} ({i})");
                i += 1;
            }
            unique
        })
        .collect()
}

/// An integer the UI can hold exactly stays a number; larger ones are passed as text.
pub fn int_value(text: &str) -> Value {
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    match text.trim().parse::<i64>() {
        Ok(n) if (-MAX_SAFE..=MAX_SAFE).contains(&n) => Value::from(n),
        _ => Value::from(text),
    }
}

pub fn float_value(text: &str) -> Value {
    match text.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => Value::from(n),
        _ => Value::from(text), // NaN / Infinity
    }
}

/// Decodes a JSON column; text that isn't valid JSON is passed through.
pub fn json_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::from(text))
}

pub struct FlatColumn {
    pub db: String,
    pub table: String,
    pub column: ColumnInfo,
}

/// Groups a flat column listing into tables, sorted for the sidebar.
pub fn build_snapshot(flat: Vec<FlatColumn>, system: &[&str]) -> SchemaSnapshot {
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    let mut databases = std::collections::BTreeSet::new();
    let mut tables: Vec<TableInfo> = vec![];
    for c in flat {
        if system.contains(&c.db.to_lowercase().as_str()) {
            continue;
        }
        databases.insert(c.db.clone());
        let at = *index.entry((c.db.clone(), c.table.clone())).or_insert_with(|| {
            tables.push(TableInfo { database: c.db, name: c.table, columns: vec![] });
            tables.len() - 1
        });
        tables[at].columns.push(c.column);
    }
    tables.sort_by_cached_key(|t| (sort_key(&t.database), sort_key(&t.name)));
    SchemaSnapshot { databases: databases.into_iter().collect(), tables }
}

/// Alphabetical order as people expect it: punctuation, digits, then letters ignoring case.
fn sort_key(s: &str) -> (Vec<(u8, char)>, String) {
    let key = s
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| (if c.is_alphabetic() { 2 } else { u8::from(c.is_numeric()) }, c))
        .collect();
    (key, s.to_string())
}

/// Runs `f` but gives up after [`CONNECT_TIMEOUT`].
pub async fn with_timeout<T>(host: &str, port: u16, f: impl Future<Output = Result<T>>) -> Result<T> {
    match tokio::time::timeout(CONNECT_TIMEOUT, f).await {
        Ok(r) => r,
        Err(_) => err(format!("Connection to {host}:{port} timed out")),
    }
}

/// One server connection as the pool sees it.
pub trait PooledConn: Send + Sized {
    /// Still usable after an error?
    fn healthy(&self) -> bool;
    fn in_transaction(&self) -> bool;
    fn check_alive(&mut self) -> impl Future<Output = bool> + Send;
}

/// A few connections per tab, so browsing the schema still works while a query runs. The most
/// recently used one is handed out first: statements run one after another share a session
/// (`SET`, `BEGIN` … `COMMIT`, temporary tables).
pub struct Pool<C> {
    idle: Mutex<Vec<(C, Instant)>>,
    permits: Semaphore,
}

/// Idle connections older than this are checked before use.
const CHECK_AFTER: Duration = Duration::from_secs(20);

impl<C: PooledConn> Default for Pool<C> {
    fn default() -> Self {
        Pool { idle: Mutex::new(vec![]), permits: Semaphore::new(5) }
    }
}

impl<C: PooledConn> Pool<C> {
    pub async fn run<T, F, Open>(
        &self,
        open: impl Fn() -> Open,
        f: impl FnOnce(&mut C) -> F,
    ) -> Result<T>
    where
        Open: Future<Output = Result<C>>,
        F: Future<Output = Result<T>>,
    {
        let mut lease = self.lease(open).await?;
        let out = f(lease.conn.as_mut().unwrap()).await;
        lease.give_back();
        out
    }

    pub async fn lease<Open>(&self, open: impl Fn() -> Open) -> Result<Lease<'_, C>>
    where
        Open: Future<Output = Result<C>>,
    {
        let permit = self.permits.acquire().await.map_err(|_| "Connection is closed")?;
        loop {
            let next = self.idle.lock().unwrap().pop();
            let Some((mut conn, since)) = next else { break };
            if since.elapsed() < CHECK_AFTER || conn.check_alive().await {
                return Ok(Lease { pool: self, conn: Some(conn), _permit: permit });
            }
            if conn.in_transaction() {
                return err(
                    "The connection was lost while a transaction was open, so the server rolled it back. \
                     Run it again from the start.",
                );
            }
        }
        Ok(Lease { pool: self, conn: Some(open().await?), _permit: permit })
    }

    pub fn close(&self) {
        self.permits.close();
        self.idle.lock().unwrap().clear();
    }
}

/// A borrowed connection. Dropped without `give_back` (error, cancelled query) it is closed.
pub struct Lease<'a, C: PooledConn> {
    pool: &'a Pool<C>,
    pub conn: Option<C>,
    _permit: SemaphorePermit<'a>,
}

impl<C: PooledConn> Lease<'_, C> {
    pub fn give_back(mut self) {
        if let Some(c) = self.conn.take() {
            if c.healthy() && !self.pool.permits.is_closed() {
                self.pool.idle.lock().unwrap().push((c, Instant::now()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str, q: &str) -> (String, Option<String>) {
        (s.into(), (!q.is_empty()).then(|| q.into()))
    }

    #[test]
    fn repeated_names_are_qualified_then_numbered() {
        assert_eq!(
            unique_column_names(&[n("id", "o"), n("id", "c"), n("name", "c"), n("id", "c"), n("x", ""), n("x", "")]),
            ["o.id", "c.id", "name", "c.id (2)", "x", "x (2)"]
        );
    }

    #[test]
    fn big_integers_stay_exact() {
        assert_eq!(int_value("42"), Value::from(42));
        assert_eq!(int_value("9223372036854775807"), Value::from("9223372036854775807"));
        assert_eq!(int_value("18446744073709551615"), Value::from("18446744073709551615"));
        assert_eq!(float_value("NaN"), Value::from("NaN"));
    }
}
