use super::writer::{dependency_order, DumpContents, DumpWriter, Job, Progress};
use crate::db::mysql::{fetch, fetch_named, hex, lit, open_mysql, quote_ident as q, text};
use crate::error::Result;
use crate::types::{ConnectionConfig, JobProgress};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Value};
use regex::Regex;

/// Max size of one multi-row INSERT (stays well under max_allowed_packet).
const INSERT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Number,
    Binary,
}

fn kind_of(data_type: &str) -> Kind {
    match data_type.to_lowercase().as_str() {
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit" | "geometry" | "point"
        | "linestring" | "polygon" | "multipoint" | "multilinestring" | "multipolygon" | "geometrycollection"
        | "geomcollection" | "vector" => Kind::Binary,
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal" | "numeric" | "float"
        | "double" | "real" | "year" => Kind::Number,
        _ => Kind::Text,
    }
}

/// DEFINER=`user`@`host` would fail on servers without that account.
fn strip_definer(sql: &str) -> String {
    Regex::new(r"(?i)\s+DEFINER\s*=\s*(`[^`]*`|'[^']*'|[^\s@]+)@(`[^`]*`|'[^']*'|\S+)")
        .unwrap()
        .replace(sql, "")
        .into_owned()
}

fn push_value(out: &mut Vec<u8>, v: &Value, kind: Kind) {
    let Value::Bytes(b) = v else {
        out.extend_from_slice(b"NULL");
        return;
    };
    match kind {
        Kind::Number => out.extend_from_slice(b),
        Kind::Binary if b.is_empty() => out.extend_from_slice(b"X''"),
        Kind::Binary => {
            out.extend_from_slice(b"0x");
            out.extend_from_slice(hex(b).as_bytes());
        }
        Kind::Text => {
            out.push(b'\'');
            for &c in b {
                let escaped = match c {
                    0 => b'0',
                    8 => b'b',
                    b'\t' => b't',
                    b'\n' => b'n',
                    b'\r' => b'r',
                    0x1a => b'Z',
                    b'\'' | b'"' | b'\\' => c,
                    _ => {
                        out.push(c);
                        continue;
                    }
                };
                out.extend_from_slice(&[b'\\', escaped]);
            }
            out.push(b'\'');
        }
    }
}

/// Writes a restorable .sql dump of one MySQL database: tables (+ data), routines, views and
/// triggers — read inside one consistent snapshot.
pub async fn dump(
    config: &ConnectionConfig,
    password: Option<&str>,
    database: &str,
    w: &mut DumpWriter,
    contents: DumpContents,
    job: &Job,
    progress: &Progress<'_>,
) -> Result<(usize, u64)> {
    let mut conn = open_mysql(config, password, Some(database)).await?;
    let out = dump_all(&mut conn, database, w, contents, job, progress).await;
    if out.is_ok() {
        let _ = conn.disconnect().await;
    }
    out
}

