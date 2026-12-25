use super::*;
use crate::types::*;
use mysql_async::consts::{ColumnType, StatusFlags};
use mysql_async::prelude::Queryable;
use mysql_async::{Column, Conn, OptsBuilder, SslOpts, Value as MyValue};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

const SYSTEM_SCHEMAS: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];
/// Character set number the server reports for binary data.
const BINARY_CHARSET: u16 = 63;

pub type Row = Vec<Option<String>>;

pub fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// A string literal that means the same whatever `sql_mode` is.
pub fn lit(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    format!("_utf8mb4 0x{}", hex(s.as_bytes()))
}

pub fn hex(b: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(DIGITS[(x >> 4) as usize] as char);
        s.push(DIGITS[(x & 15) as usize] as char);
    }
    s
}

pub async fn open_mysql(config: &ConnectionConfig, password: Option<&str>, database: Option<&str>) -> Result<Conn> {
    // TLS checks the certificate but, as before, not that it names this host.
    let ssl = config
        .ssl
        .unwrap_or(false)
        .then(|| SslOpts::default().with_danger_skip_domain_validation(true));
    let opts = OptsBuilder::default()
        .ip_or_hostname(config.host.as_str())
        .tcp_port(config.port)
        .user(Some(config.user.as_str()))
        .pass(password)
        .db_name(database.filter(|d| !d.is_empty()))
        .prefer_socket(false)
        // Count matched rows, so saving an unchanged value still counts as updated.
        .client_found_rows(true)
        .ssl_opts(ssl);
    with_timeout(&config.host, config.port, async {
        Conn::new(opts).await.map_err(|e| match e {
            mysql_async::Error::Io(mysql_async::IoError::Io(io)) => {
                format!("Could not connect to {}:{} — {io}", config.host, config.port).into()
            }
            other => other.into(),
        })
    })
    .await
}

