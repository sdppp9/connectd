//! Backup (dump to .sql / .sql.gz) and restore.

pub mod mysql_dump;
pub mod pg_dump;
pub mod splitter;
pub mod writer;

use crate::db::mysql::open_mysql;
use crate::db::pgwire::{ident, lit, PgConn};
use crate::db::postgres::open_pg;
use crate::error::{err, Error, Result};
use crate::types::*;
use flate2::read::MultiGzDecoder;
use mysql_async::prelude::Queryable;
use regex::Regex;
use splitter::SqlSplitter;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;
use writer::{DumpContents, DumpWriter, Job, Progress};

pub type OnProgress<'a> = &'a (dyn Fn(JobProgress) + Send + Sync);

pub(crate) fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

fn safe_name(s: &str) -> String {
    let re = Regex::new(r"[^A-Za-z0-9_.\-]+").unwrap();
    let cleaned = re.replace_all(s, "_");
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() { "db".into() } else { trimmed.into() }
}

/// `Documents\ConnectD Backups\<connection>_<database>[_label]_<time>.sql[.gz]`
pub fn default_backup_path(documents: &Path, connection: &str, database: &str, compress: bool, label: &str) -> Result<PathBuf> {
    let dir = documents.join("ConnectD Backups");
    std::fs::create_dir_all(&dir)?;
    let tag = if label.is_empty() { String::new() } else { format!("_{label}") };
    Ok(dir.join(format!(
        "{}_{}{tag}_{}.sql{}",
        safe_name(connection),
        safe_name(database),
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        if compress { ".gz" } else { "" }
    )))
}

