//! The commands the UI can call, by channel name.

use crate::backup::writer::{DumpContents, Job};
use crate::backup::{default_backup_path, inspect_backup, run_backup, run_restore};
use crate::db::manager::Manager;
use crate::error::{err, Result};
use crate::export;
use crate::store::{connections::Connections, legacy, lists, transfer};
use crate::types::*;
use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// `(label, extensions)`
pub type Filter = (&'static str, &'static [&'static str]);

pub struct FileDialog {
    pub title: String,
    /// Save dialogs: suggested folder (optional) and file name.
    pub folder: Option<PathBuf>,
    pub file_name: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
}

/// What the desktop shell provides.
pub trait Host: Send + Sync {
    /// Resolves to None when the user cancels.
    fn save_file(&self, dialog: FileDialog) -> BoxFuture<'_, Option<PathBuf>>;
    fn open_file(&self, dialog: FileDialog) -> BoxFuture<'_, Option<PathBuf>>;
    fn show_in_folder(&self, path: &Path) -> Result<()>;
    fn job_progress(&self, p: JobProgress);
}

pub struct App {
    host: Arc<dyn Host>,
    data_dir: PathBuf,
    documents: PathBuf,
    connections: Connections,
    history: lists::History,
    saved: lists::SavedQueries,
    manager: Manager,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
}

/// Positional arguments of one call.
struct Args(Vec<Value>);

impl Args {
    fn take<T: DeserializeOwned>(&mut self, i: usize) -> Result<T> {
        let v = self.0.get_mut(i).map(Value::take).unwrap_or(Value::Null);
        serde_json::from_value(v).map_err(|e| format!("Invalid argument {}: {e}", i + 1).into())
    }
}

const MAX_IMPORT_BYTES: u64 = 5 * 1024 * 1024;

fn load_connection_file(path: &str) -> Result<transfer::ConnectionFile> {
    if std::fs::metadata(path)?.len() > MAX_IMPORT_BYTES {
        return err("File is too large to be a connections file");
    }
    transfer::parse_file(&String::from_utf8_lossy(&std::fs::read(path)?))
}

fn filter(name: &str, extensions: &[&str]) -> (String, Vec<String>) {
    (name.to_string(), extensions.iter().map(|e| e.to_string()).collect())
}

fn out(v: impl Serialize) -> Result<String> {
    Ok(serde_json::to_string(&v)?)
}

/// CPU-heavy or blocking work, off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

struct JobGuard<'a>(&'a App, String);

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        self.0.jobs.lock().unwrap().remove(&self.1);
    }
}

impl App {
    /// `app_data` is the roaming profile folder; the app's own data lives in `ConnectD` below it.
    pub fn new(app_data: &Path, documents: &Path, host: Arc<dyn Host>) -> Self {
        let data_dir = app_data.join("ConnectD");
        legacy::migrate_folders(app_data, &data_dir);
        App {
            host,
            documents: documents.to_path_buf(),
            connections: Connections::new(&data_dir),
            history: lists::History::new(&data_dir),
            saved: lists::SavedQueries::new(&data_dir),
            manager: Manager::default(),
            jobs: Mutex::default(),
            data_dir,
        }
    }

    pub fn close(&self) {
        for job in self.jobs.lock().unwrap().values() {
            job.cancel();
        }
        self.manager.close_all();
    }

    /// UI preferences saved by the 1.x versions.
    pub fn legacy_preferences(&self) -> Value {
        Value::Object(legacy::read_local_storage(&self.data_dir))
    }

    /// Runs one command; the reply is always `{"ok":true,"data":…}` or `{"ok":false,"error":…}`.
    pub async fn call(&self, channel: &str, args: Vec<Value>) -> String {
        match self.dispatch(channel, Args(args)).await {
            Ok(data) => format!("{{\"ok\":true,\"data\":{data}}}"),
            Err(e) => json!({ "ok": false, "error": e.to_string() }).to_string(),
        }
    }

