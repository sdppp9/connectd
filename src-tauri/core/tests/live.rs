//! End-to-end tests of the backend against real, throwaway database servers.
//!
//! They create and drop databases called `cdt_*`, so they only run when asked to, and only against
//! the servers named here (never a saved connection):
//!
//!     docker run -d --name cdtest-mysql -e MYSQL_ROOT_PASSWORD=test123 -p 13306:3306 mysql:8
//!     docker run -d --name cdtest-maria -e MARIADB_ROOT_PASSWORD=test123 -p 13307:3306 mariadb:10.6
//!     docker run -d --name cdtest-pg -e POSTGRES_PASSWORD=test123 -p 15432:5432 postgres:16
//!     cargo test -p connectd-core --test live -- --ignored --test-threads=1

use connectd_core::app::{App, FileDialog, Host};
use connectd_core::types::JobProgress;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "test123";

#[derive(Default)]
struct TestHost {
    file: Mutex<Option<PathBuf>>,
    dialogs: Mutex<Vec<String>>,
    progress: Mutex<Vec<JobProgress>>,
}

impl TestHost {
    fn answer(&self, d: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        self.dialogs.lock().unwrap().push(d.file_name.unwrap_or(d.title));
        let file = self.file.lock().unwrap().clone();
        Box::pin(async { file })
    }
}

impl Host for TestHost {
    fn save_file(&self, d: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        self.answer(d)
    }
    fn open_file(&self, d: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        self.answer(d)
    }
    fn show_in_folder(&self, _: &Path) -> connectd_core::error::Result<()> {
        Ok(())
    }
    fn job_progress(&self, p: JobProgress) {
        self.progress.lock().unwrap().push(p);
    }
}

struct T {
    app: Arc<App>,
    host: Arc<TestHost>,
    dir: PathBuf,
}

impl T {
    fn new() -> T {
        let dir = std::env::temp_dir().join(format!("connectd-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        let host = Arc::new(TestHost::default());
        T { app: Arc::new(App::new(&dir, &dir.join("docs"), host.clone())), host, dir }
    }

    async fn raw(&self, channel: &str, args: Value) -> Value {
        let Value::Array(args) = args else { panic!("arguments must be an array") };
        serde_json::from_str(&self.app.call(channel, args).await).unwrap()
    }

    #[track_caller]
    fn ok(&self, channel: &str, args: Value) -> impl std::future::Future<Output = Value> + '_ {
        let at = std::panic::Location::caller();
        let channel = channel.to_string();
        async move {
            let r = self.raw(&channel, args.clone()).await;
            assert_eq!(r["ok"], true, "{at}: {channel} {args}\n{}", r["error"]);
            r["data"].clone()
        }
    }

    #[track_caller]
    fn fails(&self, channel: &str, args: Value) -> impl std::future::Future<Output = String> + '_ {
        let at = std::panic::Location::caller();
        let channel = channel.to_string();
        async move {
            let r = self.raw(&channel, args).await;
            assert_eq!(r["ok"], false, "{at}: {channel} should fail, got {r}");
            r["error"].as_str().unwrap().to_string()
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        let p = self.dir.join(name);
        *self.host.file.lock().unwrap() = Some(p.clone());
        p
    }

    /// Saves a connection to `server` and gives it a fresh database with the sample objects.
    async fn seed(&self, s: &Server, db: &str) {
        self.save(s, None).await;
        self.recreate(s, db).await;
        let file = self.path("seed.sql");
        std::fs::write(&file, s.seed).unwrap();
        let r = self.restore(s, db, &file, json!({})).await;
        assert_eq!((&r["failed"], r["errors"].as_array().unwrap().len()), (&json!(false), 0), "{r}");
    }

    async fn save(&self, s: &Server, database: Option<&str>) {
        self.ok("conn:save", json!([{
            "id": s.id, "name": s.id, "type": s.kind, "host": "127.0.0.1", "port": s.port,
            "user": s.user, "password": PASSWORD, "database": database.unwrap_or(s.home), "ssl": false
        }]))
        .await;
    }

    async fn recreate(&self, s: &Server, db: &str) {
        self.drop_db(s, db).await;
        self.ok("db:query", json!(["admin", format!("CREATE DATABASE {db}")])).await;
    }

    async fn drop_db(&self, s: &Server, db: &str) {
        self.ok("conn:connect", json!(["admin", s.id, null])).await;
        let force = if s.kind == "postgres" { " WITH (FORCE)" } else { "" };
        self.ok("db:query", json!(["admin", format!("DROP DATABASE IF EXISTS {db}{force}")])).await;
    }

    async fn open(&self, s: &Server, db: &str) {
        self.ok("conn:connect", json!(["tab", s.id, null])).await;
        self.ok("db:use", json!(["tab", db])).await;
    }

    async fn rows(&self, sql: &str) -> Value {
        self.ok("db:query", json!(["tab", sql])).await["rows"].clone()
    }

    /// First column of the first row.
    async fn one(&self, sql: &str) -> Value {
        let r = self.ok("db:query", json!(["tab", sql])).await;
        r["rows"][0][r["columns"][0].as_str().unwrap()].clone()
    }

    async fn backup(&self, s: &Server, db: &str, name: &str, opts: Value) -> (PathBuf, Value) {
        let path = self.path(name);
        let mut o = json!({ "includeData": true, "compress": name.ends_with(".gz"), "target": "ask" });
        o.as_object_mut().unwrap().extend(opts.as_object().unwrap().clone());
        let r = self.ok("backup:run", json!(["job", s.id, db, o])).await;
        (path, r)
    }

    async fn restore(&self, s: &Server, db: &str, file: &Path, opts: Value) -> Value {
        let mut o = json!({ "createDatabase": false, "singleTransaction": false, "continueOnError": false });
        o.as_object_mut().unwrap().extend(opts.as_object().unwrap().clone());
        self.ok("restore:run", json!(["job", s.id, db, file, o])).await
    }
}

impl Drop for T {
    fn drop(&mut self) {
        self.app.close();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Server {
    id: &'static str,
    kind: &'static str,
    port: u16,
    user: &'static str,
    home: &'static str,
    seed: &'static str,
}

const MYSQL_SEED: &str = include_str!("seed/mysql.sql");
const MYSQL: Server = Server { id: "mysql", kind: "mysql", port: 13306, user: "root", home: "", seed: MYSQL_SEED };
const MARIA: Server = Server { id: "maria", kind: "mysql", port: 13307, user: "root", home: "", seed: MYSQL_SEED };
const PG: Server = Server {
    id: "pg",
    kind: "postgres",
    port: 15432,
    user: "postgres",
    home: "postgres",
    seed: include_str!("seed/postgres.sql"),
};

/// A dump without the lines that differ between two runs.
fn dump_text(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    let text = if path.extension().unwrap() == "gz" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&bytes[..]), &mut s).unwrap();
        s
    } else {
        String::from_utf8(bytes).unwrap()
    };
    text.lines().filter(|l| !l.starts_with("-- Created") && !l.starts_with("-- Database")).collect::<Vec<_>>().join("\n")
}

