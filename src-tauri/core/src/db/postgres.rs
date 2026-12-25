use super::pgwire::{ident, lit, Field, PgConn, PgOptions, PgResult, Row};
use super::*;
use crate::types::*;
use std::sync::Arc;

const SYSTEM_SCHEMAS: [&str; 2] = ["pg_catalog", "information_schema"];

pub struct PostgresDriver {
    config: ConnectionConfig,
    password: Option<String>,
    pool: Pool<PgConn>,
    /// Table oid → names, cached per connection (cleared on introspect).
    relations: Mutex<HashMap<u32, Arc<Relation>>>,
}

struct Relation {
    schema: String,
    table: String,
    columns: HashMap<i16, String>,
}

pub async fn open_pg(config: &ConnectionConfig, password: Option<&str>, database: Option<&str>) -> Result<PgConn> {
    PgConn::connect(&PgOptions {
        host: &config.host,
        port: config.port,
        user: &config.user,
        password,
        database: database.or(config.database.as_deref()).filter(|d| !d.is_empty()),
        ssl: config.ssl.unwrap_or(false),
    })
    .await
}

pub fn text(row: &Row, i: usize) -> String {
    row.get(i).cloned().flatten().unwrap_or_default()
}
pub fn opt(row: &Row, i: usize) -> Option<String> {
    row.get(i).cloned().flatten()
}
pub fn flag(row: &Row, i: usize) -> bool {
    row.get(i).and_then(|v| v.as_deref()) == Some("t")
}
/// A column selected as `to_json(array)::text`.
pub fn list(row: &Row, i: usize) -> Vec<String> {
    opt(row, i).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn fk_action(code: &str) -> &'static str {
    match code {
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "NO ACTION",
    }
}

fn qualified(schema: Option<&str>, table: &str) -> String {
    match schema.filter(|s| !s.is_empty()) {
        Some(s) => format!("{}.{}", ident(s), ident(table)),
        None => ident(table),
    }
}

impl PostgresDriver {
    pub fn new(config: ConnectionConfig, password: Option<String>) -> Self {
        PostgresDriver { config, password, pool: Pool::default(), relations: Mutex::default() }
    }