    async fn dispatch(&self, channel: &str, mut a: Args) -> Result<String> {
        match channel {
            // ---- Connections ----
            "conn:list" => out(self.connections.list()),
            "conn:save" => out(self.connections.save(a.take(0)?)?),
            "conn:delete" => {
                let id: String = a.take(0)?;
                self.manager.disconnect_connection(&id);
                out(self.connections.remove(&id)?)
            }
            "conn:test" => {
                let i: ConnectionInput = a.take(0)?;
                let config = ConnectionConfig {
                    id: i.id.unwrap_or_else(|| "test".into()),
                    name: i.name,
                    db_type: i.db_type,
                    host: i.host,
                    port: i.port,
                    user: i.user,
                    database: i.database,
                    ssl: i.ssl,
                    has_password: false,
                };
                out(self.manager.test(config, i.password).await?)
            }
            "conn:connect" => {
                let (session, id): (String, String) = (a.take(0)?, a.take(1)?);
                let given: Option<String> = a.take(2)?;
                let config = self.config(&id)?;
                let password = given.or_else(|| self.connections.get_password(&id));
                out(self.manager.connect(&session, config, password).await?)
            }
            "conn:disconnect" => out(self.manager.disconnect(&a.take::<String>(0)?)),
            "conn:status" => out(self.manager.is_connected(&a.take::<String>(0)?)),
            "conn:export" => self.export_connections(a.take(0)?, a.take(1)?).await,
            "conn:importPick" => {
                let dialog = FileDialog {
                    title: "Import connections".into(),
                    folder: None,
                    file_name: None,
                    filters: vec![filter("ConnectD connections", &["json"]), filter("All files", &["*"])],
                };
                let Some(path) = self.host.open_file(dialog).await else { return out(Value::Null) };
                let path = path.to_string_lossy().into_owned();
                let file = load_connection_file(&path)?;
                out(ImportPreview {
                    items: transfer::preview_items(&file, &self.connections.list()),
                    encrypted: transfer::has_passwords(&file),
                    exported_at: file.exported_at,
                    file_path: path,
                })
            }
            "conn:import" => {
                let (path, opts): (String, ImportOptions) = (a.take(0)?, a.take(1)?);
                let duplicates = opts.duplicates;
                let picked = blocking(move || {
                    let file = load_connection_file(&path)?;
                    let passphrase = opts.passphrase.as_deref().filter(|p| !p.is_empty());
                    let all = transfer::read_file(&file, passphrase)?;
                    let chosen = all.into_iter().enumerate().filter(|(i, _)| opts.indexes.contains(i));
                    Ok(chosen.map(|(_, c)| c).collect::<Vec<_>>())
                })
                .await?;
                if picked.is_empty() {
                    return err("Choose at least one connection");
                }
                out(self.connections.import_many(picked, duplicates)?)
            }

            // ---- Queries ----
            "db:use" => out(self.manager.use_database(&a.take::<String>(0)?, a.take(1)?).await?),
            "db:query" => self.query(a.take(0)?, a.take(1)?).await,
            "db:update" => {
                let n = self.manager.update(&a.take::<String>(0)?, &a.take(1)?).await?;
                out(json!({ "updatedRows": n }))
            }
            "db:introspect" => out(self.manager.introspect(&a.take::<String>(0)?).await?),
            "db:describe" => {
                let (session, db, table): (String, String, String) = (a.take(0)?, a.take(1)?, a.take(2)?);
                out(self.manager.describe_table(&session, &db, &table).await?)
            }

            // ---- Schema compare / sync (throwaway connections) ----
            "compare:databases" => {
                let (config, password) = self.login(&a.take::<String>(0)?)?;
                out(self.manager.fetch_databases(config, password).await?)
            }
            "compare:structure" => {
                let (config, password) = self.login(&a.take::<String>(0)?)?;
                out(self.manager.fetch_structure(config, password, &a.take::<String>(1)?).await?)
            }
            "compare:createTables" => {
                let (config, password) = self.login(&a.take::<String>(0)?)?;
                let (db, tables): (String, Vec<String>) = (a.take(1)?, a.take(2)?);
                let ddl = self.manager.fetch_create_tables(config, password, &db, &tables).await?;
                out(Value::Object(ddl.into_iter().map(|(k, v)| (k, Value::String(v))).collect()))
            }
            "compare:apply" => self.apply_sync(a.take(0)?, a.take(1)?, a.take(2)?).await,

            // ---- Backup / restore ----
            "backup:run" => self.backup(a.take(0)?, a.take(1)?, a.take(2)?, a.take(3)?).await,
            "job:cancel" => {
                if let Some(job) = self.jobs.lock().unwrap().get(&a.take::<String>(0)?) {
                    job.cancel();
                }
                out(())
            }
            "restore:pick" => {
                let dialog = FileDialog {
                    title: "Choose a backup to restore".into(),
                    folder: None,
                    file_name: None,
                    filters: vec![filter("SQL dump", &["sql", "gz"]), filter("All files", &["*"])],
                };
                match self.host.open_file(dialog).await {
                    Some(path) => out(inspect_backup(&path)?),
                    None => out(Value::Null),
                }
            }
            "restore:run" => {
                self.restore(a.take(0)?, a.take(1)?, a.take(2)?, a.take(3)?, a.take(4)?).await
            }
            "shell:showItem" => out(self.host.show_in_folder(Path::new(&a.take::<String>(0)?))?),

            "export:save" => self.export_result(a.take(0)?).await,

            // ---- History / saved queries ----
            "history:list" => out(self.history.list()),
            "history:clear" => out(self.history.clear()?),
            "saved:list" => out(self.saved.list()),
            "saved:add" => out(self.saved.add(a.take(0)?, a.take(1)?, a.take(2)?)?),
            "saved:delete" => out(self.saved.remove(&a.take::<String>(0)?)?),
            _ => err(format!("Unknown command {channel}")),
        }
    }

