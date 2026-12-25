use super::writer::{dependency_order, DumpContents, DumpWriter, Job, Progress};
use crate::db::pgwire::{ident as qi, PgConn, Row};
use crate::db::postgres::{flag, list, open_pg, opt, text};
use crate::error::{err, Result};
use crate::types::{ConnectionConfig, JobProgress};
use std::collections::{HashMap, HashSet};

const INSERT_BYTES: usize = 1024 * 1024;
const FETCH_ROWS: usize = 1000;

fn qn(schema: &str, name: &str) -> String {
    format!("{}.{}", qi(schema), qi(name))
}

/// The dump turns `standard_conforming_strings` on, so only quotes need doubling.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

const USER_NS: &str = r"n.nspname NOT IN ('pg_catalog','information_schema') AND n.nspname !~ '^pg_'";

fn not_extension(catalog: &str, alias: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM pg_depend xd WHERE xd.classid = '{catalog}'::regclass \
         AND xd.objid = {alias}.oid AND xd.deptype = 'e')"
    )
}

/// `ANY($oids)` as SQL text; the values are numbers we read from the catalog.
fn oids(list: &[String]) -> String {
    format!("ANY('{{{}}}'::oid[])", list.join(","))
}

struct Table {
    oid: String,
    name: String,
    label: String,
    partitioned: bool,
    is_part: bool,
    bound: String,
    parent: Option<String>,
    part_key: Option<String>,
    comment: Option<String>,
}

struct Col {
    rel: String,
    name: String,
    col_type: String,
    not_null: bool,
    default: Option<String>,
    identity: String,
    generated: String,
    collation: Option<String>,
    comment: Option<String>,
}

struct View {
    oid: String,
    name: String,
    materialized: bool,
    def: String,
    comment: Option<String>,
}

impl View {
    fn kind(&self) -> &'static str {
        if self.materialized { "MATERIALIZED VIEW" } else { "VIEW" }
    }
}

/// Writes a restorable .sql dump of one PostgreSQL database (all user schemas): extensions,
/// enums, sequences, functions, tables + data, constraints, indexes, views, triggers and comments.
/// Everything is read in one REPEATABLE READ snapshot with an empty search_path, so every name in
/// the output is qualified.
pub async fn dump(
    config: &ConnectionConfig,
    password: Option<&str>,
    database: &str,
    w: &mut DumpWriter,
    contents: DumpContents,
    job: &Job,
    progress: &Progress<'_>,
) -> Result<(usize, u64)> {
    let mut conn = open_pg(config, password, Some(database)).await?;
    let out = dump_all(&mut conn, database, w, contents, job, progress).await;
    conn.close().await;
    out
}

