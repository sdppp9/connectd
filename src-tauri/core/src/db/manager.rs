//! Live connections, one per tab, so the same saved connection can be open in several tabs
//! (e.g. production and development) without them interfering with each other.

use super::mysql::MySqlDriver;
use super::postgres::PostgresDriver;
use super::{editable, QueryExec};
use crate::error::Result;
use crate::types::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

pub enum Driver {
    Mysql(MySqlDriver),
    Postgres(PostgresDriver),
}

impl Driver {
    pub fn new(config: ConnectionConfig, password: Option<String>) -> Self {
        match config.db_type {
            DbType::Mysql => Driver::Mysql(MySqlDriver::new(config, password)),
            DbType::Postgres => Driver::Postgres(PostgresDriver::new(config, password)),
        }
    }

    /// Opens a connection now so that connection errors surface right away.
    async fn open(config: ConnectionConfig, password: Option<String>) -> Result<Driver> {
        let d = Driver::new(config, password);
        match &d {
            Driver::Mysql(m) => m.connect().await?,
            Driver::Postgres(p) => p.connect().await?,
        }
        Ok(d)
    }

    async fn query(&self, sql: &str) -> Result<QueryExec> {
        match self {
            Driver::Mysql(m) => m.query(sql).await,
            Driver::Postgres(p) => p.query(sql).await,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        match self {
            Driver::Mysql(m) => m.list_databases().await,
            Driver::Postgres(p) => p.list_databases().await,
        }
    }

    async fn current_database(&self) -> Result<Option<String>> {
        match self {
            Driver::Mysql(m) => m.current_database().await,
            Driver::Postgres(p) => p.current_database().await,
        }
    }

    /// `scope` limits MySQL to one database; a PostgreSQL connection always has exactly one.
    async fn introspect(&self, scope: Option<&str>) -> Result<SchemaSnapshot> {
        match self {
            Driver::Mysql(m) => m.introspect(scope).await,
            Driver::Postgres(p) => p.introspect().await,
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        match self {
            Driver::Mysql(m) => m.close(),
            Driver::Postgres(p) => p.close(),
        }
    }
}

struct Session {
    driver: Driver,
    schema: RwLock<Arc<SchemaSnapshot>>,
    config: ConnectionConfig,
    password: Option<String>,
}

#[derive(Default)]
pub struct Manager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

impl Manager {
    fn session(&self, id: &str) -> Result<Arc<Session>> {
        let found = self.sessions.lock().unwrap().get(id).cloned();
        found.ok_or_else(|| "Connection is not open. Please connect first.".into())
    }

    /// Opens (or replaces) a tab's connection. The previous one is only closed once the new one
    /// works, so a failed attempt leaves the tab as it was.
    pub async fn connect(&self, id: &str, config: ConnectionConfig, password: Option<String>) -> Result<ConnectResult> {
        let driver = Driver::open(config.clone(), password.clone()).await?;
        let databases = driver.list_databases().await.unwrap_or_default();
        let current_database = driver.current_database().await.unwrap_or_default();
        let schema = driver.introspect(current_database.as_deref()).await?;
        let session = Session { driver, schema: RwLock::new(Arc::new(schema.clone())), config, password };
        self.sessions.lock().unwrap().insert(id.to_string(), Arc::new(session));
        Ok(ConnectResult { schema, databases, current_database })
    }

    /// Switches a tab's database by reconnecting to it.
    pub async fn use_database(&self, id: &str, database: Option<String>) -> Result<ConnectResult> {
        let s = self.session(id)?;
        let config = ConnectionConfig { database: database.filter(|d| !d.is_empty()), ..s.config.clone() };
        self.connect(id, config, s.password.clone()).await
    }

    pub async fn test(&self, config: ConnectionConfig, password: Option<String>) -> Result<()> {
        Driver::open(config, password).await.map(|_| ())
    }

    pub fn disconnect(&self, id: &str) {
        self.sessions.lock().unwrap().remove(id);
    }

    /// Closes every tab that uses a saved connection (when it is deleted).
    pub fn disconnect_connection(&self, connection_id: &str) {
        self.sessions.lock().unwrap().retain(|_, s| s.config.id != connection_id);
    }

    pub fn close_all(&self) {
        self.sessions.lock().unwrap().clear();
    }

    pub fn is_connected(&self, id: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(id)
    }

    pub fn connection_name(&self, id: &str) -> Option<String> {
        self.sessions.lock().unwrap().get(id).map(|s| s.config.name.clone())
    }

    pub async fn introspect(&self, id: &str) -> Result<SchemaSnapshot> {
        let s = self.session(id)?;
        let current = s.driver.current_database().await.unwrap_or_default();
        let schema = s.driver.introspect(current.as_deref()).await?;
        *s.schema.write().unwrap() = Arc::new(schema.clone());
        Ok(schema)
    }

    pub async fn query(&self, id: &str, sql: &str) -> Result<QueryResult> {
        let s = self.session(id)?;
        let start = Instant::now();
        let res = s.driver.query(sql).await?;
        let duration_ms = start.elapsed().as_millis() as u64;
        let schema = s.schema.read().unwrap().clone();
        let editable = if res.columns.is_empty() {
            None
        } else {
            editable::detect(sql, &schema, &res.columns, &res.origins, s.config.db_type)
        };
        Ok(QueryResult {
            set: RowSet { columns: res.columns, rows: res.rows },
            duration_ms,
            affected_rows: res.affected_rows,
            message: res.message,
            editable,
        })
    }

    pub async fn describe_table(&self, id: &str, database: &str, table: &str) -> Result<TableStructure> {
        match &self.session(id)?.driver {
            Driver::Mysql(m) => m.describe_table(database, table).await,
            Driver::Postgres(p) => p.describe_table(database, table).await,
        }
    }

    pub async fn update(&self, id: &str, payload: &UpdatePayload) -> Result<u64> {
        match &self.session(id)?.driver {
            Driver::Mysql(m) => m.update(payload).await,
            Driver::Postgres(p) => p.update(payload).await,
        }
    }

    // ---- Throwaway connections (schema compare / sync) ----

    pub async fn fetch_databases(&self, config: ConnectionConfig, password: Option<String>) -> Result<Vec<String>> {
        Driver::open(config, password).await?.list_databases().await
    }

    async fn driver_for(&self, mut config: ConnectionConfig, password: Option<String>, database: &str) -> Result<Driver> {
        if !database.is_empty() {
            config.database = Some(database.to_string());
        }
        Driver::open(config, password).await
    }

    pub async fn fetch_structure(
        &self,
        config: ConnectionConfig,
        password: Option<String>,
        database: &str,
    ) -> Result<DatabaseStructure> {
        let db_type = config.db_type;
        let tables = match &self.driver_for(config, password, database).await? {
            Driver::Mysql(m) => m.describe_database(database).await?,
            Driver::Postgres(p) => p.describe_database().await?,
        };
        Ok(DatabaseStructure { db_type, database: database.to_string(), tables })
    }

    /// Native CREATE TABLE statements by table name (MySQL only; PostgreSQL has none).
    pub async fn fetch_create_tables(
        &self,
        config: ConnectionConfig,
        password: Option<String>,
        database: &str,
        tables: &[String],
    ) -> Result<Vec<(String, String)>> {
        match &self.driver_for(config, password, database).await? {
            Driver::Mysql(m) => m.show_create_tables(database, tables).await,
            Driver::Postgres(_) => Ok(vec![]),
        }
    }

    pub async fn apply_script(
        &self,
        config: ConnectionConfig,
        password: Option<String>,
        database: &str,
        statements: &[String],
    ) -> Result<ScriptResult> {
        match &self.driver_for(config, password, database).await? {
            Driver::Mysql(m) => m.execute_script(statements).await,
            Driver::Postgres(p) => p.execute_script(statements).await,
        }
    }
}