    fn config(&self, id: &str) -> Result<ConnectionConfig> {
        self.connections.get_config(id).ok_or_else(|| "Connection not found".into())
    }

    fn login(&self, id: &str) -> Result<(ConnectionConfig, Option<String>)> {
        Ok((self.config(id)?, self.connections.get_password(id)))
    }

    /// History is a convenience: failing to write it must not fail the action itself.
    fn log(&self, entry: HistoryEntry) {
        let _ = self.history.add(entry);
    }

    async fn query(&self, session: String, sql: String) -> Result<String> {
        let name = self.manager.connection_name(&session).unwrap_or_else(|| "connection".into());
        let result = self.manager.query(&session, &sql).await;
        self.log(HistoryEntry {
            id: String::new(),
            ts: 0,
            connection_id: session,
            connection_name: name,
            sql,
            ok: result.is_ok(),
            row_count: result.as_ref().ok().map(|r| r.set.rows.len() as u64),
            duration_ms: result.as_ref().ok().map(|r| r.duration_ms),
            error: result.as_ref().err().map(|e| e.to_string()),
        });
        out(result?)
    }

    async fn apply_sync(&self, id: String, database: String, statements: Vec<String>) -> Result<String> {
        let (config, password) = self.login(&id)?;
        let start = Instant::now();
        let name = format!("{} · schema sync", config.name);
        let result = self.manager.apply_script(config, password, &database, &statements).await?;
        self.log(HistoryEntry {
            id: String::new(),
            ts: 0,
            connection_id: id,
            connection_name: name,
            sql: statements.join(";\n") + ";",
            ok: result.error.is_none(),
            row_count: None,
            duration_ms: Some(start.elapsed().as_millis() as u64),
            error: result.error.as_ref().map(|e| e.message.clone()),
        });
        out(result)
    }

    async fn export_connections(&self, ids: Vec<String>, passphrase: Option<String>) -> Result<String> {
        let items = self.connections.portable(&ids);
        if items.is_empty() {
            return err("Choose at least one connection");
        }
        // Validate (and derive the key) before asking where to save.
        let file = blocking(move || transfer::build_file(&items, passphrase.as_deref())).await?;
        let dialog = FileDialog {
            title: "Export connections".into(),
            folder: None,
            file_name: Some(format!("connectd-connections-{}.json", chrono::Utc::now().format("%Y-%m-%d"))),
            filters: vec![filter("ConnectD connections", &["json"])],
        };
        let Some(path) = self.host.save_file(dialog).await else { return out(json!({ "saved": false })) };
        std::fs::write(&path, serde_json::to_string_pretty(&file)?)?;
        out(json!({
            "saved": true,
            "path": path.to_string_lossy(),
            "count": file.connections.len(),
            "passwords": file.connections.iter().filter(|c| c.password.is_some()).count(),
        }))
    }