async fn dump_all(
    c: &mut PgConn,
    database: &str,
    w: &mut DumpWriter,
    contents: DumpContents,
    job: &Job,
    progress: &Progress<'_>,
) -> Result<(usize, u64)> {
    c.exec(
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
         SELECT pg_catalog.set_config('search_path', '', true);
         SET LOCAL statement_timeout = 0;
         SET LOCAL DateStyle = 'ISO, MDY';
         SET LOCAL IntervalStyle = 'postgres';
         SET LOCAL extra_float_digits = 3",
    )
    .await?;
    let info = c.rows("SELECT current_setting('server_version_num'), current_setting('server_version')").await?;
    let v: u32 = info.first().map(|r| text(r, 0)).and_then(|n| n.parse().ok()).unwrap_or(0);
    if v < 100000 {
        return err("Backup needs PostgreSQL 10 or newer");
    }

    let schemas = c
        .rows(&format!(
            "SELECT n.nspname FROM pg_namespace n WHERE {USER_NS} AND {} ORDER BY 1",
            not_extension("pg_namespace", "n")
        ))
        .await?;
    let extensions = c
        .rows(
            "SELECT e.extname, n.nspname FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace
             WHERE e.extname <> 'plpgsql' ORDER BY e.oid",
        )
        .await?;
    let enums = c
        .rows(&format!(
            "SELECT n.nspname, t.typname, to_json(array_agg(e.enumlabel::text ORDER BY e.enumsortorder))::text
             FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace JOIN pg_enum e ON e.enumtypid = t.oid
             WHERE {USER_NS} AND {} GROUP BY n.nspname, t.typname ORDER BY 1, 2",
            not_extension("pg_type", "t")
        ))
        .await?;
    // 0 schema, 1 name, 2 type, 3 start, 4 min, 5 max, 6 increment, 7 cycle, 8 cache, 9 last value,
    // 10 identity, 11-13 owning schema / table / column
    let sequences = c
        .rows(&format!(
            "SELECT s.schemaname, s.sequencename, s.data_type::text, s.start_value, s.min_value, s.max_value,
                    s.increment_by, s.cycle, s.cache_size, s.last_value,
                    EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid
                            AND d.deptype = 'i'),
                    o.own_sch, o.own_tbl, o.own_col
             FROM pg_sequences s
             JOIN pg_namespace n ON n.nspname = s.schemaname
             JOIN pg_class c ON c.relnamespace = n.oid AND c.relname = s.sequencename
             LEFT JOIN LATERAL (
               SELECT tn.nspname AS own_sch, tc.relname AS own_tbl, a.attname AS own_col
               FROM pg_depend d
               JOIN pg_class tc ON tc.oid = d.refobjid
               JOIN pg_namespace tn ON tn.oid = tc.relnamespace
               JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid
               WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype IN ('a','i') AND d.refobjsubid > 0
               LIMIT 1) o ON true
             WHERE {USER_NS} AND {} ORDER BY 1, 2",
            not_extension("pg_class", "c")
        ))
        .await?;
    let kinds = if v >= 110000 { "p.prokind IN ('f','p')" } else { "NOT p.proisagg AND NOT p.proiswindow" };
    // Functions using a table's row type can only be created after the tables ("late").
    let functions = c
        .rows(&format!(
            "SELECT pg_get_functiondef(p.oid),
                    EXISTS (SELECT 1 FROM pg_depend d JOIN pg_type t ON t.oid = d.refobjid
                            LEFT JOIN pg_type el ON el.oid = t.typelem
                            WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid
                              AND d.refclassid = 'pg_type'::regclass
                              AND (t.typrelid <> 0 OR coalesce(el.typrelid, 0) <> 0))
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE {USER_NS} AND {kinds} AND {} ORDER BY p.oid",
            not_extension("pg_proc", "p")
        ))
        .await?;
    let tables: Vec<Table> = c
        .rows(&format!(
            "SELECT c.oid, n.nspname, c.relname, c.relkind, c.relispartition,
                    CASE WHEN c.relispartition THEN pg_get_expr(c.relpartbound, c.oid) END,
                    (SELECT i.inhparent FROM pg_inherits i WHERE i.inhrelid = c.oid AND c.relispartition LIMIT 1),
                    CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END,
                    obj_description(c.oid, 'pg_class')
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r','p') AND {USER_NS} AND {} ORDER BY 2, 3",
            not_extension("pg_class", "c")
        ))
        .await?
        .iter()
        .map(|r| Table {
            oid: text(r, 0),
            name: qn(&text(r, 1), &text(r, 2)),
            label: format!("{}.{}", text(r, 1), text(r, 2)),
            partitioned: text(r, 3) == "p",
            is_part: flag(r, 4),
            bound: text(r, 5),
            parent: opt(r, 6),
            part_key: opt(r, 7),
            comment: opt(r, 8).filter(|c| !c.is_empty()),
        })
        .collect();
    let views: Vec<View> = c
        .rows(&format!(
            "SELECT c.oid, n.nspname, c.relname, c.relkind, pg_get_viewdef(c.oid), obj_description(c.oid, 'pg_class')
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('v','m') AND {USER_NS} AND {} ORDER BY c.oid",
            not_extension("pg_class", "c")
        ))
        .await?
        .iter()
        .map(|r| View {
            oid: text(r, 0),
            name: qn(&text(r, 1), &text(r, 2)),
            materialized: text(r, 3) == "m",
            def: text(r, 4),
            comment: opt(r, 5).filter(|c| !c.is_empty()),
        })
        .collect();

    let table_oids: Vec<String> = tables.iter().map(|t| t.oid.clone()).collect();
    let view_oids: Vec<String> = views.iter().map(|x| x.oid.clone()).collect();
    let rel_oids = [table_oids.clone(), view_oids.clone()].concat();
    let generated = if v >= 120000 { "a.attgenerated" } else { "''" };
    let cols: Vec<Col> = c
        .rows(&format!(
            "SELECT a.attrelid, a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull,
                    pg_get_expr(d.adbin, d.adrelid), a.attidentity, {generated},
                    CASE WHEN a.attcollation <> 0 AND a.attcollation <> t.typcollation THEN
                      (SELECT quote_ident(cn.nspname) || '.' || quote_ident(co.collname)
                       FROM pg_collation co JOIN pg_namespace cn ON cn.oid = co.collnamespace WHERE co.oid = a.attcollation)
                    END,
                    col_description(a.attrelid, a.attnum)
             FROM pg_attribute a
             JOIN pg_type t ON t.oid = a.atttypid
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             WHERE a.attrelid = {} AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY a.attrelid, a.attnum",
            oids(&rel_oids)
        ))
        .await?
        .iter()
        .map(|r| Col {
            rel: text(r, 0),
            name: text(r, 1),
            col_type: text(r, 2),
            not_null: flag(r, 3),
            default: opt(r, 4),
            identity: text(r, 5),
            generated: text(r, 6),
            collation: opt(r, 7),
            comment: opt(r, 8).filter(|c| !c.is_empty()),
        })
        .collect();
    let inherited = if v >= 110000 { "AND con.conparentid = 0" } else { "" };
    // 0 table, 1 name, 2 type, 3 definition
    let constraints = c
        .rows(&format!(
            "SELECT con.conrelid, con.conname, con.contype, pg_get_constraintdef(con.oid)
             FROM pg_constraint con
             WHERE con.conrelid = {} AND con.contype IN ('p','u','c','x','f') AND con.conislocal {inherited}
             ORDER BY CASE con.contype WHEN 'p' THEN 0 WHEN 'f' THEN 2 ELSE 1 END, con.conrelid::regclass::text, con.conname",
            oids(&table_oids)
        ))
        .await?;
    let indexes = c
        .rows(&format!(
            "SELECT i.indrelid, pg_get_indexdef(i.indexrelid)
             FROM pg_index i
             WHERE i.indrelid = {}
               AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid AND c.contype IN ('p','u','x'))
               AND NOT EXISTS (SELECT 1 FROM pg_inherits ih WHERE ih.inhrelid = i.indexrelid)
             ORDER BY i.indrelid::regclass::text, i.indexrelid::regclass::text",
            oids(&rel_oids)
        ))
        .await?;
    let view_deps: HashSet<Row> = c
        .rows(&format!(
            "SELECT DISTINCT r.ev_class, d.refobjid
             FROM pg_rewrite r JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid
             WHERE d.refclassid = 'pg_class'::regclass AND d.refobjid <> r.ev_class AND r.ev_class = {}",
            oids(&view_oids)
        ))
        .await?
        .into_iter()
        .collect();
    let own_triggers = if v >= 130000 { "AND t.tgparentid = 0" } else { "" };
    let triggers = c
        .rows(&format!(
            "SELECT pg_get_triggerdef(t.oid) FROM pg_trigger t
             WHERE t.tgrelid = {} AND NOT t.tgisinternal {own_triggers} ORDER BY t.tgrelid::regclass::text, t.tgname",
            oids(&rel_oids)
        ))
        .await?;

    let mut cols_of: HashMap<&str, Vec<&Col>> = HashMap::new();
    for col in &cols {
        cols_of.entry(&col.rel).or_default().push(col);
    }
    let name_of: HashMap<&str, &str> = tables
        .iter()
        .map(|t| (t.oid.as_str(), t.name.as_str()))
        .chain(views.iter().map(|x| (x.oid.as_str(), x.name.as_str())))
        .collect();

    // ---- Header ----
    let mut out: Vec<String> = vec![
        "-- ConnectD backup".into(),
        "-- Engine: postgres".into(),
        format!("-- Database: {database}"),
        format!("-- Server: {}", text(&info[0], 1)),
        format!("-- Created: {}", super::now_iso()),
        format!("-- Contents: {}", contents.describe()),
        String::new(),
        "SET statement_timeout = 0;".into(),
        "SET lock_timeout = 0;".into(),
        "SET client_encoding = 'UTF8';".into(),
        "SET standard_conforming_strings = on;".into(),
        "SET check_function_bodies = false;".into(),
        "SET client_min_messages = warning;".into(),
        "SELECT pg_catalog.set_config('search_path', '', false);".into(),
        String::new(),
    ];

    // Clean existing objects with the same names (like pg_dump --clean --if-exists).
    let seq_name = |s: &Row| qn(&text(s, 0), &text(s, 1));
    let own_sequences: Vec<&Row> = sequences.iter().filter(|s| !flag(s, 10)).collect();
    for x in views.iter().rev() {
        out.push(format!("DROP {} IF EXISTS {} CASCADE;", x.kind(), x.name));
    }
    for t in tables.iter().filter(|t| !t.is_part) {
        out.push(format!("DROP TABLE IF EXISTS {} CASCADE;", t.name));
    }
    for s in &own_sequences {
        out.push(format!("DROP SEQUENCE IF EXISTS {} CASCADE;", seq_name(s)));
    }
    for e in &enums {
        out.push(format!("DROP TYPE IF EXISTS {} CASCADE;", qn(&text(e, 0), &text(e, 1))));
    }
    out.push(String::new());

    for s in &schemas {
        out.push(format!("CREATE SCHEMA IF NOT EXISTS {};", qi(&text(s, 0))));
    }
    for e in &extensions {
        out.push(format!("CREATE EXTENSION IF NOT EXISTS {} WITH SCHEMA {};", qi(&text(e, 0)), qi(&text(e, 1))));
    }
    for e in &enums {
        let labels: Vec<String> = list(e, 2).iter().map(|l| lit(l)).collect();
        out.push(format!("CREATE TYPE {} AS ENUM ({});", qn(&text(e, 0), &text(e, 1)), labels.join(", ")));
    }
    for s in &own_sequences {
        out.push(format!(
            "CREATE SEQUENCE {} AS {} INCREMENT BY {} MINVALUE {} MAXVALUE {} START WITH {} CACHE {}{};",
            seq_name(s),
            text(s, 2),
            text(s, 6),
            text(s, 4),
            text(s, 5),
            text(s, 3),
            text(s, 8),
            if flag(s, 7) { " CYCLE" } else { "" }
        ));
    }
    out.push(String::new());
    let write_functions = |out: &mut Vec<String>, late: bool| {
        for f in functions.iter().filter(|f| flag(f, 1) == late) {
            out.push(format!("{};\n", text(f, 0).trim()));
        }
    };
    write_functions(&mut out, false);

    // ---- Tables (partition parents before their partitions) ----
    let index_of: HashMap<&str, usize> = tables.iter().enumerate().map(|(i, t)| (t.oid.as_str(), i)).collect();
    let parent_of = |t: &Table| t.parent.as_deref().and_then(|p| index_of.get(p).copied());
    let ordered: Vec<&Table> = dependency_order(tables.len(), |i| parent_of(&tables[i]).into_iter().collect())
        .into_iter()
        .map(|i| &tables[i])
        .collect();
    for t in &ordered {
        let partition_by = t.part_key.as_ref().map(|k| format!(" PARTITION BY {k}")).unwrap_or_default();
        if let (true, Some(parent)) = (t.is_part, parent_of(t)) {
            // A partition can itself be partitioned (sub-partitioning).
            out.push(format!("CREATE TABLE {} PARTITION OF {} {}{partition_by};", t.name, tables[parent].name, t.bound));
            continue;
        }
        let defs: Vec<String> = cols_of
            .get(t.oid.as_str())
            .into_iter()
            .flatten()
            .map(|col| {
                let mut s = format!("    {} {}", qi(&col.name), col.col_type);
                if let Some(c) = &col.collation {
                    s += &format!(" COLLATE {c}");
                }
                match (col.generated.as_str(), col.identity.as_str(), &col.default) {
                    ("s", _, Some(d)) => s += &format!(" GENERATED ALWAYS AS ({d}) STORED"),
                    ("v", _, Some(d)) => s += &format!(" GENERATED ALWAYS AS ({d}) VIRTUAL"),
                    (_, "a", _) => s += " GENERATED ALWAYS AS IDENTITY",
                    (_, "d", _) => s += " GENERATED BY DEFAULT AS IDENTITY",
                    (_, _, Some(d)) => s += &format!(" DEFAULT {d}"),
                    _ => {}
                }
                if col.not_null {
                    s += " NOT NULL";
                }
                s
            })
            .collect();
        out.push(format!("CREATE TABLE {} (\n{}\n){partition_by};", t.name, defs.join(",\n")));
    }
    out.push(String::new());
    write_functions(&mut out, true);
    w.write(out.join("\n") + "\n")?;

    // ---- Data ----
    let data_tables: Vec<&&Table> = ordered.iter().filter(|t| !t.partitioned).collect();
    let mut total_rows = 0u64;
    for (i, t) in data_tables.iter().enumerate() {
        job.check()?;
        let report = |phase, rows, bytes| {
            progress.report(JobProgress {
                phase,
                table: Some(t.label.clone()),
                tables_done: Some(i),
                tables_total: Some(data_tables.len()),
                rows: Some(rows),
                bytes,
                ..Default::default()
            })
        };
        report(if contents.include_data { "data" } else { "schema" }, total_rows, w.bytes);
        if !contents.include_data {
            continue;
        }
        let data_cols: Vec<&&Col> =
            cols_of.get(t.oid.as_str()).into_iter().flatten().filter(|c| c.generated.is_empty()).collect();
        if data_cols.is_empty() {
            continue;
        }
        let names = data_cols.iter().map(|c| qi(&c.name)).collect::<Vec<_>>().join(", ");
        let overriding =
            if data_cols.iter().any(|c| c.identity == "a") { " OVERRIDING SYSTEM VALUE" } else { "" };
        let head = format!("INSERT INTO {} ({names}){overriding} VALUES\n", t.name);

        c.exec(&format!(
            "DECLARE connectd_dump NO SCROLL CURSOR FOR SELECT {names} FROM ONLY {}{}",
            t.name,
            contents.limit()
        ))
        .await?;
        let mut batch = String::new();
        let mut count = 0u64;
        loop {
            let rows = c.rows(&format!("FETCH FORWARD {FETCH_ROWS} FROM connectd_dump")).await?;
            if rows.is_empty() {
                break;
            }
            for row in &rows {
                batch.push_str(if batch.is_empty() { &head } else { ",\n" });
                for (n, v) in row.iter().enumerate() {
                    batch.push(if n == 0 { '(' } else { ',' });
                    match v {
                        Some(v) => batch.push_str(&lit(v)),
                        None => batch.push_str("NULL"),
                    }
                }
                batch.push(')');
                if batch.len() >= INSERT_BYTES {
                    batch.push_str(";\n");
                    w.write(&batch)?;
                    batch.clear();
                }
            }
            count += rows.len() as u64;
            job.check()?;
            report("data", total_rows + count, w.bytes);
        }
        c.exec("CLOSE connectd_dump").await?;
        if !batch.is_empty() {
            batch.push_str(";\n");
            w.write(&batch)?;
        }
        if count > 0 {
            w.write("\n")?;
        }
        total_rows += count;
    }

    progress.report(JobProgress {
        phase: "objects",
        tables_done: Some(data_tables.len()),
        tables_total: Some(data_tables.len()),
        rows: Some(total_rows),
        bytes: w.bytes,
        ..Default::default()
    });

    // ---- Sequence positions & ownership ----
    let mut post: Vec<String> = vec![String::new()];
    for s in &sequences {
        if let Some(value) = opt(s, 9) {
            // An identity sequence gets its name from the server on restore: look it up by column.
            let target = match (flag(s, 10), opt(s, 11), opt(s, 12), opt(s, 13)) {
                (true, Some(sch), Some(tbl), Some(col)) => {
                    format!("pg_catalog.pg_get_serial_sequence({}, {})", lit(&qn(&sch, &tbl)), lit(&col))
                }
                _ => lit(&seq_name(s)),
            };
            post.push(format!("SELECT pg_catalog.setval({target}, {value}, true);"));
        }
    }
    for s in &own_sequences {
        if let (Some(sch), Some(tbl), Some(col)) = (opt(s, 11), opt(s, 12), opt(s, 13)) {
            post.push(format!("ALTER SEQUENCE {} OWNED BY {}.{};", seq_name(s), qn(&sch, &tbl), qi(&col)));
        }
    }

    // ---- Constraints (PK/unique/check first, foreign keys last) and indexes ----
    let is_table = |oid: &str| index_of.contains_key(oid);
    let add = |k: &Row, suffix: &str| {
        let table = name_of.get(text(k, 0).as_str()).copied().unwrap_or_default();
        format!("ALTER TABLE {table} ADD CONSTRAINT {} {}{suffix};", qi(&text(k, 1)), text(k, 3))
    };
    for k in constraints.iter().filter(|k| text(k, 2) != "f") {
        post.push(add(k, ""));
    }
    for ix in indexes.iter().filter(|ix| is_table(&text(ix, 0))) {
        // For a partitioned table the server says ON ONLY, which would leave the partitions
        // without the index (theirs are not listed separately).
        post.push(format!("{};", text(ix, 1).replacen(" ON ONLY ", " ON ", 1)));
    }
    // Sampled rows can point at rows that were not sampled: keep the foreign keys but skip
    // checking existing rows (NOT VALID); new rows are still checked.
    for k in constraints.iter().filter(|k| text(k, 2) == "f") {
        let sampled = contents.sample_rows.is_some() && !text(k, 3).trim_end().ends_with("NOT VALID");
        post.push(add(k, if sampled { " NOT VALID" } else { "" }));
    }

    // ---- Views in dependency order ----
    let deps = |i: usize| {
        (0..views.len())
            .filter(|&o| view_deps.contains(&vec![Some(views[i].oid.clone()), Some(views[o].oid.clone())]))
            .collect()
    };
    for i in dependency_order(views.len(), deps) {
        let x = &views[i];
        let body = x.def.trim().trim_end_matches(';');
        let tail = match (x.materialized, contents.include_data) {
            (true, true) => "\nWITH DATA",
            (true, false) => "\nWITH NO DATA",
            _ => "",
        };
        post.push(format!("CREATE {} {} AS\n{body}{tail};", x.kind(), x.name));
    }
    for ix in indexes.iter().filter(|ix| !is_table(&text(ix, 0))) {
        post.push(format!("{};", text(ix, 1)));
    }
    for t in &triggers {
        post.push(format!("{};", text(t, 0)));
    }

    // ---- Comments ----
    for t in &tables {
        if let Some(cmt) = &t.comment {
            post.push(format!("COMMENT ON TABLE {} IS {};", t.name, lit(cmt)));
        }
    }
    for x in &views {
        if let Some(cmt) = &x.comment {
            post.push(format!("COMMENT ON {} {} IS {};", x.kind(), x.name, lit(cmt)));
        }
    }
    for col in &cols {
        if let (Some(cmt), Some(table)) = (&col.comment, name_of.get(col.rel.as_str())) {
            post.push(format!("COMMENT ON COLUMN {table}.{} IS {};", qi(&col.name), lit(cmt)));
        }
    }

    post.extend([String::new(), "-- End of backup".into(), String::new()]);
    w.write(post.join("\n"))?;
    c.exec("COMMIT").await?;
    Ok((tables.len(), total_rows))
}