#[track_caller]
fn assert_same_dump(a: &Path, b: &Path) {
    let (a, b) = (dump_text(a), dump_text(b));
    let differs = a.lines().zip(b.lines()).find(|(x, y)| x != y);
    assert_eq!(differs, None);
    assert_eq!(a.lines().count(), b.lines().count());
}

fn change(pk: Value, column: &str, value: Value) -> Value {
    json!({ "pk": pk, "column": column, "value": value })
}

fn target(db: &str, table: &str, key: &[&str], changes: Value) -> Value {
    json!({ "database": db, "table": table, "primaryKey": key, "changes": changes })
}

// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn mysql_editing() {
    let t = T::new();
    for s in [&MYSQL, &MARIA] {
        t.seed(s, "cdt_edit").await;
        t.open(s, "cdt_edit").await;

        // A join: both tables are editable and know their real columns.
        let r = t
            .ok("db:query", json!(["tab", "SELECT o.*, c.id, c.name AS customer FROM orders o JOIN customers c ON c.id = o.customer_id"]))
            .await;
        let labels: Vec<_> = r["editable"]["tables"].as_array().unwrap().iter().map(|x| x["label"].clone()).collect();
        assert_eq!(labels, ["o (orders)", "c (customers)"]);
        assert_eq!(r["editable"]["columns"]["customer"], json!({ "table": 1, "column": "name" }));

        let tricky = "ก'\"\\ ;-- \n\t%_ 😀";
        let n = t
            .ok("db:update", json!(["tab", { "targets": [
                target("cdt_edit", "orders", &["id"], json!([
                    // A key beyond 2^53 must hit exactly its own row.
                    change(json!({ "id": "9007199254740993" }), "note", json!(tricky)),
                    change(json!({ "id": 2 }), "note", Value::Null),
                    change(json!({ "id": 2 }), "t", json!("01:02:03")),
                ])),
                target("cdt_edit", "customers", &["id"], json!([
                    change(json!({ "id": 1 }), "active", json!("0")),
                    change(json!({ "id": 1 }), "code", json!("0xdeadbeef")),
                    change(json!({ "id": 1 }), "photo", json!("plain text")),
                    change(json!({ "id": 1 }), "meta", json!("{\"k\": \"ข\"}")),
                    change(json!({ "id": 1 }), "amount", json!("99999999999999.1234")),
                    change(json!({ "id": 1 }), "email", json!("0xdeadbeef")),
                ])),
                target("cdt_edit", "order_items", &["order_id", "line"], json!([
                    change(json!({ "order_id": 2, "line": 2 }), "qty", json!("42")),
                ])),
                target("cdt_edit", "bin_keys", &["id"], json!([
                    change(json!({ "id": "0x00112233445566778899aabbccddeeff" }), "label", json!("changed")),
                ])),
            ]}]))
            .await;
        assert_eq!(n["updatedRows"], 11);
        assert_eq!(t.one("SELECT note FROM orders WHERE id = 9007199254740993").await, tricky);
        assert_eq!(t.rows("SELECT note, t FROM orders WHERE id = 2").await[0], json!({ "note": null, "t": "01:02:03" }));
        assert_eq!(
            t.rows("SELECT active, code, photo, amount, email FROM customers WHERE id = 1").await[0],
            json!({ "active": 0, "code": "0xdeadbeef", "photo": "plain text", "amount": "99999999999999.1234", "email": "0xdeadbeef" })
        );
        assert_eq!(t.one("SELECT JSON_UNQUOTE(JSON_EXTRACT(meta, '$.k')) FROM customers WHERE id = 1").await, "ข");
        assert_eq!(t.rows("SELECT line, qty FROM order_items WHERE order_id = 2 ORDER BY line").await, json!([
            { "line": 1, "qty": 3 }, { "line": 2, "qty": 42 }
        ]));
        assert_eq!(t.one("SELECT GROUP_CONCAT(label ORDER BY label) FROM bin_keys").await, "changed,two");

        // Saving the same value again still counts as updated, and a failure undoes everything.
        let same = json!([change(json!({ "id": 2 }), "note", Value::Null)]);
        let n = t.ok("db:update", json!(["tab", { "targets": [target("cdt_edit", "orders", &["id"], same)] }])).await;
        assert_eq!(n["updatedRows"], 1);
        t.fails("db:update", json!(["tab", { "targets": [target("cdt_edit", "orders", &["id"], json!([
            change(json!({ "id": 3 }), "note", json!("must not stay")),
            change(json!({ "id": 3 }), "customer_id", json!("999")),
        ]))] }]))
        .await;
        assert_eq!(t.one("SELECT note FROM orders WHERE id = 3").await, Value::Null);
        // A wrong key that matches several rows is refused.
        let e = t.fails("db:update", json!(["tab", { "targets": [target("cdt_edit", "order_items", &["order_id"], json!([
            change(json!({ "order_id": 2 }), "qty", json!("0")),
        ]))] }])).await;
        assert!(e.contains("matched 2 rows"), "{e}");
        assert_eq!(t.one("SELECT SUM(qty) FROM order_items").await, "52");

        // One statement at a time; the second one must not run.
        t.fails("db:query", json!(["tab", "SELECT 1; DELETE FROM order_items"])).await;
        assert_eq!(t.one("SELECT COUNT(*) FROM order_items").await, 3);
        assert_eq!(t.rows("CALL two_sets()").await.as_array().unwrap().len(), 3);
        assert_eq!(t.one("SELECT 'still works'").await, "still works");
        t.drop_db(s, "cdt_edit").await;
    }
}

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn postgres_editing() {
    let t = T::new();
    t.seed(&PG, "cdt_edit").await;
    t.open(&PG, "cdt_edit").await;
    let r = t
        .ok("db:query", json!(["tab", "SELECT o.*, c.id, c.name AS customer FROM sales.orders o JOIN customers c ON c.id = o.customer_id"]))
        .await;
    assert_eq!(r["editable"]["tables"][0]["pkColumns"], json!(["orders.id"]));
    assert_eq!(r["editable"]["columns"]["customer"], json!({ "table": 1, "column": "name" }));

    let tricky = "ก'\"\\ ;-- \n\t$1 😀";
    let at = |c: &str, v: Value| change(json!({ "id": 1 }), c, v);
    let n = t
        .ok("db:update", json!(["tab", { "targets": [
            target("public", "customers", &["id"], json!([
                at("name", json!(tricky)),
                at("big", json!("-9223372036854775808")),
                at("amount", json!("12345.6789")),
                at("active", json!("false")),
                at("birthday", json!("2026-12-31")),
                at("created_at", json!("2026-01-02 03:04:05.654321+07")),
                at("meta", json!("{\"k\":[1,\"ข\"]}")),
                // As the grid shows arrays, and as PostgreSQL writes them.
                at("tags", json!("[\"x y\",null,\"q\\\"z\"]")),
                at("nums", json!("{9,8}")),
                at("m", json!("sad")),
                at("photo", json!("\\xdeadbeef")),
                at("span", Value::Null),
            ])),
            target("sales", "Order Items", &["order_id", "Line No"], json!([
                change(json!({ "order_id": "1", "Line No": 2 }), "sku", json!("Z")),
            ])),
        ]}]))
        .await;
    assert_eq!(n["updatedRows"], 13);
    let row = t
        .rows("SELECT name, big, amount, active, birthday, created_at AT TIME ZONE 'UTC' AS at, meta, tags, nums, m, photo, span FROM customers WHERE id = 1")
        .await[0]
        .clone();
    assert_eq!(row, json!({
        "name": tricky, "big": "-9223372036854775808", "amount": "12345.6789", "active": false,
        "birthday": "2026-12-31", "at": "2026-01-01 20:04:05.654321", "meta": { "k": [1, "ข"] },
        "tags": ["x y", null, "q\"z"], "nums": [9, 8], "m": "sad", "photo": "\\xdeadbeef", "span": null
    }));
    assert_eq!(t.one("SELECT string_agg(sku, ',' ORDER BY order_id, \"Line No\") FROM sales.\"Order Items\"").await, "A,Z,C");

    t.fails("db:update", json!(["tab", { "targets": [target("public", "customers", &["id"], json!([
        change(json!({ "id": 3 }), "name", json!("must not stay")),
        change(json!({ "id": 3 }), "m", json!("no such mood")),
    ]))] }]))
    .await;
    assert_ne!(t.one("SELECT name FROM customers WHERE id = 3").await, "must not stay");
    let e = t.fails("db:update", json!(["tab", { "targets": [target("sales", "Order Items", &["order_id"], json!([
        change(json!({ "order_id": 1 }), "sku", json!("0")),
    ]))] }])).await;
    assert!(e.contains("matched 2 rows"), "{e}");
    t.drop_db(&PG, "cdt_edit").await;
}

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn backup_and_restore_round_trip() {
    let t = T::new();
    for s in [&MYSQL, &MARIA, &PG] {
        for db in ["cdt_src", "cdt_new", "cdt_struct", "cdt_sample"] {
            t.save(s, None).await;
            t.drop_db(s, db).await;
        }
        t.seed(s, "cdt_src").await;

        // Full, compressed: a dump of the restored copy is the same as the original dump.
        let (gz, r) = t.backup(s, "cdt_src", "full.sql.gz", json!({})).await;
        assert!(r["rows"].as_u64().unwrap() >= 11 && r["bytes"].as_u64().unwrap() > 3000, "{r}");
        let refused = t.raw("restore:run", json!(["job", s.id, "cdt_src", gz, {
            "createDatabase": true, "singleTransaction": false, "continueOnError": false }])).await;
        assert!(refused["error"].as_str().unwrap().contains("already exists"), "{refused}");
        let r = t.restore(s, "cdt_new", &gz, json!({ "createDatabase": true, "singleTransaction": true })).await;
        assert_eq!((&r["failed"], &r["errors"]), (&json!(false), &json!([])), "{r}");
        let (again, _) = t.backup(s, "cdt_new", "again.sql", json!({})).await;
        assert_same_dump(&gz, &again);

        // Restoring over the same database replaces it.
        let r = t.restore(s, "cdt_new", &gz, json!({})).await;
        assert_eq!(r["failed"], false, "{r}");
        let (again, _) = t.backup(s, "cdt_new", "again2.sql", json!({})).await;
        assert_same_dump(&gz, &again);

        // Counters carry on after the restore.
        t.open(s, "cdt_new").await;
        let (orders, insert) = if s.kind == "mysql" {
            ("orders", "INSERT INTO customers (name) VALUES ('next')")
        } else {
            ("sales.orders", "INSERT INTO sales.orders (customer_id) VALUES (1)")
        };
        t.ok("db:query", json!(["tab", insert])).await;
        assert_eq!(t.one(&format!("SELECT COUNT(*) FROM {orders}")).await.to_string().trim_matches('"'), if s.kind == "mysql" { "3" } else { "4" });

        // Structure only, and a sample.
        let (f, r) = t.backup(s, "cdt_src", "s.sql", json!({ "includeData": false })).await;
        assert_eq!(r["rows"], 0);
        assert!(!dump_text(&f).contains("INSERT INTO `") && !dump_text(&f).contains("INSERT INTO \"public\".\"customers\""));
        assert_eq!(t.restore(s, "cdt_struct", &f, json!({ "createDatabase": true })).await["failed"], false);
        let (f, _) = t.backup(s, "cdt_src", "n.sql", json!({ "sampleRows": 1 })).await;
        let r = t.restore(s, "cdt_sample", &f, json!({ "createDatabase": true })).await;
        assert_eq!(r["failed"], false, "{r}");
        t.open(s, "cdt_sample").await;
        assert_eq!(t.one("SELECT COUNT(*) FROM customers").await.to_string().trim_matches('"'), "1");

        // The three databases have the same structure.
        let mut seen = vec![];
        for db in ["cdt_src", "cdt_new", "cdt_struct"] {
            let r = t.ok("compare:structure", json!([s.id, db])).await;
            seen.push(r["tables"].to_string().replace(db, "DB"));
        }
        assert!(seen[0] == seen[1] && seen[0] == seen[2], "{}", s.id);

        let info = {
            *t.host.file.lock().unwrap() = Some(gz.clone());
            t.ok("restore:pick", json!([])).await
        };
        assert_eq!((&info["source"], &info["engine"], &info["database"], &info["compressed"]),
            (&json!("connectd"), &json!(s.kind), &json!("cdt_src"), &json!(true)));
        for db in ["cdt_src", "cdt_new", "cdt_struct", "cdt_sample"] {
            t.drop_db(s, db).await;
        }
    }
}

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn restore_errors_and_cancel() {
    let t = T::new();
    let script = "CREATE TABLE a (x int);\nINSERT INTO a VALUES (1);\nINSERT INTO nope VALUES (1);\nINSERT INTO a VALUES (2);\n";
    for s in [&MYSQL, &MARIA, &PG] {
        t.save(s, None).await;
        let count = "SELECT COUNT(*) FROM a";
        let n = |v: Value| v.to_string().trim_matches('"').to_string();
        let f = t.dir.join("bad.sql");
        std::fs::write(&f, script).unwrap();

        t.recreate(s, "cdt_err").await;
        let r = t.restore(s, "cdt_err", &f, json!({})).await;
        assert_eq!((&r["failed"], &r["errors"][0]["index"], &r["rolledBack"]), (&json!(true), &json!(2), &json!(false)), "{r}");
        t.open(s, "cdt_err").await;
        assert_eq!(n(t.one(count).await), "1");

        t.recreate(s, "cdt_err").await;
        let r = t.restore(s, "cdt_err", &f, json!({ "continueOnError": true, "singleTransaction": true })).await;
        assert_eq!((&r["failed"], r["errors"].as_array().unwrap().len()), (&json!(false), 1), "{r}");
        t.open(s, "cdt_err").await;
        assert_eq!(n(t.one(count).await), "2");

        t.recreate(s, "cdt_err").await;
        let r = t.restore(s, "cdt_err", &f, json!({ "singleTransaction": true })).await;
        assert_eq!(r["rolledBack"], s.kind == "postgres", "{r}");
        t.open(s, "cdt_err").await;
        assert_eq!(t.raw("db:query", json!(["tab", count])).await["ok"], s.kind == "mysql");

        // Statements that point at another database are ignored.
        std::fs::write(&f, "-- hi\nCREATE DATABASE cdt_other;\n/* x */ CREATE TABLE b (x int);").unwrap();
        let r = t.restore(s, "cdt_err", &f, json!({})).await;
        assert_eq!((&r["skipped"], &r["statements"]), (&json!(1), &json!(1)), "{r}");

        // Cancelling: the backup file disappears, the restore reports it.
        t.recreate(s, "cdt_err").await;
        let series = if s.kind == "mysql" {
            "INSERT INTO big SELECT a.n + 100 * b.n, REPEAT('x', 500) FROM (SELECT ROW_NUMBER() OVER () n FROM information_schema.COLUMNS LIMIT 100) a, (SELECT ROW_NUMBER() OVER () n FROM information_schema.COLUMNS LIMIT 1500) b"
        } else {
            "INSERT INTO big SELECT n, repeat('x', 500) FROM generate_series(1, 150000) n"
        };
        t.open(s, "cdt_err").await;
        t.ok("db:query", json!(["tab", "CREATE TABLE big (n int, body text)"])).await;
        t.ok("db:query", json!(["tab", series])).await;
        let (full, r) = t.backup(s, "cdt_err", "big.sql", json!({})).await;
        assert_eq!(r["rows"], 150000);
        assert!(t.host.progress.lock().unwrap().iter().any(|p| p.job_id == "job" && p.rows.unwrap_or(0) > 0));

        let path = t.path("cancelled.sql");
        let run = |channel: &'static str, args: Value| {
            let app = t.app.clone();
            tokio::spawn(async move {
                let Value::Array(a) = args else { unreachable!() };
                serde_json::from_str::<Value>(&app.call(channel, a).await).unwrap()
            })
        };
        let job = run("backup:run", json!(["c1", s.id, "cdt_err", { "includeData": true, "compress": false, "target": "ask" }]));
        while !path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        t.ok("job:cancel", json!(["c1"])).await;
        let r = job.await.unwrap();
        assert_eq!(r["error"], "Cancelled", "{r}");
        assert!(!path.exists());

        t.host.progress.lock().unwrap().clear();
        let job = run("restore:run", json!(["c2", s.id, "cdt_err", full,
            { "createDatabase": false, "singleTransaction": true, "continueOnError": false }]));
        while t.host.progress.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        t.ok("job:cancel", json!(["c2"])).await;
        let r = job.await.unwrap()["data"].clone();
        assert_eq!((&r["cancelled"], &r["rolledBack"]), (&json!(true), &json!(s.kind == "postgres")), "{r}");
        if s.kind == "postgres" {
            assert_eq!(t.one("SELECT COUNT(*) FROM big").await, "150000", "the rollback must keep the old rows");
        }
        t.drop_db(s, "cdt_err").await;
    }

    std::fs::write(t.dir.join("copy.sql"), "-- PostgreSQL database dump\nCREATE TABLE c (x int);\nCOPY public.c (x) FROM stdin;\n1\n\\.\n").unwrap();
    t.recreate(&PG, "cdt_err").await;
    let r = t.restore(&PG, "cdt_err", &t.dir.join("copy.sql"), json!({})).await;
    assert!(r["errors"][0]["message"].as_str().unwrap().contains("pg_dump --inserts"), "{r}");
    t.drop_db(&PG, "cdt_err").await;
}

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn raw_binary_dump_restores_exactly() {
    let t = T::new();
    for s in [&MYSQL, &MARIA] {
        t.save(s, None).await;
        t.recreate(s, "cdt_raw").await;
        // Every byte value inside a quoted string, as mysqldump writes it without --hex-blob.
        let mut sql = b"-- MySQL dump 10.13\n/*!40101 SET NAMES utf8mb4 */;\nCREATE TABLE r (id int primary key, b blob, t text);\nINSERT INTO r VALUES (1,_binary '".to_vec();
        for b in 0..=255u8 {
            match b {
                0 => sql.extend(b"\\0"),
                b'\n' => sql.extend(b"\\n"),
                b'\r' => sql.extend(b"\\r"),
                0x1a => sql.extend(b"\\Z"),
                b'\'' | b'"' | b'\\' => sql.extend([b'\\', b]),
                _ => sql.push(b),
            }
        }
        sql.extend("','ไทย');\n".as_bytes());
        let f = t.dir.join("raw.sql");
        std::fs::write(&f, sql).unwrap();
        let r = t.restore(s, "cdt_raw", &f, json!({})).await;
        assert_eq!(r["failed"], false, "{r}");
        t.open(s, "cdt_raw").await;
        let want: String = (0..=255u8).map(|b| format!("{b:02X}")).collect();
        assert_eq!(t.one("SELECT HEX(b) FROM r").await, want);
        assert_eq!(t.one("SELECT t FROM r").await, "ไทย");
        t.drop_db(s, "cdt_raw").await;
    }
}

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn sync_scripts() {
    let t = T::new();
    for s in [&MYSQL, &MARIA, &PG] {
        t.save(s, None).await;
        t.recreate(s, "cdt_sync").await;
        let good = json!(["CREATE TABLE a (id int PRIMARY KEY)", "ALTER TABLE a ADD COLUMN b int"]);
        let r = t.ok("compare:apply", json!([s.id, "cdt_sync", good])).await;
        assert_eq!((&r["executed"], &r["error"]), (&json!(2), &Value::Null));
        let bad = json!(["ALTER TABLE a ADD COLUMN c int", "ALTER TABLE nope ADD COLUMN d int", "ALTER TABLE a ADD COLUMN e int"]);
        let r = t.ok("compare:apply", json!([s.id, "cdt_sync", bad])).await;
        let my = s.kind == "mysql";
        assert_eq!(r["error"]["index"], 1);
        assert_eq!((&r["executed"], &r["rolledBack"]), (&json!(if my { 1 } else { 0 }), &json!(!my)));
        let st = t.ok("compare:structure", json!([s.id, "cdt_sync"])).await;
        let cols: Vec<_> = st["tables"][0]["columns"].as_array().unwrap().iter().map(|c| c["name"].clone()).collect();
        assert_eq!(cols, if my { vec!["id", "b", "c"] } else { vec!["id", "b"] });
        let ddl = t.ok("compare:createTables", json!([s.id, "cdt_sync", ["a"]])).await;
        assert_eq!(ddl["a"].is_string(), my);
        let h = t.ok("history:list", json!([])).await;
        assert_eq!((&h[0]["ok"], h[0]["error"].is_string()), (&json!(false), true));
        t.drop_db(s, "cdt_sync").await;
    }
}