async fn dump_all(
    conn: &mut Conn,
    database: &str,
    w: &mut DumpWriter,
    contents: DumpContents,
    job: &Job,
    progress: &Progress<'_>,
) -> Result<(usize, u64)> {
    let mut total_rows = 0u64;
    for sql in [
        "SET SESSION time_zone = '+00:00'",
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        "START TRANSACTION WITH CONSISTENT SNAPSHOT",
    ] {
        conn.query_drop(sql).await?;
    }
    let db = lit(database);
    let version = fetch(conn, "SELECT VERSION()").await?.first().map(|r| text(r, 0)).unwrap_or_default();
    let listed = fetch(
        conn,
        &format!("SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = {db} ORDER BY TABLE_NAME"),
    )
    .await?;
    let of_type = |t: &str| -> Vec<String> { listed.iter().filter(|r| text(r, 1) == t).map(|r| text(r, 0)).collect() };
    let tables = of_type("BASE TABLE");
    let views = of_type("VIEW");

    w.write(format!(
        "-- ConnectD backup\n-- Engine: mysql\n-- Database: {database}\n-- Server: {version}\n-- Created: {}\n\
         -- Contents: {}\n\nSET NAMES utf8mb4;\nSET TIME_ZONE = '+00:00';\nSET FOREIGN_KEY_CHECKS = 0;\n\
         SET UNIQUE_CHECKS = 0;\nSET SQL_MODE = 'NO_AUTO_VALUE_ON_ZERO';\n\n",
        super::now_iso(),
        contents.describe()
    ))?;

    // ---- Tables ----
    for (i, t) in tables.iter().enumerate() {
        job.check()?;
        let report = |phase, rows, bytes| {
            progress.report(JobProgress {
                phase,
                table: Some(t.clone()),
                tables_done: Some(i),
                tables_total: Some(tables.len()),
                rows: Some(rows),
                bytes,
                ..Default::default()
            })
        };
        report(if contents.include_data { "data" } else { "schema" }, total_rows, w.bytes);

        let name = q(t);
        let ddl = fetch_named(conn, &format!("SHOW CREATE TABLE {name}"), "Create Table")
            .await?
            .ok_or_else(|| format!("Could not read the structure of {t}"))?;
        w.write(format!("--\n-- Table {name}\n--\n\nDROP TABLE IF EXISTS {name};\n{ddl};\n\n"))?;
        if !contents.include_data {
            continue;
        }

        let cols = fetch(
            conn,
            &format!(
                "SELECT COLUMN_NAME, DATA_TYPE, EXTRA FROM information_schema.COLUMNS
                 WHERE TABLE_SCHEMA = {db} AND TABLE_NAME = {} ORDER BY ORDINAL_POSITION",
                lit(t)
            ),
        )
        .await?;
        // Generated columns are recomputed by the server and cannot be inserted. (Not to be
        // confused with DEFAULT_GENERATED, which only marks an expression default.)
        let cols: Vec<(String, Kind)> = cols
            .iter()
            .filter(|r| {
                let extra = text(r, 2).to_uppercase();
                !extra.contains("VIRTUAL GENERATED") && !extra.contains("STORED GENERATED")
            })
            .map(|r| (q(&text(r, 0)), kind_of(&text(r, 1))))
            .collect();
        if cols.is_empty() {
            continue;
        }
        let names = cols.iter().map(|c| c.0.as_str()).collect::<Vec<_>>().join(", ");
        let head = format!("INSERT INTO {name} ({names}) VALUES\n");

        let mut res = conn.query_iter(format!("SELECT {names} FROM {name}{}", contents.limit())).await?;
        let mut batch: Vec<u8> = vec![];
        let mut count = 0u64;
        while let Some(row) = res.next().await? {
            batch.extend_from_slice(if batch.is_empty() { head.as_bytes() } else { b",\n" });
            for (n, (v, (_, kind))) in row.unwrap().iter().zip(&cols).enumerate() {
                batch.push(if n == 0 { b'(' } else { b',' });
                push_value(&mut batch, v, *kind);
            }
            batch.push(b')');
            count += 1;
            if batch.len() >= INSERT_BYTES {
                batch.extend_from_slice(b";\n");
                w.write(&batch)?;
                batch.clear();
                job.check()?;
                report("data", total_rows + count, w.bytes);
            }
        }
        res.drop_result().await?;
        if !batch.is_empty() {
            batch.extend_from_slice(b";\n");
            w.write(&batch)?;
        }
        if count > 0 {
            w.write("\n")?;
        }
        total_rows += count;
    }

    progress.report(JobProgress {
        phase: "objects",
        tables_done: Some(tables.len()),
        tables_total: Some(tables.len()),
        rows: Some(total_rows),
        bytes: w.bytes,
        ..Default::default()
    });

    // ---- Routines (before views, which may call functions) ----
    let routines = fetch(
        conn,
        &format!(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES
             WHERE ROUTINE_SCHEMA = {db} AND ROUTINE_TYPE IN ('FUNCTION','PROCEDURE') ORDER BY ROUTINE_TYPE, ROUTINE_NAME"
        ),
    )
    .await?;
    for r in &routines {
        job.check()?;
        let (name, kind) = (q(&text(r, 0)), text(r, 1));
        let column = if kind == "FUNCTION" { "Create Function" } else { "Create Procedure" };
        match fetch_named(conn, &format!("SHOW CREATE {kind} {name}"), column).await? {
            Some(body) => w.write(format!(
                "DROP {kind} IF EXISTS {name};\nDELIMITER ;;\n{};;\nDELIMITER ;\n\n",
                strip_definer(&body)
            ))?,
            None => w.write(format!(
                "-- Skipped {} {name}: no privilege to read its definition\n\n",
                kind.to_lowercase()
            ))?,
        }
    }

    // ---- Views, ordered so a view is created after the views it selects from ----
    let mut defs = vec![];
    for v in &views {
        let ddl = fetch_named(conn, &format!("SHOW CREATE VIEW {}", q(v)), "Create View")
            .await?
            .ok_or_else(|| format!("Could not read the definition of view {v}"))?;
        defs.push(strip_definer(&ddl));
    }
    let deps = |i: usize| (0..views.len()).filter(|&o| o != i && defs[i].contains(&q(&views[o]))).collect();
    for i in dependency_order(views.len(), deps) {
        w.write(format!("DROP VIEW IF EXISTS {};\n{};\n\n", q(&views[i]), defs[i]))?;
    }

    // ---- Triggers (after data, so they did not fire during the INSERTs) ----
    let triggers = fetch(
        conn,
        &format!(
            "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS
             WHERE TRIGGER_SCHEMA = {db} ORDER BY EVENT_OBJECT_TABLE, ACTION_ORDER"
        ),
    )
    .await?;
    for r in &triggers {
        job.check()?;
        let name = q(&text(r, 0));
        if let Some(body) =
            fetch_named(conn, &format!("SHOW CREATE TRIGGER {name}"), "SQL Original Statement").await?
        {
            w.write(format!(
                "DROP TRIGGER IF EXISTS {name};\nDELIMITER ;;\n{};;\nDELIMITER ;\n\n",
                strip_definer(&body)
            ))?;
        }
    }

    w.write("SET FOREIGN_KEY_CHECKS = 1;\nSET UNIQUE_CHECKS = 1;\n-- End of backup\n")?;
    conn.query_drop("COMMIT").await?;
    Ok((tables.len(), total_rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definer_is_removed() {
        assert_eq!(strip_definer("CREATE DEFINER=`root`@`%` TRIGGER t"), "CREATE TRIGGER t");
        assert_eq!(
            strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`a`@`b` SQL SECURITY DEFINER VIEW v"),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW v"
        );
    }
}