/// Runs one statement and returns its rows as text.
pub async fn fetch(conn: &mut Conn, sql: &str) -> Result<Vec<Row>> {
    let mut res = conn.query_iter(sql).await?;
    let mut out = vec![];
    while let Some(row) = res.next().await? {
        out.push(
            row.unwrap()
                .into_iter()
                .map(|v| match v {
                    MyValue::Bytes(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                    _ => None,
                })
                .collect(),
        );
    }
    res.drop_result().await?;
    Ok(out)
}

pub fn text(r: &Row, i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

/// Position of a column by name, for `SHOW CREATE …` whose layout differs per object.
pub async fn fetch_named(conn: &mut Conn, sql: &str, column: &str) -> Result<Option<String>> {
    let mut res = conn.query_iter(sql).await?;
    let at = res.columns_ref().iter().position(|c| c.name_str().eq_ignore_ascii_case(column));
    let mut out = None;
    while let Some(row) = res.next().await? {
        if let (Some(i), None) = (at, &out) {
            out = Some(row.unwrap().swap_remove(i));
        }
    }
    res.drop_result().await?;
    Ok(match out {
        Some(MyValue::Bytes(b)) => Some(String::from_utf8_lossy(&b).into_owned()),
        _ => None,
    })
}

/// A connection plus the state the pool needs to know.
pub struct MyConn {
    conn: Conn,
    broken: bool,
}

impl PooledConn for MyConn {
    fn healthy(&self) -> bool {
        !self.broken
    }
    fn in_transaction(&self) -> bool {
        self.conn
            .last_ok_packet()
            .is_some_and(|p| p.status_flags().contains(StatusFlags::SERVER_STATUS_IN_TRANS))
    }
    async fn check_alive(&mut self) -> bool {
        matches!(tokio::time::timeout(Duration::from_secs(5), self.conn.ping()).await, Ok(Ok(())))
    }
}

pub struct MySqlDriver {
    config: ConnectionConfig,
    password: Option<String>,
    pool: Pool<MyConn>,
    maria: OnceLock<bool>,
    closed: AtomicBool,
}

impl MySqlDriver {
    pub fn new(config: ConnectionConfig, password: Option<String>) -> Self {
        MySqlDriver {
            config,
            password,
            pool: Pool::default(),
            maria: OnceLock::new(),
            closed: AtomicBool::new(false),
        }
    }

    async fn lease(&self) -> Result<Lease<'_, MyConn>> {
        if self.closed.load(Ordering::Relaxed) {
            return err("Connection is closed");
        }
        self.pool
            .lease(|| async {
                let db = self.config.database.as_deref();
                let conn = open_mysql(&self.config, self.password.as_deref(), db).await?;
                Ok(MyConn { conn, broken: false })
            })
            .await
    }

    /// Runs `f` on a pooled connection; the connection is kept unless the error broke it.
    async fn with<T>(&self, f: impl AsyncFnOnce(&mut Conn) -> Result<T>) -> Result<T> {
        let mut lease = self.lease().await?;
        let c = lease.conn.as_mut().unwrap();
        let out = f(&mut c.conn).await;
        // An error reply leaves the connection usable; anything else closes it.
        if out.is_err() {
            c.broken = tokio::time::timeout(Duration::from_secs(5), c.conn.ping()).await.map_or(true, |r| r.is_err());
        }
        lease.give_back();
        out
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Row>> {
        self.with(async |c| fetch(c, sql).await).await
    }

    pub async fn connect(&self) -> Result<()> {
        self.lease().await?.give_back();
        Ok(())
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.pool.close();
    }

    pub async fn query(&self, sql: &str) -> Result<QueryExec> {
        check_single_statement(sql)?;
        self.with(async |c| run_query(c, sql).await).await
    }

    pub async fn list_databases(&self) -> Result<Vec<String>> {
        let rows = self.rows("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME").await?;
        Ok(rows
            .iter()
            .map(|r| text(r, 0))
            .filter(|n| !SYSTEM_SCHEMAS.contains(&n.to_lowercase().as_str()))
            .collect())
    }

    pub async fn current_database(&self) -> Result<Option<String>> {
        Ok(self.rows("SELECT DATABASE()").await?.first().and_then(|r| r[0].clone()))
    }

    pub async fn introspect(&self, scope: Option<&str>) -> Result<SchemaSnapshot> {
        let filter = scope.map(|d| format!("WHERE c.TABLE_SCHEMA = {}", lit(d))).unwrap_or_default();
        let rows = self
            .rows(&format!(
                "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, c.COLUMN_NAME, c.DATA_TYPE, c.IS_NULLABLE, c.COLUMN_KEY
                 FROM information_schema.COLUMNS c {filter}
                 ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION"
            ))
            .await?;
        let flat = rows
            .iter()
            .map(|r| FlatColumn {
                db: text(r, 0),
                table: text(r, 1),
                column: ColumnInfo {
                    name: text(r, 2),
                    data_type: text(r, 3),
                    nullable: text(r, 4).eq_ignore_ascii_case("YES"),
                    is_primary_key: text(r, 5).eq_ignore_ascii_case("PRI"),
                },
            })
            .collect();
        Ok(build_snapshot(flat, &SYSTEM_SCHEMAS))
    }

    async fn is_maria(&self) -> Result<bool> {
        if let Some(m) = self.maria.get() {
            return Ok(*m);
        }
        let v = self.rows("SELECT VERSION()").await?.first().map(|r| text(r, 0)).unwrap_or_default();
        Ok(*self.maria.get_or_init(|| v.to_lowercase().contains("mariadb")))
    }

    pub async fn describe_table(&self, database: &str, table: &str) -> Result<TableStructure> {
        let found = self.load_structures(database, Some(table)).await?;
        Ok(found.into_iter().next().unwrap_or_else(|| TableStructure::empty(database, table)))
    }

    pub async fn describe_database(&self, database: &str) -> Result<Vec<TableStructure>> {
        self.load_structures(database, None).await
    }

    /// Columns, indexes and foreign keys of one table, or of every base table of `database`.
    async fn load_structures(&self, database: &str, table: Option<&str>) -> Result<Vec<TableStructure>> {
        let maria = self.is_maria().await?;
        let db = lit(database);
        let only = |alias: &str| table.map(|t| format!("AND {alias}.TABLE_NAME = {}", lit(t))).unwrap_or_default();
        let cols = self
            .rows(&format!(
                "SELECT c.TABLE_NAME, c.COLUMN_NAME, c.COLUMN_TYPE, c.IS_NULLABLE, c.COLUMN_DEFAULT,
                        c.COLUMN_KEY, c.EXTRA, c.COLUMN_COMMENT
                 FROM information_schema.COLUMNS c
                 JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME
                 WHERE c.TABLE_SCHEMA = {db} {} AND t.TABLE_TYPE = 'BASE TABLE'
                 ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION",
                only("c")
            ))
            .await?;
        let idx = self
            .rows(&format!(
                "SELECT c.TABLE_NAME, c.INDEX_NAME, c.COLUMN_NAME, c.NON_UNIQUE, c.INDEX_TYPE, c.SUB_PART
                 FROM information_schema.STATISTICS c WHERE c.TABLE_SCHEMA = {db} {}
                 ORDER BY c.TABLE_NAME, c.INDEX_NAME, c.SEQ_IN_INDEX",
                only("c")
            ))
            .await?;
        let fks = self
            .rows(&format!(
                "SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA,
                        k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE
                 FROM information_schema.KEY_COLUMN_USAGE k
                 JOIN information_schema.REFERENTIAL_CONSTRAINTS r
                   ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA
                  AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME
                 WHERE k.TABLE_SCHEMA = {db} {} AND k.REFERENCED_TABLE_NAME IS NOT NULL
                 ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
                only("k")
            ))
            .await?;

        let mut tables: Vec<TableStructure> = vec![];
        let mut at: HashMap<String, usize> = HashMap::new();
        for r in cols {
            let i = *at.entry(text(&r, 0)).or_insert_with_key(|name| {
                tables.push(TableStructure { foreign_keys: Some(vec![]), ..TableStructure::empty(database, name) });
                tables.len() - 1
            });
            tables[i].columns.push(ColumnDetail {
                name: text(&r, 1),
                column_type: text(&r, 2),
                nullable: text(&r, 3).eq_ignore_ascii_case("YES"),
                default: normalize_default(r[4].clone(), maria),
                is_primary_key: text(&r, 5).eq_ignore_ascii_case("PRI"),
                extra: text(&r, 6),
                comment: r[7].clone().filter(|c| !c.is_empty()),
            });
        }
        for r in idx {
            let Some(&i) = at.get(&text(&r, 0)) else { continue }; // views / filtered out
            let name = text(&r, 1);
            let list = &mut tables[i].indexes;
            let pos = list.iter().position(|x| x.name == name).unwrap_or_else(|| {
                list.push(IndexDetail {
                    primary: name == "PRIMARY",
                    name,
                    columns: vec![],
                    unique: text(&r, 3) == "0",
                    index_type: text(&r, 4),
                    sub_parts: Some(vec![]),
                    definition: None,
                });
                list.len() - 1
            });
            list[pos].columns.push(text(&r, 2));
            let part = r[5].as_deref().and_then(|n| n.parse().ok());
            list[pos].sub_parts.get_or_insert_default().push(part);
        }
        for r in fks {
            let Some(&i) = at.get(&text(&r, 0)) else { continue };
            let name = text(&r, 1);
            let list = tables[i].foreign_keys.get_or_insert_default();
            let pos = list.iter().position(|x| x.name == name).unwrap_or_else(|| {
                list.push(ForeignKeyDetail {
                    name,
                    columns: vec![],
                    ref_schema: text(&r, 3),
                    ref_table: text(&r, 4),
                    ref_columns: vec![],
                    on_update: text(&r, 6),
                    on_delete: text(&r, 7),
                    deferrable: None,
                });
                list.len() - 1
            });
            list[pos].columns.push(text(&r, 2));
            list[pos].ref_columns.push(text(&r, 5));
        }
        Ok(tables)
    }

    pub async fn show_create_tables(&self, database: &str, tables: &[String]) -> Result<Vec<(String, String)>> {
        self.with(async |c| {
            let mut out = vec![];
            for t in tables {
                let sql = format!("SHOW CREATE TABLE {}.{}", quote_ident(database), quote_ident(t));
                if let Some(ddl) = fetch_named(c, &sql, "Create Table").await? {
                    out.push((t.clone(), ddl));
                }
            }
            Ok(out)
        })
        .await
    }

    /// MySQL commits each DDL statement on its own, so this stops at the first error.
    pub async fn execute_script(&self, statements: &[String]) -> Result<ScriptResult> {
        self.with(async |c| {
            let total = statements.len();
            for (index, sql) in statements.iter().enumerate() {
                if let Err(e) = c.query_drop(sql.as_str()).await {
                    let error = Some(ScriptError { index, message: crate::error::Error::from(e).to_string() });
                    return Ok(ScriptResult { total, executed: index, rolled_back: false, error });
                }
            }
            Ok(ScriptResult { total, executed: total, rolled_back: false, error: None })
        })
        .await
    }

    pub async fn update(&self, payload: &UpdatePayload) -> Result<u64> {
        self.with(async |c| {
            c.query_drop("START TRANSACTION").await?;
            match update_all(c, payload).await {
                Ok(n) => {
                    c.query_drop("COMMIT").await?;
                    Ok(n)
                }
                Err(e) => {
                    let _ = c.query_drop("ROLLBACK").await;
                    Err(e)
                }
            }
        })
        .await
    }
}

/// The server would run every statement of `a; b`. The editor runs its whole text when nothing is
/// selected, so on MySQL — where most statements can't be rolled back — ask for one at a time.
fn check_single_statement(sql: &str) -> Result<()> {
    let mut splitter = crate::backup::splitter::SqlSplitter::new(DbType::Mysql);
    let mut parts = splitter.push(sql.as_bytes());
    parts.extend(splitter.end());
    if parts.len() < 2 {
        return Ok(());
    }
    // Routine bodies legitimately contain `;`.
    let head = String::from_utf8_lossy(&parts[0]);
    let head = crate::backup::strip_leading_comments(&head);
    let body = regex::Regex::new(r"(?is)^(CREATE|ALTER)\b.*?\b(PROCEDURE|FUNCTION|TRIGGER|EVENT)\b|^BEGIN\s+NOT\s+ATOMIC\b")
        .unwrap();
    if body.is_match(head) {
        return Ok(());
    }
    err("MySQL runs one statement at a time here. Select the statement you want to run.")
}

async fn run_query(conn: &mut Conn, sql: &str) -> Result<QueryExec> {
    let mut res = conn.query_iter(sql).await?;
    let mut shown: Option<(std::sync::Arc<[Column]>, Vec<Vec<Value>>)> = None;
    let mut affected = res.affected_rows();
    let mut info = res.info().into_owned();
    // CALL returns several result sets; show the first one, but read them all.
    loop {
        let cols = res.columns().filter(|c| !c.is_empty());
        let keep = shown.is_none() && cols.is_some();
        let mut rows = vec![];
        while let Some(row) = res.next().await? {
            if keep {
                let cols = row.columns();
                rows.push(row.unwrap().into_iter().zip(cols.iter()).map(|(v, c)| decode(v, c)).collect());
            }
        }
        if let (true, Some(cols)) = (keep, cols) {
            shown = Some((cols, rows));
        }
        if res.is_empty() {
            break;
        }
        affected = res.affected_rows();
        info = res.info().into_owned();
    }

    let Some((cols, rows)) = shown else {
        let detail = if info.is_empty() { String::new() } else { format!(" ({info})") };
        return Ok(QueryExec {
            affected_rows: Some(affected),
            message: Some(format!("OK — {affected} row(s) affected{detail}")),
            ..Default::default()
        });
    };
    let named: Vec<_> = cols.iter().map(|c| (c.name_str().into_owned(), Some(c.table_str().into_owned()))).collect();
    let origins = cols
        .iter()
        .map(|c| {
            let (table, column) = (c.org_table_str(), c.org_name_str());
            if table.is_empty() || column.is_empty() {
                return None;
            }
            Some(ColumnOrigin {
                schema: c.schema_str().into_owned(),
                table: table.into_owned(),
                column: column.into_owned(),
                instance: format!("{}.{}", c.schema_str(), c.table_str()),
                alias: Some(c.table_str().into_owned()),
            })
        })
        .collect();
    Ok(QueryExec { columns: unique_column_names(&named), rows, origins, ..Default::default() })
}

fn decode(v: MyValue, col: &Column) -> Value {
    use ColumnType::*;
    let MyValue::Bytes(b) = v else { return Value::Null };
    let utf8 = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    match col.column_type() {
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONGLONG
        | MYSQL_TYPE_YEAR => int_value(&utf8(&b)),
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => float_value(&utf8(&b)),
        MYSQL_TYPE_BIT => {
            let n = b.iter().fold(0u64, |n, x| (n << 8) | u64::from(*x));
            int_value(&n.to_string())
        }
        MYSQL_TYPE_JSON => json_value(&utf8(&b)),
        MYSQL_TYPE_GEOMETRY => geometry(&b).unwrap_or_else(|| Value::String(format!("0x{}", hex(&b)))),
        MYSQL_TYPE_STRING | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_VARCHAR | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB
            if col.character_set() == BINARY_CHARSET =>
        {
            Value::String(binary_text(&b))
        }
        _ => Value::String(utf8(&b)),
    }
}

/// Binary data that is readable text is shown as text, everything else as `0x…`. [`my_value`]
/// reverses this when the value is written back.
fn binary_text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) if !s.starts_with("0x") && !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) => {
            s.to_string()
        }
        _ => format!("0x{}", hex(b)),
    }
}

