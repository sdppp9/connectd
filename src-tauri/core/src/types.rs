//! Data exchanged with the UI. Mirrors `src/shared/types.ts`; field names are camelCase there.

use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbType {
    Mysql,
    Postgres,
}

impl DbType {
    pub fn as_str(self) -> &'static str {
        match self {
            DbType::Mysql => "mysql",
            DbType::Postgres => "postgres",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub db_type: DbType,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssl: Option<bool>,
    #[serde(default)]
    pub has_password: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(rename = "type")]
    pub db_type: DbType,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub ssl: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableInfo {
    pub database: String,
    pub name: String,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SchemaSnapshot {
    pub databases: Vec<String>,
    pub tables: Vec<TableInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnDetail {
    pub name: String,
    #[serde(rename = "type")]
    pub column_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub is_primary_key: bool,
    pub extra: String,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexDetail {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    #[serde(rename = "type")]
    pub index_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_parts: Option<Vec<Option<i64>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignKeyDetail {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferrable: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableStructure {
    pub database: String,
    pub table: String,
    pub columns: Vec<ColumnDetail>,
    pub indexes: Vec<IndexDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreign_keys: Option<Vec<ForeignKeyDetail>>,
}

impl TableStructure {
    pub fn empty(database: &str, table: &str) -> Self {
        TableStructure {
            database: database.into(),
            table: table.into(),
            columns: vec![],
            indexes: vec![],
            foreign_keys: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseStructure {
    pub db_type: DbType,
    pub database: String,
    pub tables: Vec<TableStructure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScriptError {
    pub index: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptResult {
    pub total: usize,
    pub executed: usize,
    pub rolled_back: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ScriptError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResult {
    pub schema: SchemaSnapshot,
    pub databases: Vec<String>,
    pub current_database: Option<String>,
}

/// Rows stay as arrays in memory and are written as `{column: value}` objects for the UI.
#[derive(Debug, Clone, Default)]
pub struct RowSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

struct RowRef<'a>(&'a [String], &'a [Value]);

impl Serialize for RowRef<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in self.0.iter().zip(self.1) {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl RowSet {
    fn rows_ref(&self) -> RowsRef<'_> {
        RowsRef(self)
    }
}

struct RowsRef<'a>(&'a RowSet);

impl Serialize for RowsRef<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.0.rows.len()))?;
        for r in &self.0.rows {
            seq.serialize_element(&RowRef(&self.0.columns, r))?;
        }
        seq.end()
    }
}

#[derive(Debug, Clone)]
pub struct QueryResult {
    pub set: RowSet,
    pub duration_ms: u64,
    pub affected_rows: Option<u64>,
    pub message: Option<String>,
    pub editable: Option<EditableMeta>,
}

impl Serialize for QueryResult {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("columns", &self.set.columns)?;
        m.serialize_entry("rows", &self.set.rows_ref())?;
        m.serialize_entry("rowCount", &self.set.rows.len())?;
        m.serialize_entry("durationMs", &self.duration_ms)?;
        if let Some(a) = self.affected_rows {
            m.serialize_entry("affectedRows", &a)?;
        }
        if let Some(t) = &self.message {
            m.serialize_entry("message", t)?;
        }
        m.serialize_entry("editable", &self.editable)?;
        m.end()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditableTable {
    pub database: String,
    pub table: String,
    pub label: String,
    pub primary_key: Vec<String>,
    pub pk_columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EditableColumn {
    pub table: usize,
    pub column: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EditableMeta {
    pub tables: Vec<EditableTable>,
    #[serde(serialize_with = "ser_pairs")]
    pub columns: Vec<(String, EditableColumn)>,
}

fn ser_pairs<S: Serializer>(v: &[(String, EditableColumn)], s: S) -> Result<S::Ok, S::Error> {
    let mut m = s.serialize_map(Some(v.len()))?;
    for (k, c) in v {
        m.serialize_entry(k, c)?;
    }
    m.end()
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateChange {
    pub pk: Map<String, Value>,
    pub column: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTarget {
    #[serde(default)]
    pub database: Option<String>,
    pub table: String,
    pub primary_key: Vec<String>,
    pub changes: Vec<UpdateChange>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdatePayload {
    pub targets: Vec<UpdateTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    #[serde(default)]
    pub id: String,
    pub connection_id: String,
    pub connection_name: String,
    pub sql: String,
    #[serde(default)]
    pub ts: i64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_type: Option<DbType>,
    pub ts: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPayload {
    pub format: String,
    pub columns: Vec<String>,
    pub rows: Vec<Map<String, Value>>,
    #[serde(default)]
    pub suggested_name: Option<String>,
}

// ---- Backup / restore ----

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupOptions {
    pub include_data: bool,
    #[serde(default)]
    pub sample_rows: Option<f64>,
    pub compress: bool,
    pub target: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    pub job_id: String,
    pub phase: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tables_done: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tables_total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statements: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupResult {
    pub file_path: String,
    pub tables: usize,
    pub rows: u64,
    pub bytes: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupFileInfo {
    pub file_path: String,
    pub size: u64,
    pub compressed: bool,
    pub engine: Option<DbType>,
    pub database: Option<String>,
    pub created_at: Option<String>,
    pub source: &'static str,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOptions {
    pub create_database: bool,
    pub single_transaction: bool,
    pub continue_on_error: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreError {
    pub index: u64,
    pub message: String,
    pub sql: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResult {
    pub statements: u64,
    pub skipped: u64,
    pub errors: Vec<RestoreError>,
    pub failed: bool,
    pub cancelled: bool,
    pub rolled_back: bool,
    pub duration_ms: u64,
}

// ---- Connection export / import ----

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewItem {
    pub name: String,
    #[serde(rename = "type")]
    pub db_type: DbType,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    pub has_password: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    pub encrypted: bool,
    pub items: Vec<ImportPreviewItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Duplicates {
    Skip,
    Replace,
    Copy,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImportOptions {
    pub indexes: Vec<usize>,
    pub duplicates: Duplicates,
    #[serde(default)]
    pub passphrase: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub added: u32,
    pub replaced: u32,
    pub skipped: u32,
    pub passwords: u32,
    pub passwords_not_stored: u32,
}