    async fn lease(&self) -> Result<Lease<'_, PgConn>> {
        self.pool.lease(|| open_pg(&self.config, self.password.as_deref(), None)).await
    }

    /// Runs statements in one round trip; one result per statement.
    async fn run(&self, sql: &str) -> Result<Vec<PgResult>> {
        let mut lease = self.lease().await?;
        let out = lease.conn.as_mut().unwrap().simple(sql.as_bytes()).await;
        lease.give_back();
        out
    }

    async fn rows(&self, sql: &str) -> Result<Vec<Row>> {
        Ok(self.run(sql).await?.pop().map(|r| r.rows).unwrap_or_default())
    }

    pub async fn connect(&self) -> Result<()> {
        self.lease().await?.give_back();
        Ok(())
    }

    pub fn close(&self) {
        self.pool.close();
    }

    pub async fn query(&self, sql: &str) -> Result<QueryExec> {
        // Several statements give several results; the last one is shown.
        let last = self.run(sql).await?.pop().unwrap_or_default();
        let command = last.command().to_uppercase();
        if command != "SELECT" && (last.fields.is_empty() || last.rows.is_empty()) {
            let n = last.affected();
            let name = if command.is_empty() { "command" } else { &command };
            return Ok(QueryExec {
                affected_rows: Some(n),
                message: Some(format!("OK — {name} {n} row(s)")),
                ..Default::default()
            });
        }

        let relations = self.relations(&last.fields).await?;
        let rel = |f: &Field| relations.get(&f.table_oid);
        let named: Vec<_> = last.fields.iter().map(|f| (f.name.clone(), rel(f).map(|r| r.table.clone()))).collect();
        let origins = last
            .fields
            .iter()
            .map(|f| {
                let r = rel(f)?;
                Some(ColumnOrigin {
                    schema: r.schema.clone(),
                    table: r.table.clone(),
                    column: r.columns.get(&f.column_id)?.clone(),
                    instance: f.table_oid.to_string(),
                    alias: None,
                })
            })
            .collect();
        let types: Vec<u32> = last.fields.iter().map(|f| f.type_oid).collect();
        let rows = last
            .rows
            .into_iter()
            .map(|r| r.into_iter().zip(&types).map(|(v, t)| v.map_or(Value::Null, |v| decode(*t, v))).collect())
            .collect();
        Ok(QueryExec { columns: unique_column_names(&named), rows, origins, ..Default::default() })
    }

    /// Resolves result-column origins (table oid / column number) to names.
    async fn relations(&self, fields: &[Field]) -> Result<HashMap<u32, Arc<Relation>>> {
        let wanted: HashSet<u32> = fields.iter().map(|f| f.table_oid).filter(|id| *id > 0).collect();
        let missing: Vec<String> = {
            let cache = self.relations.lock().unwrap();
            wanted.iter().filter(|id| !cache.contains_key(id)).map(u32::to_string).collect()
        };
        if !missing.is_empty() {
            let rows = self
                .rows(&format!(
                    "SELECT c.oid, n.nspname, c.relname, a.attnum, a.attname
                     FROM pg_catalog.pg_class c
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                     WHERE c.oid IN ({})",
                    missing.join(",")
                ))
                .await
                // A failed transaction refuses every query: the result is then just read-only.
                .unwrap_or_default();
            let mut found: HashMap<u32, Relation> = HashMap::new();
            for r in rows {
                let (Ok(oid), Ok(num)) = (text(&r, 0).parse(), text(&r, 3).parse()) else { continue };
                found
                    .entry(oid)
                    .or_insert_with(|| Relation { schema: text(&r, 1), table: text(&r, 2), columns: HashMap::new() })
                    .columns
                    .insert(num, text(&r, 4));
            }
            let mut cache = self.relations.lock().unwrap();
            cache.extend(found.into_iter().map(|(k, v)| (k, Arc::new(v))));
        }
        let cache = self.relations.lock().unwrap();
        Ok(wanted.into_iter().filter_map(|id| Some((id, cache.get(&id)?.clone()))).collect())
    }

    pub async fn list_databases(&self) -> Result<Vec<String>> {
        let rows = self
            .rows("SELECT datname FROM pg_catalog.pg_database WHERE NOT datistemplate AND datallowconn ORDER BY datname")
            .await?;
        Ok(rows.iter().map(|r| text(r, 0)).collect())
    }

    pub async fn current_database(&self) -> Result<Option<String>> {
        Ok(self.rows("SELECT current_database()").await?.first().and_then(|r| opt(r, 0)))
    }

    pub async fn introspect(&self) -> Result<SchemaSnapshot> {
        self.relations.lock().unwrap().clear();
        let mut res = self
            .run(
                "SELECT table_schema, table_name, column_name, data_type, is_nullable
                 FROM information_schema.columns
                 WHERE table_schema NOT IN ('pg_catalog','information_schema')
                 ORDER BY table_schema, table_name, ordinal_position;
                 SELECT n.nspname, c.relname, a.attname
                 FROM pg_catalog.pg_index i
                 JOIN pg_catalog.pg_class c ON c.oid = i.indrelid
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = ANY(i.indkey)
                 WHERE i.indisprimary",
            )
            .await?;
        let pks: HashSet<_> = res.pop().unwrap_or_default().rows.into_iter().collect();
        let cols = res.pop().unwrap_or_default().rows;
        let flat = cols
            .into_iter()
            .map(|r| FlatColumn {
                column: ColumnInfo {
                    name: text(&r, 2),
                    data_type: text(&r, 3),
                    nullable: text(&r, 4).eq_ignore_ascii_case("YES"),
                    is_primary_key: pks.contains(&r[..3]),
                },
                db: text(&r, 0),
                table: text(&r, 1),
            })
            .collect();
        Ok(build_snapshot(flat, &SYSTEM_SCHEMAS))
    }

    /// `schema` is what the UI calls the database of a PostgreSQL table (e.g. `public`).
    pub async fn describe_table(&self, schema: &str, table: &str) -> Result<TableStructure> {
        let found = self.load_structures(Some((schema, table))).await?;
        Ok(found.into_iter().next().unwrap_or_else(|| TableStructure::empty(schema, table)))
    }

    /// Every base table of all user schemas (`TableStructure::database` holds the schema).
    pub async fn describe_database(&self) -> Result<Vec<TableStructure>> {
        self.load_structures(None).await
    }

    async fn load_structures(&self, only: Option<(&str, &str)>) -> Result<Vec<TableStructure>> {
        let filter = match only {
            Some((s, t)) => format!("n.nspname = {} AND c.relname = {}", lit(s), lit(t)),
            None => r"n.nspname NOT IN ('pg_catalog','information_schema') AND n.nspname !~ '^pg_'".to_string(),
        };
        let mut res = self
            .run(&format!(
                "SELECT n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod),
                        NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid),
                        EXISTS (SELECT 1 FROM pg_index i
                                WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey)),
                        CASE a.attidentity WHEN 'a' THEN 'identity always'
                                           WHEN 'd' THEN 'identity by default' ELSE '' END,
                        col_description(c.oid, a.attnum)
                 FROM pg_attribute a
                 JOIN pg_class c ON c.oid = a.attrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 WHERE {filter} AND c.relkind IN ('r','p') AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY n.nspname, c.relname, a.attnum;
                 SELECT n.nspname, c.relname, ic.relname, ix.indisunique, ix.indisprimary, am.amname,
                        pg_get_indexdef(ix.indexrelid),
                        to_json(ARRAY(SELECT a.attname::text FROM unnest(ix.indkey::int2[]) WITH ORDINALITY k(attnum, ord)
                              JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum ORDER BY k.ord))::text
                 FROM pg_index ix
                 JOIN pg_class c ON c.oid = ix.indrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_class ic ON ic.oid = ix.indexrelid
                 JOIN pg_am am ON am.oid = ic.relam
                 WHERE {filter} AND c.relkind IN ('r','p')
                 ORDER BY n.nspname, c.relname, ic.relname;
                 SELECT n.nspname, c.relname, con.conname, rn.nspname, rc.relname,
                        to_json(ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY k(attnum, ord)
                              JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum ORDER BY k.ord))::text,
                        to_json(ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY k(attnum, ord)
                              JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.attnum ORDER BY k.ord))::text,
                        con.confupdtype::text, con.confdeltype::text, con.condeferrable, con.condeferred
                 FROM pg_constraint con
                 JOIN pg_class c ON c.oid = con.conrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_class rc ON rc.oid = con.confrelid
                 JOIN pg_namespace rn ON rn.oid = rc.relnamespace
                 WHERE con.contype = 'f' AND {filter}
                 ORDER BY n.nspname, c.relname, con.conname"
            ))
            .await?;
        let fks = res.pop().unwrap_or_default().rows;
        let idx = res.pop().unwrap_or_default().rows;
        let cols = res.pop().unwrap_or_default().rows;

        let mut tables: Vec<TableStructure> = vec![];
        let mut at: HashMap<(String, String), usize> = HashMap::new();
        for r in cols {
            let key = (text(&r, 0), text(&r, 1));
            let i = *at.entry(key).or_insert_with_key(|(s, t)| {
                tables.push(TableStructure { foreign_keys: Some(vec![]), ..TableStructure::empty(s, t) });
                tables.len() - 1
            });
            tables[i].columns.push(ColumnDetail {
                name: text(&r, 2),
                column_type: text(&r, 3),
                nullable: flag(&r, 4),
                default: opt(&r, 5),
                is_primary_key: flag(&r, 6),
                extra: text(&r, 7),
                comment: opt(&r, 8).filter(|c| !c.is_empty()),
            });
        }
        for r in idx {
            let Some(&i) = at.get(&(text(&r, 0), text(&r, 1))) else { continue };
            tables[i].indexes.push(IndexDetail {
                name: text(&r, 2),
                columns: list(&r, 7),
                unique: flag(&r, 3),
                primary: flag(&r, 4),
                index_type: text(&r, 5),
                sub_parts: None,
                definition: opt(&r, 6),
            });
        }
        for r in fks {
            let Some(&i) = at.get(&(text(&r, 0), text(&r, 1))) else { continue };
            let deferrable = match (flag(&r, 9), flag(&r, 10)) {
                (true, true) => "DEFERRABLE INITIALLY DEFERRED",
                (true, false) => "DEFERRABLE",
                _ => "",
            };
            tables[i].foreign_keys.get_or_insert_default().push(ForeignKeyDetail {
                name: text(&r, 2),
                columns: list(&r, 5),
                ref_schema: text(&r, 3),
                ref_table: text(&r, 4),
                ref_columns: list(&r, 6),
                on_update: fk_action(&text(&r, 7)).into(),
                on_delete: fk_action(&text(&r, 8)).into(),
                deferrable: Some(deferrable.into()),
            });
        }
        Ok(tables)
    }

    /// PostgreSQL DDL is transactional: the whole script commits or rolls back.
    pub async fn execute_script(&self, statements: &[String]) -> Result<ScriptResult> {
        let total = statements.len();
        let mut lease = self.lease().await?;
        let conn = lease.conn.as_mut().unwrap();
        conn.exec("BEGIN").await?;
        for (index, sql) in statements.iter().enumerate() {
            if let Err(e) = conn.exec(sql).await {
                let _ = conn.exec("ROLLBACK").await;
                lease.give_back();
                let error = Some(ScriptError { index, message: e.to_string() });
                return Ok(ScriptResult { total, executed: 0, rolled_back: true, error });
            }
        }
        conn.exec("COMMIT").await?;
        lease.give_back();
        Ok(ScriptResult { total, executed: total, rolled_back: false, error: None })
    }

    pub async fn update(&self, payload: &UpdatePayload) -> Result<u64> {
        let mut lease = self.lease().await?;
        let conn = lease.conn.as_mut().unwrap();
        conn.exec("BEGIN").await?;
        let out = match update_all(conn, payload).await {
            Ok(n) => conn.exec("COMMIT").await.map(|_| n),
            Err(e) => {
                let _ = conn.exec("ROLLBACK").await;
                Err(e)
            }
        };
        lease.give_back();
        out
    }
}

