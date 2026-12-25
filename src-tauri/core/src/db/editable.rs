//! Decides which result columns can be edited inline and where each one is stored.
//!
//! Uses the column origins reported by the server (base table + column of every result column), so
//! joins work: each source table whose full primary key is in the result becomes editable, while
//! expressions, aggregates and tables without their key stay read-only. Set operations (UNION …)
//! are never editable because their rows can come from different tables than the reported origin.

use super::ColumnOrigin;
use crate::types::{DbType, EditableColumn, EditableMeta, EditableTable, SchemaSnapshot, TableInfo};
use regex::Regex;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pattern:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
    };
}
re!(BLOCK_COMMENT, r"(?s)/\*.*?\*/");
re!(LINE_COMMENT, r"--[^\n]*");
re!(STRING, r"(?s)'(?:[^'\\]|\\.|'')*'");
re!(IS_SELECT, r"^\(?\s*(select|with)\b");
re!(SET_OPERATION, r"\b(union|intersect|except)\b");
re!(NOT_SIMPLE, r"\bjoin\b|\bgroup\s+by\b|\(\s*select\b");
re!(FROM, r"(?s)\bfrom\b\s+(.+?)(\bwhere\b|\bgroup\b|\border\b|\bhaving\b|\blimit\b|\boffset\b|$)");
re!(TRAILING_SEMICOLON, r";\s*$");

pub fn detect(
    sql: &str,
    schema: &SchemaSnapshot,
    columns: &[String],
    origins: &[Option<ColumnOrigin>],
    db_type: DbType,
) -> Option<EditableMeta> {
    let code = STRING.replace_all(&strip_comments(sql), "''").trim().to_ascii_lowercase();
    if !IS_SELECT.is_match(&code) || SET_OPERATION.is_match(&code) {
        return None;
    }
    if origins.iter().any(Option::is_some) {
        from_origins(schema, columns, origins, db_type)
    } else {
        from_sql_text(sql, schema, columns)
    }
}

/// One table reference of the query and the result columns read from it.
struct Instance<'a> {
    origin: &'a ColumnOrigin,
    /// (result column, real column)
    columns: Vec<(&'a str, &'a str)>,
    repeated: bool,
}

impl Instance<'_> {
    /// First result column showing `column`.
    fn result_for(&self, column: &str) -> Option<String> {
        self.columns.iter().find(|(_, c)| *c == column).map(|(r, _)| r.to_string())
    }
}

fn from_origins(
    schema: &SchemaSnapshot,
    result: &[String],
    origins: &[Option<ColumnOrigin>],
    db_type: DbType,
) -> Option<EditableMeta> {
    let mut instances: Vec<Instance> = vec![];
    for (o, name) in origins.iter().zip(result) {
        let Some(o) = o else { continue };
        let at = instances.iter().position(|i| i.origin.instance == o.instance).unwrap_or_else(|| {
            instances.push(Instance { origin: o, columns: vec![], repeated: false });
            instances.len() - 1
        });
        let inst = &mut instances[at];
        inst.repeated |= inst.columns.iter().any(|(_, c)| *c == o.column);
        inst.columns.push((name, &o.column));
    }

    let mut meta = EditableMeta { tables: vec![], columns: vec![] };
    for inst in instances {
        // PostgreSQL can't tell two references to the same table apart (self-join), so a repeated
        // column there means we can't know which key belongs to which row.
        if inst.repeated && db_type == DbType::Postgres {
            continue;
        }
        let Some(info) = find_table(schema, &inst.origin.schema, &inst.origin.table) else { continue };
        let pk = primary_key(info);
        let Some(pk_columns) = pk.iter().map(|k| inst.result_for(k)).collect::<Option<Vec<_>>>() else {
            continue;
        };
        if pk.is_empty() {
            continue;
        }
        let label = match inst.origin.alias.as_deref() {
            Some(a) if !a.is_empty() && a != info.name => format!("{a} ({})", info.name),
            _ => info.name.clone(),
        };
        let table = meta.tables.len();
        meta.tables.push(EditableTable {
            database: info.database.clone(),
            table: info.name.clone(),
            label,
            primary_key: pk,
            pk_columns,
        });
        for (r, c) in inst.columns {
            meta.columns.push((r.to_string(), EditableColumn { table, column: c.to_string() }));
        }
    }
    (!meta.tables.is_empty()).then_some(meta)
}

fn primary_key(t: &TableInfo) -> Vec<String> {
    t.columns.iter().filter(|c| c.is_primary_key).map(|c| c.name.clone()).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn find_table<'a>(schema: &'a SchemaSnapshot, db: &str, table: &str) -> Option<&'a TableInfo> {
    let mut found = schema
        .tables
        .iter()
        .filter(|t| same(&t.name, table) && (db.is_empty() || same(&t.database, db)));
    let first = found.next()?;
    if found.next().is_none() {
        return Some(first);
    }
    // Names that differ only by case: an exact match still settles it.
    schema.tables.iter().find(|t| t.name == table && t.database == db)
}