    async fn export_result(&self, p: ExportPayload) -> Result<String> {
        let ext = match p.format.as_str() {
            "csv" => "csv",
            "json" => "json",
            "xlsx" => "xlsx",
            other => return err(format!("Unknown export format {other}")),
        };
        let dialog = FileDialog {
            title: "Export result".into(),
            folder: None,
            file_name: Some(format!("{}.{ext}", p.suggested_name.as_deref().unwrap_or("result"))),
            filters: vec![filter(&ext.to_uppercase(), &[ext])],
        };
        let Some(path) = self.host.save_file(dialog).await else { return out(json!({ "saved": false })) };
        let target = path.clone();
        blocking(move || match ext {
            "csv" => export::csv(&target, &p.columns, &p.rows),
            "json" => export::json(&target, &p.rows),
            _ => export::xlsx(&target, &p.columns, &p.rows),
        })
        .await?;
        out(json!({ "saved": true, "path": path.to_string_lossy() }))
    }

    fn start_job(&self, id: &str) -> (Arc<Job>, JobGuard<'_>) {
        let job = Arc::new(Job::default());
        self.jobs.lock().unwrap().insert(id.to_string(), job.clone());
        (job, JobGuard(self, id.to_string()))
    }

    async fn backup(&self, job_id: String, id: String, database: String, opts: BackupOptions) -> Result<String> {
        let (config, password) = self.login(&id)?;
        let sample_rows = match opts.sample_rows.filter(|_| opts.include_data) {
            Some(n) if (1.0..=1_000_000.0).contains(&n.floor()) => Some(n as u64),
            Some(_) => return err("Sample rows must be between 1 and 1,000,000"),
            None => None,
        };
        let label = match (opts.include_data, sample_rows) {
            (false, _) => "structure".to_string(),
            (true, Some(n)) => format!("sample{n}"),
            (true, None) => String::new(),
        };
        let mut path = default_backup_path(&self.documents, &config.name, &database, opts.compress, &label)?;
        if opts.target == "ask" {
            let dialog = FileDialog {
                title: "Save backup".into(),
                folder: path.parent().map(Path::to_path_buf),
                file_name: path.file_name().map(|n| n.to_string_lossy().into_owned()),
                filters: vec![if opts.compress {
                    filter("Compressed SQL dump", &["gz"])
                } else {
                    filter("SQL dump", &["sql"])
                }],
            };
            match self.host.save_file(dialog).await {
                Some(p) => path = p,
                None => return out(Value::Null),
            }
        }
        let start = Instant::now();
        let (job, _guard) = self.start_job(&job_id);
        let contents = DumpContents { include_data: opts.include_data, sample_rows };
        let send = |p| self.host.job_progress(JobProgress { job_id: job_id.clone(), ..p });
        let result = run_backup(&config, password.as_deref(), &database, &path, contents, &job, &send).await?;
        let what = if opts.include_data && sample_rows.is_none() { "Backup" } else { "Structure export" };
        self.log(HistoryEntry {
            id: String::new(),
            ts: 0,
            connection_id: id,
            connection_name: format!("{} · backup", config.name),
            sql: format!("-- {what} of {database} → {}", result.file_path),
            ok: true,
            row_count: Some(result.rows),
            duration_ms: Some(start.elapsed().as_millis() as u64),
            error: None,
        });
        out(result)
    }

    async fn restore(
        &self,
        job_id: String,
        id: String,
        database: String,
        file: String,
        opts: RestoreOptions,
    ) -> Result<String> {
        let (config, password) = self.login(&id)?;
        let database = database.trim();
        if database.is_empty() {
            return err("Choose a target database");
        }
        let (job, _guard) = self.start_job(&job_id);
        let send = |p| self.host.job_progress(JobProgress { job_id: job_id.clone(), ..p });
        let result = run_restore(&config, password.as_deref(), database, Path::new(&file), &opts, &job, &send).await?;
        self.log(HistoryEntry {
            id: String::new(),
            ts: 0,
            connection_id: id,
            connection_name: format!("{} · restore", config.name),
            sql: format!("-- Restore {file} → {database}"),
            ok: !result.failed && !result.cancelled,
            row_count: Some(result.statements),
            duration_ms: Some(result.duration_ms),
            error: result.errors.first().map(|e| e.message.clone()),
        });
        out(result)
    }
}