async fn update_all(conn: &mut PgConn, payload: &UpdatePayload) -> Result<u64> {
    let mut updated = 0;
    for target in &payload.targets {
        if target.primary_key.is_empty() {
            return err(format!("{} has no primary key", target.table));
        }
        let table = qualified(target.database.as_deref(), &target.table);
        // Array values reach us the way the grid shows them (JSON); these columns need them back
        // in PostgreSQL's own notation.
        let arrays: HashSet<String> = conn
            .params(
                "SELECT a.attname FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
                 WHERE a.attrelid = to_regclass($1) AND a.attnum > 0 AND t.typcategory = 'A'",
                &[Some(table.clone())],
            )
            .await?
            .rows
            .iter()
            .map(|r| text(r, 0))
            .collect();
        let param = |column: &str, v: &Value| to_param(v, arrays.contains(column));
        let filter: Vec<String> = target
            .primary_key
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} IS NOT DISTINCT FROM ${}", ident(k), i + 2))
            .collect();
        for change in &target.changes {
            let sql =
                format!("UPDATE {table} SET {} = $1 WHERE {}", ident(&change.column), filter.join(" AND "));
            let mut values = vec![param(&change.column, &change.value)];
            for k in &target.primary_key {
                let Some(v) = change.pk.get(k) else {
                    return err(format!("Missing value for key column {k}"));
                };
                values.push(param(k, v));
            }
            let n = conn.params(&sql, &values).await?.affected();
            // A primary key matches at most one row; anything else means the key is wrong.
            if n > 1 {
                return err(format!("Update on {} matched {n} rows — rolled back", target.table));
            }
            updated += n;
        }
    }
    Ok(updated)
}