/// MySQL geometry: 4-byte SRID, then WKB.
fn geometry(b: &[u8]) -> Option<Value> {
    struct Wkb<'a>(&'a [u8]);
    impl Wkb<'_> {
        fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
            let (head, rest) = self.0.split_first_chunk::<N>()?;
            self.0 = rest;
            Some(*head)
        }
        fn count(&mut self, le: bool) -> Option<u32> {
            let b = self.take::<4>()?;
            Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
        }
        fn point(&mut self, le: bool) -> Option<Value> {
            let mut n = || {
                let b = self.take::<8>()?;
                Some(if le { f64::from_le_bytes(b) } else { f64::from_be_bytes(b) })
            };
            Some(serde_json::json!({ "x": n()?, "y": n()? }))
        }
        fn many(&mut self, le: bool, item: fn(&mut Self, bool) -> Option<Value>) -> Option<Value> {
            let n = self.count(le)?;
            let mut out = vec![];
            for _ in 0..n {
                out.push(item(self, le)?);
            }
            Some(Value::Array(out))
        }
        fn shape(&mut self) -> Option<Value> {
            let le = self.take::<1>()?[0] == 1;
            match self.count(le)? {
                1 => self.point(le),
                2 => self.many(le, Self::point),
                3 => self.many(le, |s, le| s.many(le, Self::point)),
                4..=7 => self.many(le, |s, _| s.shape()),
                _ => None,
            }
        }
    }
    let mut w = Wkb(b.get(4..)?);
    let v = w.shape()?;
    w.0.is_empty().then_some(v)
}