/// Fallback when the driver reports no origins: a plain single-table SELECT whose primary key is
/// in the result. Only real columns of that table are editable.
fn from_sql_text(sql: &str, schema: &SchemaSnapshot, result: &[String]) -> Option<EditableMeta> {
    let stripped = strip_comments(sql);
    let cleaned = TRAILING_SEMICOLON.replace(stripped.trim(), "");
    // ASCII-only lowercasing keeps byte positions the same in both strings.
    let lower = cleaned.to_ascii_lowercase();
    if NOT_SIMPLE.is_match(&lower) {
        return None;
    }
    let from = FROM.captures(&lower)?.get(1)?;
    let source = cleaned[from.range()].trim();
    if source.contains(',') {
        return None;
    }
    let quotes = ['"', '`', '[', ']'];
    let parts: Vec<&str> = source.split_whitespace().next()?.split('.').map(|p| p.trim_matches(quotes)).collect();
    let db = if parts.len() > 1 { parts[parts.len() - 2] } else { "" };
    let info = find_table(schema, db, parts[parts.len() - 1])?;
    let result_for = |name: &str| result.iter().find(|r| same(r, name)).cloned();
    let pk = primary_key(info);
    let pk_columns = pk.iter().map(|k| result_for(k)).collect::<Option<Vec<_>>>()?;
    if pk.is_empty() {
        return None;
    }
    let columns = info
        .columns
        .iter()
        .filter_map(|c| Some((result_for(&c.name)?, EditableColumn { table: 0, column: c.name.clone() })))
        .collect();
    let table = EditableTable {
        database: info.database.clone(),
        table: info.name.clone(),
        label: info.name.clone(),
        primary_key: pk,
        pk_columns,
    };
    Some(EditableMeta { tables: vec![table], columns })
}

fn strip_comments(sql: &str) -> String {
    let s = BLOCK_COMMENT.replace_all(sql, " ");
    LINE_COMMENT.replace_all(&s, " ").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ColumnInfo;

    fn schema() -> SchemaSnapshot {
        let col = |n: &str, pk| ColumnInfo { name: n.into(), data_type: "int".into(), nullable: false, is_primary_key: pk };
        let table = |n: &str, cols| TableInfo { database: "shop".into(), name: n.into(), columns: cols };
        SchemaSnapshot {
            databases: vec!["shop".into()],
            tables: vec![
                table("orders", vec![col("id", true), col("customer_id", false), col("total", false)]),
                table("customers", vec![col("id", true), col("name", false)]),
                table("log", vec![col("msg", false)]),
            ],
        }
    }

    fn o(table: &str, column: &str, alias: &str) -> Option<ColumnOrigin> {
        Some(ColumnOrigin {
            schema: "shop".into(),
            table: table.into(),
            column: column.into(),
            instance: format!("shop.{alias}"),
            alias: Some(alias.into()),
        })
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn join_edits_every_table_with_its_key() {
        let cols = names(&["o.id", "total", "c.id", "name", "x"]);
        let origins =
            [o("orders", "id", "o"), o("orders", "total", "o"), o("customers", "id", "c"), o("customers", "name", "c"), None];
        let m = detect("select 1", &schema(), &cols, &origins, DbType::Mysql).unwrap();
        assert_eq!(m.tables.len(), 2);
        assert_eq!(m.tables[0].label, "o (orders)");
        assert_eq!(m.tables[1].pk_columns, ["c.id"]);
        assert_eq!(m.columns.len(), 4);
    }

    #[test]
    fn read_only_cases() {
        let cols = names(&["id", "total"]);
        let origins = [o("orders", "id", "o"), o("orders", "total", "o")];
        let d = |sql: &str, c: &[String], or: &[Option<ColumnOrigin>], t| detect(sql, &schema(), c, or, t);
        assert!(d("SELECT id FROM a UNION SELECT id FROM b", &cols, &origins, DbType::Mysql).is_none());
        assert!(d("SELECT 'union', id, total FROM orders", &cols, &origins, DbType::Mysql).is_some());
        assert!(d("UPDATE orders SET total = 1", &cols, &origins, DbType::Mysql).is_none());
        assert!(d("SELECT total FROM orders", &cols[1..], &origins[1..], DbType::Mysql).is_none());
        // Self-join: fine on MySQL (aliases differ), ambiguous on PostgreSQL (same table oid).
        let same = [o("orders", "id", "o"), o("orders", "id", "o")];
        assert!(d("SELECT 1", &cols, &same, DbType::Postgres).is_none());
    }

    #[test]
    fn sql_text_fallback() {
        let none = [None, None];
        let d = |sql: &str| detect(sql, &schema(), &names(&["ID", "total"]), &none, DbType::Mysql);
        assert_eq!(d("SELECT * FROM `shop`.`orders` WHERE id > 1;").unwrap().tables[0].pk_columns, ["ID"]);
        assert!(d("SELECT * FROM orders, customers").is_none());
        assert!(d("SELECT * FROM orders JOIN customers USING (id)").is_none());
    }
}