fn to_param(v: &Value, array: bool) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) if array => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(items)) => Some(array_literal(&items)),
            _ => Some(s.clone()),
        },
        Value::String(s) => Some(s.clone()),
        Value::Array(items) if array => Some(array_literal(items)),
        other => Some(other.to_string()),
    }
}

fn array_literal(items: &[Value]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|v| match v {
            Value::Null => "NULL".into(),
            Value::Array(inner) => array_literal(inner),
            other => {
                let s = match other {
                    Value::String(s) => s.clone(),
                    o => o.to_string(),
                };
                format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// Turns the server's text into the value the grid shows. Anything not listed stays as text,
/// exactly as PostgreSQL printed it.
fn decode(oid: u32, v: String) -> Value {
    match oid {
        16 => Value::Bool(v == "t"),
        21 | 23 | 26 => int_value(&v),
        700 | 701 => float_value(&v),
        114 | 3802 => json_value(&v),
        _ => match element_type(oid) {
            Some(el) => parse_array(el, &v).unwrap_or(Value::String(v)),
            None => Value::String(v),
        },
    }
}

/// Element type of the built-in array types.
fn element_type(array: u32) -> Option<u32> {
    Some(match array {
        1000 => 16,
        1005 => 21,
        1007 => 23,
        1028 => 26,
        1021 => 700,
        1022 => 701,
        199 => 114,
        3807 => 3802,
        // int8, numeric, text, varchar, char, name, uuid, bytea, dates and times, inet, cidr…
        1016 | 1231 | 1009 | 1015 | 1014 | 1002 | 1003 | 2951 | 1001 | 1182 | 1115 | 1185 | 1183 | 1270
        | 1187 | 1041 | 651 | 1040 => 25,
        _ => return None,
    })
}

/// Parses `{1,2}`, `{{a,b},{c,NULL}}` or `[0:1]={x,"y z"}`.
fn parse_array(el: u32, s: &str) -> Option<Value> {
    let body = if s.starts_with('[') { s.split_once('=')?.1 } else { s };
    let mut it = body.chars().peekable();
    let out = array_level(el, &mut it)?;
    it.next().is_none().then_some(out)
}

fn array_level(el: u32, it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<Value> {
    if it.next()? != '{' {
        return None;
    }
    let mut items = vec![];
    if it.peek() == Some(&'}') {
        it.next();
        return Some(Value::Array(items));
    }
    loop {
        match it.peek()? {
            '{' => items.push(array_level(el, it)?),
            '"' => {
                it.next();
                let mut s = String::new();
                loop {
                    match it.next()? {
                        '\\' => s.push(it.next()?),
                        '"' => break,
                        c => s.push(c),
                    }
                }
                items.push(decode(el, s));
            }
            _ => {
                let mut s = String::new();
                while let Some(c) = it.next_if(|c| !matches!(c, ',' | '}')) {
                    s.push(c);
                }
                items.push(if s == "NULL" { Value::Null } else { decode(el, s) });
            }
        }
        match it.next()? {
            ',' => {}
            '}' => return Some(Value::Array(items)),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn arrays_round_trip() {
        assert_eq!(decode(1007, "{1,2,NULL}".into()), json!([1, 2, null]));
        assert_eq!(decode(1009, r#"{a,"b c","q\"x","NULL",NULL}"#.into()), json!(["a", "b c", "q\"x", "NULL", null]));
        assert_eq!(decode(1007, "{{1,2},{3,4}}".into()), json!([[1, 2], [3, 4]]));
        assert_eq!(decode(1007, "[0:1]={7,8}".into()), json!([7, 8]));
        assert_eq!(decode(1007, "{}".into()), json!([]));
        assert_eq!(decode(1016, "{9223372036854775807}".into()), json!(["9223372036854775807"]));
        assert_eq!(to_param(&json!(r#"["a b",null,"q\"x"]"#), true).unwrap(), r#"{"a b",NULL,"q\"x"}"#);
        assert_eq!(to_param(&json!("{1,2}"), true).unwrap(), "{1,2}");
        assert_eq!(to_param(&json!("[1]"), false).unwrap(), "[1]");
    }

    #[test]
    fn precise_values_stay_text() {
        assert_eq!(decode(20, "9007199254740993".into()), json!("9007199254740993"));
        assert_eq!(decode(1700, "1.10".into()), json!("1.10"));
        assert_eq!(decode(1082, "2026-01-15".into()), json!("2026-01-15"));
    }
}