/// What an updated column stores, as far as writing literals is concerned.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Binary,
    Bit,
}

fn my_value(v: &Value, kind: Kind) -> Result<String> {
    Ok(match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => u8::from(*b).to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => match (kind, s.strip_prefix("0x")) {
            (Kind::Bit, _) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.clone(),
            (Kind::Binary | Kind::Bit, Some(h)) if h.len() % 2 == 0 && h.bytes().all(|b| b.is_ascii_hexdigit()) => {
                if h.is_empty() { "X''".into() } else { s.clone() }
            }
            (Kind::Binary | Kind::Bit, Some(_)) => return err(format!("\"{s}\" is not a valid hexadecimal value")),
            _ => lit(s),
        },
        other => lit(&other.to_string()),
    })
}

async fn update_all(conn: &mut Conn, payload: &UpdatePayload) -> Result<u64> {
    let mut updated = 0;
    for target in &payload.targets {
        if target.primary_key.is_empty() {
            return err(format!("{} has no primary key", target.table));
        }
        let db = target.database.as_deref().filter(|d| !d.is_empty());
        let table = match db {
            Some(d) => format!("{}.{}", quote_ident(d), quote_ident(&target.table)),
            None => quote_ident(&target.table),
        };
        let kinds: HashMap<String, Kind> = fetch(
            conn,
            &format!(
                "SELECT COLUMN_NAME, DATA_TYPE FROM information_schema.COLUMNS
                 WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}",
                db.map_or("DATABASE()".into(), lit),
                lit(&target.table)
            ),
        )
        .await?
        .iter()
        .map(|r| {
            let kind = match text(r, 1).to_lowercase().as_str() {
                "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => Kind::Binary,
                "bit" => Kind::Bit,
                _ => Kind::Plain,
            };
            (text(r, 0).to_lowercase(), kind)
        })
        .collect();
        let value = |column: &str, v: &Value| {
            my_value(v, kinds.get(&column.to_lowercase()).copied().unwrap_or(Kind::Plain))
        };
        for change in &target.changes {
            let mut filter = vec![];
            for k in &target.primary_key {
                let Some(v) = change.pk.get(k) else {
                    return err(format!("Missing value for key column {k}"));
                };
                filter.push(format!("{} <=> {}", quote_ident(k), value(k, v)?));
            }
            let res = conn
                .query_iter(format!(
                    "UPDATE {table} SET {} = {} WHERE {}",
                    quote_ident(&change.column),
                    value(&change.column, &change.value)?,
                    filter.join(" AND ")
                ))
                .await?;
            let n = res.affected_rows();
            res.drop_result().await?;
            // A primary key matches at most one row; anything else means the key is wrong.
            if n > 1 {
                return err(format!("Update on {} matched {n} rows — rolled back", target.table));
            }
            updated += n;
        }
    }
    Ok(updated)
}