#[tokio::test]
#[ignore = "needs the test database servers"]
async fn sessions_survive_and_recover() {
    let t = T::new();
    for s in [&MYSQL, &MARIA, &PG] {
        t.save(s, None).await;
        t.recreate(s, "cdt_tx").await;
        t.open(s, "cdt_tx").await;
        t.ok("db:query", json!(["tab", "CREATE TABLE a (x int)"])).await;
        let n = async || t.one("SELECT COUNT(*) FROM a").await.to_string().trim_matches('"').to_string();
        // A transaction typed in the editor spans several runs, even with an error in between.
        t.ok("db:query", json!(["tab", "BEGIN"])).await;
        t.ok("db:query", json!(["tab", "INSERT INTO a VALUES (1)"])).await;
        assert_eq!(n().await, "1");
        t.ok("db:query", json!(["tab", "ROLLBACK"])).await;
        assert_eq!(n().await, "0");
        t.fails("db:query", json!(["tab", "SELECT * FROM nope"])).await;
        assert_eq!(n().await, "0");

        // Browsing the schema isn't blocked by a slow query.
        let slow = if s.kind == "mysql" { "SELECT SLEEP(3)" } else { "SELECT pg_sleep(3)" };
        let app = t.app.clone();
        let running = tokio::spawn(async move { app.call("db:query", vec![json!("tab"), json!(slow)]).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let started = std::time::Instant::now();
        t.ok("db:introspect", json!(["tab"])).await;
        assert!(started.elapsed().as_secs_f32() < 2.0);
        assert!(running.await.unwrap().starts_with("{\"ok\":true"));

        // The server drops the connections: one failure at most, then it works again.
        let kill = if s.kind == "mysql" {
            let ids = t.ok("db:query", json!(["admin", "SELECT id FROM information_schema.PROCESSLIST WHERE db = 'cdt_tx'"])).await;
            ids["rows"].as_array().unwrap().iter().map(|r| format!("KILL {}", r.as_object().unwrap().values().next().unwrap().to_string().trim_matches('"'))).collect()
        } else {
            vec!["SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'cdt_tx'".to_string()]
        };
        for k in kill {
            t.ok("db:query", json!(["admin", k])).await;
        }
        let mut failures = 0;
        while t.raw("db:query", json!(["tab", "SELECT 1"])).await["ok"] != true {
            failures += 1;
            assert!(failures < 4, "{} did not recover", s.id);
        }

        // A failed attempt to switch leaves the tab on its working connection.
        t.fails("db:use", json!(["tab", "cdt_missing"])).await;
        assert_eq!(n().await, "0");
        t.ok("conn:disconnect", json!(["tab"])).await;
        assert_eq!(t.ok("conn:status", json!(["tab"])).await, false);
        let e = t.fails("db:query", json!(["tab", "SELECT 1"])).await;
        assert!(e.contains("not open"), "{e}");
        t.drop_db(s, "cdt_tx").await;
    }
}

// ---- No server needed from here on ----

#[tokio::test]
async fn connections_import_and_export() {
    let t = T::new();
    // A file written by ConnectD 1.4 (Electron).
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/seed/connections-1.x.json"), t.path("old.json")).unwrap();
    let p = t.ok("conn:importPick", json!([])).await;
    assert_eq!((&p["encrypted"], &p["items"][0]["name"], &p["items"][0]["hasPassword"]), (&json!(true), &json!("ฐานข้อมูลหลัก"), &json!(true)));
    let file = p["filePath"].clone();
    let opts = |d: &str, pass: Value| json!([file, { "indexes": [0, 1], "duplicates": d, "passphrase": pass }]);
    assert_eq!(t.fails("conn:import", opts("skip", json!("wrong pass"))).await, "Wrong passphrase");
    let r = t.ok("conn:import", opts("skip", json!("correct horse"))).await;
    assert_eq!(r, json!({ "added": 2, "replaced": 0, "skipped": 0, "passwords": 1, "passwordsNotStored": 0 }));
    assert_eq!(t.ok("conn:import", opts("skip", Value::Null)).await["skipped"], 2);
    assert_eq!(t.ok("conn:import", opts("replace", Value::Null)).await["replaced"], 2);
    assert_eq!(t.ok("conn:import", opts("copy", Value::Null)).await["added"], 2);
    let all = t.ok("conn:list", json!([])).await;
    let names: Vec<_> = all.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["ฐานข้อมูลหลัก", "pg", "ฐานข้อมูลหลัก (2)", "pg (2)"]);
    assert_eq!(all[0]["hasPassword"], true, "replacing without a passphrase keeps the password");

    // Export → import on "another machine".
    let ids = json!([all[0]["id"], all[1]["id"]]);
    assert!(t.fails("conn:export", json!([ids, "short"])).await.contains("at least 8"));
    let out = t.path("out.json");
    let r = t.ok("conn:export", json!([ids, "another secret"])).await;
    assert_eq!((&r["count"], &r["passwords"]), (&json!(2), &json!(1)));
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(!text.contains("p@ss"));
    let u = T::new();
    let r = u.ok("conn:import", json!([out, { "indexes": [0], "duplicates": "skip", "passphrase": "another secret" }])).await;
    assert_eq!((&r["added"], &r["passwords"]), (&json!(1), &json!(1)));
    // … and the password is the one from the 1.4 file.
    let back = u.path("back.json");
    let id = u.ok("conn:list", json!([])).await[0]["id"].clone();
    u.ok("conn:export", json!([[id], "another secret"])).await;
    let f = connectd_core::store::transfer::parse_file(&std::fs::read_to_string(back).unwrap()).unwrap();
    let c = connectd_core::store::transfer::read_file(&f, Some("another secret")).unwrap();
    assert_eq!(c[0].password.as_deref(), Some("รหัส-p@ss\"1"));

    for (bad, why) in [
        ("{", "invalid JSON"),
        ("{\"format\":\"x\"}", "Not a ConnectD"),
        ("{\"format\":\"connectd-connections\",\"version\":2,\"connections\":[]}", "newer version"),
        ("{\"format\":\"connectd-connections\",\"version\":1,\"connections\":[{\"name\":\"a\",\"type\":\"mysql\",\"host\":\"h\",\"port\":70000,\"user\":\"u\"}]}", "bad port"),
        ("{\"format\":\"connectd-connections\",\"version\":1,\"kdf\":{\"name\":\"scrypt\",\"salt\":\"AA==\",\"N\":1048576,\"r\":64,\"p\":1},\"connections\":[]}", "encryption header"),
    ] {
        std::fs::write(t.path("bad.json"), format!("\u{feff}{bad}")).unwrap();
        let e = t.fails("conn:importPick", json!([])).await;
        assert!(e.contains(why), "{e}");
    }
}

#[tokio::test]
async fn result_export_and_lists() {
    let t = T::new();
    let rows = json!([{ "a": 1, "b": "x,\"y\"\nz", "c": null, "d": { "k": 1 } }, { "a": 2.5, "b": "ไทย", "c": true, "d": "9007199254740993" }]);
    let save = |f: &str| json!([{ "format": f, "columns": ["a", "b", "c", "d"], "rows": rows, "suggestedName": "result" }]);
    let p = t.path("r.csv");
    t.ok("export:save", save("csv")).await;
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "\u{feff}a,b,c,d\r\n1,\"x,\"\"y\"\"\nz\",,\"{\"\"k\"\":1}\"\r\n2.5,ไทย,true,9007199254740993");
    let p = t.path("r.json");
    t.ok("export:save", save("json")).await;
    assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&p).unwrap()).unwrap(), rows);
    let p = t.path("r.xlsx");
    t.ok("export:save", save("xlsx")).await;
    assert!(std::fs::read(&p).unwrap().starts_with(b"PK"));
    assert_eq!(*t.host.dialogs.lock().unwrap(), ["result.csv", "result.json", "result.xlsx"]);
    *t.host.file.lock().unwrap() = None;
    assert_eq!(t.ok("export:save", save("csv")).await, json!({ "saved": false }));

    let q = t.ok("saved:add", json!(["mine", "SELECT 1", "mysql"])).await;
    t.ok("saved:add", json!(["any", "SELECT 2", null])).await;
    assert_eq!(t.ok("saved:list", json!([])).await.as_array().unwrap().len(), 2);
    t.ok("saved:delete", json!([q["id"]])).await;
    assert_eq!(t.ok("saved:list", json!([])).await[0]["name"], "any");
    for i in 0..205 {
        t.raw("db:query", json!(["none", format!("SELECT {i}")])).await;
    }
    let h = t.ok("history:list", json!([])).await;
    assert_eq!((h.as_array().unwrap().len(), &h[0]["sql"]), (200, &json!("SELECT 204")));
    t.ok("history:clear", json!([])).await;
    assert_eq!(t.ok("history:list", json!([])).await, json!([]));
    assert!(t.fails("nope", json!([])).await.contains("Unknown command"));
}