pub async fn run_backup(
    config: &ConnectionConfig,
    password: Option<&str>,
    database: &str,
    path: &Path,
    contents: DumpContents,
    job: &Job,
    on_progress: OnProgress<'_>,
) -> Result<BackupResult> {
    let started = Instant::now();
    let mut w = DumpWriter::create(path)?;
    let progress = Progress::new(on_progress);
    let (tables, rows) = match config.db_type {
        DbType::Mysql => mysql_dump::dump(config, password, database, &mut w, contents, job, &progress).await?,
        DbType::Postgres => pg_dump::dump(config, password, database, &mut w, contents, job, &progress).await?,
    };
    let bytes = w.finish()?;
    progress.flush();
    Ok(BackupResult {
        file_path: path.to_string_lossy().into_owned(),
        tables,
        rows,
        bytes,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

// ---------------------------------------------------------------------------
// Inspect
// ---------------------------------------------------------------------------

/// Counts the bytes read from the file (compressed size), for the progress bar.
struct Counted(File, Arc<AtomicU64>);

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Opens a dump for reading, unpacking gzip when the file is one (whatever its name).
fn open_dump(path: &Path) -> Result<(Box<dyn Read + Send>, bool, Arc<AtomicU64>)> {
    let mut magic = [0u8; 2];
    let gzip = File::open(path)?.read(&mut magic)? == 2 && magic == [0x1f, 0x8b];
    let count = Arc::new(AtomicU64::new(0));
    let file = Counted(File::open(path)?, count.clone());
    Ok(if gzip { (Box::new(MultiGzDecoder::new(file)), true, count) } else { (Box::new(file), false, count) })
}

pub fn inspect_backup(path: &Path) -> Result<BackupFileInfo> {
    let size = std::fs::metadata(path)?.len();
    let (mut reader, compressed, _) = open_dump(path)?;
    let mut head = vec![];
    // An unreadable gzip is reported as unknown below.
    let _ = reader.by_ref().take(16 * 1024).read_to_end(&mut head);
    let head = String::from_utf8_lossy(&head).replace("\r\n", "\n");

    let field = |name: &str| {
        let re = Regex::new(&format!("(?m)^-- {name}: (.+)$")).unwrap();
        re.captures(&head).map(|c| c[1].trim().to_string())
    };
    let has = |pattern: &str| Regex::new(pattern).unwrap().is_match(&head);
    let mut info = BackupFileInfo {
        file_path: path.to_string_lossy().into_owned(),
        size,
        compressed,
        engine: None,
        database: None,
        created_at: None,
        source: "unknown",
    };
    if has("(?m)^-- ConnectD backup") {
        info.source = "connectd";
        info.engine = match field("Engine").as_deref() {
            Some("mysql") => Some(DbType::Mysql),
            Some("postgres") => Some(DbType::Postgres),
            _ => None,
        };
        info.database = field("Database");
        info.created_at = field("Created");
    } else if has("(?i)-- (MySQL|MariaDB) dump") {
        info.source = "mysqldump";
        info.engine = Some(DbType::Mysql);
        info.database = Regex::new(r"Database: (\S+)").unwrap().captures(&head).map(|c| c[1].to_string());
    } else if has("(?i)-- PostgreSQL database dump") {
        info.source = "pg_dump";
        info.engine = Some(DbType::Postgres);
    }
    Ok(info)
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

/// The statement without leading whitespace and comments (MySQL `/*! … */` is kept).
pub fn strip_leading_comments(sql: &str) -> &str {
    let mut s = sql.trim_start();
    loop {
        let rest = if s.starts_with("--") || s.starts_with('#') {
            s.split_once('\n').map(|x| x.1)
        } else if s.starts_with("/*") && !s.starts_with("/*!") {
            s.split_once("*/").map(|x| x.1)
        } else {
            return s;
        };
        s = rest.unwrap_or("").trim_start();
    }
}

/// Creates the target database. Refuses if it already exists, so "restore into a new database"
/// can never silently overwrite an existing one.
async fn create_database(config: &ConnectionConfig, password: Option<&str>, database: &str) -> Result<()> {
    let exists =
        || err(format!("Database \"{database}\" already exists — pick it from the list to restore over it"));
    match config.db_type {
        DbType::Postgres => {
            let home = config.database.as_deref().filter(|d| !d.is_empty()).unwrap_or("postgres");
            let mut c = open_pg(config, password, Some(home)).await?;
            let found = c.rows(&format!("SELECT 1 FROM pg_database WHERE datname = {}", lit(database))).await?;
            if !found.is_empty() {
                return exists();
            }
            c.exec(&format!("CREATE DATABASE {}", ident(database))).await?;
            c.close().await;
        }
        DbType::Mysql => {
            use crate::db::mysql::{fetch, lit, quote_ident};
            let mut c = open_mysql(config, password, None).await?;
            let sql = format!("SELECT 1 FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {}", lit(database));
            if !fetch(&mut c, &sql).await?.is_empty() {
                return exists();
            }
            c.query_drop(format!("CREATE DATABASE {} DEFAULT CHARACTER SET utf8mb4", quote_ident(database))).await?;
            let _ = c.disconnect().await;
        }
    }
    Ok(())
}

enum Executor {
    /// Statements are sent as the exact bytes of the file, so raw binary data survives.
    Mysql(mysql_async::Conn),
    Postgres { conn: PgConn, transaction: bool, savepoints: bool },
}

impl Executor {
    async fn open(
        config: &ConnectionConfig,
        password: Option<&str>,
        database: &str,
        opts: &RestoreOptions,
    ) -> Result<Executor> {
        Ok(match config.db_type {
            DbType::Mysql => {
                let mut c = open_mysql(config, password, Some(database)).await?;
                c.query_drop("SET NAMES utf8mb4").await?;
                Executor::Mysql(c)
            }
            DbType::Postgres => {
                let mut conn = open_pg(config, password, Some(database)).await?;
                let transaction = opts.single_transaction;
                if transaction {
                    conn.exec("BEGIN").await?;
                }
                // Inside a transaction, a savepoint lets one failing statement be skipped.
                Executor::Postgres { conn, transaction, savepoints: transaction && opts.continue_on_error }
            }
        })
    }

    async fn run(&mut self, sql: &[u8]) -> Result<()> {
        match self {
            Executor::Mysql(c) => Ok(c.query_drop(sql).await?),
            Executor::Postgres { conn, savepoints: false, .. } => conn.simple(sql).await.map(|_| ()),
            Executor::Postgres { conn, .. } => {
                conn.exec("SAVEPOINT connectd_sp").await?;
                let out = conn.simple(sql).await;
                conn.exec(match out {
                    Ok(_) => "RELEASE SAVEPOINT connectd_sp",
                    Err(_) => "ROLLBACK TO SAVEPOINT connectd_sp",
                })
                .await?;
                out.map(|_| ())
            }
        }
    }

    /// Commits or rolls back; returns whether everything was rolled back.
    async fn close(self, ok: bool) -> Result<bool> {
        match self {
            Executor::Mysql(c) => {
                let _ = c.disconnect().await;
                Ok(false)
            }
            Executor::Postgres { mut conn, transaction, .. } => {
                if transaction {
                    conn.exec(if ok { "COMMIT" } else { "ROLLBACK" }).await?;
                }
                conn.close().await;
                Ok(transaction && !ok)
            }
        }
    }
}

static MYSQL_SKIP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(CREATE\s+(DATABASE|SCHEMA)|USE)\b").unwrap());
static PG_SKIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^CREATE\s+DATABASE\s").unwrap());
static PG_COPY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^COPY\s.*\sFROM\s+stdin").unwrap());

struct Restore<'a> {
    db_type: DbType,
    exec: Executor,
    opts: &'a RestoreOptions,
    job: &'a Job,
    progress: Progress<'a>,
    size: u64,
    read: Arc<AtomicU64>,
    result: RestoreResult,
}

impl Restore<'_> {
    async fn run_one(&mut self, sql: &[u8]) -> Result<()> {
        self.job.check()?;
        let head = String::from_utf8_lossy(&sql[..sql.len().min(8192)]);
        let head = strip_leading_comments(&head);
        // Statements that would redirect the restore away from the chosen database.
        // mysqldump --databases adds these; in MySQL "SCHEMA" is a synonym for "DATABASE".
        let skip = match self.db_type {
            DbType::Mysql => MYSQL_SKIP.is_match(head),
            DbType::Postgres => PG_SKIP.is_match(head),
        };
        if skip {
            self.result.skipped += 1;
            return Ok(());
        }
        if self.db_type == DbType::Postgres && PG_COPY.is_match(head) {
            return err(
                "This file uses COPY … FROM stdin (pg_dump default format), which needs psql. \
                 Create the dump with `pg_dump --inserts` or with ConnectD Backup.",
            );
        }
        let index = self.result.statements;
        self.result.statements += 1;
        if let Err(e) = self.exec.run(sql).await {
            let shown = String::from_utf8_lossy(&sql[..sql.len().min(1600)]);
            let mut text: String = shown.chars().take(400).collect();
            if text.len() < sql.len() {
                text.push('…');
            }
            if self.result.errors.len() < 100 {
                self.result.errors.push(RestoreError { index, message: e.to_string(), sql: text });
            }
            if !self.opts.continue_on_error {
                self.result.failed = true;
                return Err(e);
            }
        }
        self.progress.report(JobProgress {
            phase: "restore",
            bytes: self.read.load(Ordering::Relaxed),
            total_bytes: Some(self.size),
            statements: Some(self.result.statements),
            ..Default::default()
        });
        Ok(())
    }

    async fn run_all(&mut self, reader: &mut (dyn Read + Send), splitter: &mut SqlSplitter) -> Result<()> {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            let statements = if n == 0 { splitter.end() } else { splitter.push(&buf[..n]) };
            for sql in statements {
                self.run_one(&sql).await?;
            }
            if n == 0 {
                return Ok(());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_restore(
    config: &ConnectionConfig,
    password: Option<&str>,
    database: &str,
    path: &Path,
    opts: &RestoreOptions,
    job: &Job,
    on_progress: OnProgress<'_>,
) -> Result<RestoreResult> {
    let started = Instant::now();
    let size = std::fs::metadata(path)?.len();
    let (mut reader, _, read) = open_dump(path)?;
    if opts.create_database {
        create_database(config, password, database).await?;
    }
    let mut r = Restore {
        db_type: config.db_type,
        exec: Executor::open(config, password, database, opts).await?,
        opts,
        job,
        progress: Progress::new(on_progress),
        size,
        read,
        result: RestoreResult {
            statements: 0,
            skipped: 0,
            errors: vec![],
            failed: false,
            cancelled: false,
            rolled_back: false,
            duration_ms: 0,
        },
    };
    let mut splitter = SqlSplitter::new(config.db_type);
    match r.run_all(&mut *reader, &mut splitter).await {
        Ok(()) => {}
        Err(Error::Cancelled) => r.result.cancelled = true,
        Err(_) if r.result.failed => {}
        Err(e) => {
            r.result.failed = true;
            let index = r.result.statements;
            r.result.errors.push(RestoreError { index, message: e.to_string(), sql: String::new() });
        }
    }
    let Restore { exec, progress, mut result, .. } = r;
    match exec.close(!result.failed && !result.cancelled).await {
        Ok(rolled_back) => result.rolled_back = rolled_back,
        Err(e) if !result.failed && !result.cancelled => {
            // The final COMMIT failed (e.g. a deferred constraint): nothing was kept.
            result.failed = true;
            result.rolled_back = true;
            result.errors.push(RestoreError { index: result.statements, message: e.to_string(), sql: "COMMIT".into() });
        }
        Err(_) => result.rolled_back = config.db_type == DbType::Postgres && opts.single_transaction,
    }
    progress.flush();
    result.skipped += splitter.skipped_directives;
    result.duration_ms = started.elapsed().as_millis() as u64;
    Ok(result)
}