/// MariaDB 10.2.7+ reports defaults as SQL literals (`'abc'`, `NULL`, `current_timestamp()`);
/// MySQL reports the raw value. Normalize to MySQL's form.
fn normalize_default(def: Option<String>, maria: bool) -> Option<String> {
    let v = def?;
    if !maria {
        return Some(v);
    }
    if v == "NULL" {
        return None;
    }
    match v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        Some(inner) => Some(inner.replace("''", "'")),
        None => Some(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_statement_at_a_time() {
        for ok in [
            "SELECT 1;",
            "SELECT ';' ; -- done; really",
            "CREATE DEFINER=`a`@`b` PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
            "/* x; */ SELECT 1",
        ] {
            assert!(check_single_statement(ok).is_ok(), "{ok}");
        }
        for bad in ["SELECT 1; DELETE FROM t", "CREATE TABLE a(x int); DROP TABLE b"] {
            assert!(check_single_statement(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn binary_values_round_trip() {
        assert_eq!(binary_text(b"hello"), "hello");
        assert_eq!(binary_text(&[0, 255]), "0x00ff");
        assert_eq!(binary_text(b"0x41"), "0x30783431");
        assert_eq!(my_value(&json!("0x00ff"), Kind::Binary).unwrap(), "0x00ff");
        assert_eq!(my_value(&json!("0x00ff"), Kind::Plain).unwrap(), "_utf8mb4 0x307830306666");
        assert!(my_value(&json!("0x0"), Kind::Binary).is_err());
        assert_eq!(my_value(&json!("5"), Kind::Bit).unwrap(), "5");
    }

    #[test]
    fn maria_defaults() {
        let n = |s: &str| normalize_default(Some(s.into()), true);
        assert_eq!(n("NULL"), None);
        assert_eq!(n("'it''s'").as_deref(), Some("it's"));
        assert_eq!(n("current_timestamp()").as_deref(), Some("current_timestamp()"));
    }
}
