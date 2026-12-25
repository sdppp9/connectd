import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type {
  ConnectionConfig,
  ConnectionInput,
  ConnectionExportResult,
  ImportOptions,
  ImportPreview,
  ImportResult,
  BackupFileInfo,
  BackupOptions,
  BackupResult,
  ConnectResult,
  JobProgress,
  RestoreOptions,
  RestoreResult,
  DatabaseStructure,
  ScriptResult,
  ExportPayload,
  DbType,
  HistoryEntry,
  QueryResult,
  Result,
  SavedQuery,
  SchemaSnapshot,
  TableStructure,
  UpdatePayload,
  UpdateResult
} from '../../../shared/types'

export interface SaveResult {
  config: ConnectionConfig
  passwordNotStored: boolean
}

export interface ExportResult {
  saved: boolean
  path?: string
}

export interface ConnectDeeApi {
  listConnections: () => Promise<Result<ConnectionConfig[]>>
  saveConnection: (input: ConnectionInput) => Promise<Result<SaveResult>>
  deleteConnection: (id: string) => Promise<Result<void>>
  testConnection: (input: ConnectionInput) => Promise<Result<void>>
  /** Passwords are included (encrypted) only when a passphrase is given. */
  exportConnections: (ids: string[], passphrase?: string) => Promise<Result<ConnectionExportResult>>
  /** Resolves to null when the user cancels the file dialog. */
  pickConnectionsFile: () => Promise<Result<ImportPreview | null>>
  importConnections: (filePath: string, opts: ImportOptions) => Promise<Result<ImportResult>>
  connect: (sessionId: string, connectionId: string, password?: string) => Promise<Result<ConnectResult>>
  disconnect: (sessionId: string) => Promise<Result<void>>
  status: (sessionId: string) => Promise<Result<boolean>>
  useDatabase: (sessionId: string, database: string | null) => Promise<Result<ConnectResult>>
  query: (sessionId: string, sql: string) => Promise<Result<QueryResult>>
  update: (sessionId: string, payload: UpdatePayload) => Promise<Result<UpdateResult>>
  introspect: (sessionId: string) => Promise<Result<SchemaSnapshot>>
  describeTable: (sessionId: string, database: string, table: string) => Promise<Result<TableStructure>>
  compareDatabases: (connectionId: string) => Promise<Result<string[]>>
  compareStructure: (connectionId: string, database: string) => Promise<Result<DatabaseStructure>>
  compareCreateTables: (
    connectionId: string,
    database: string,
    tables: string[]
  ) => Promise<Result<Record<string, string>>>
  applySync: (
    connectionId: string,
    database: string,
    statements: string[]
  ) => Promise<Result<ScriptResult>>
  exportResult: (payload: ExportPayload) => Promise<Result<ExportResult>>
  listHistory: () => Promise<Result<HistoryEntry[]>>
  clearHistory: () => Promise<Result<void>>
  listSavedQueries: () => Promise<Result<SavedQuery[]>>
  addSavedQuery: (name: string, sql: string, dbType?: DbType) => Promise<Result<SavedQuery>>
  deleteSavedQuery: (id: string) => Promise<Result<void>>
  /** Resolves to null when the user cancels the save dialog. */
  backupDatabase: (
    jobId: string,
    connectionId: string,
    database: string,
    opts: BackupOptions
  ) => Promise<Result<BackupResult | null>>
  pickBackupFile: () => Promise<Result<BackupFileInfo | null>>
  restoreDatabase: (
    jobId: string,
    connectionId: string,
    database: string,
    filePath: string,
    opts: RestoreOptions
  ) => Promise<Result<RestoreResult>>
  cancelJob: (jobId: string) => Promise<Result<void>>
  showItemInFolder: (filePath: string) => Promise<Result<void>>
  /** Subscribes to backup/restore progress; returns an unsubscribe function. */
  onJobProgress: (cb: (p: JobProgress) => void) => () => void
}

/** Calls the Rust backend (src-tauri/core/src/app.rs). It never rejects; errors come back as Result. */
async function call<T>(channel: string, ...args: unknown[]): Promise<Result<T>> {
  try {
    return await invoke<Result<T>>('api', { channel, args: args.map((a) => a ?? null) })
  } catch (err) {
    return { ok: false, error: String(err) }
  }
}

const api: ConnectDeeApi = {
  listConnections: () => call('conn:list'),
  saveConnection: (input) => call('conn:save', input),
  deleteConnection: (id) => call('conn:delete', id),
  testConnection: (input) => call('conn:test', input),
  exportConnections: (ids, passphrase) => call('conn:export', ids, passphrase),
  pickConnectionsFile: () => call('conn:importPick'),
  importConnections: (filePath, opts) => call('conn:import', filePath, opts),
  connect: (sessionId, connectionId, password) =>
    call('conn:connect', sessionId, connectionId, password),
  disconnect: (sessionId) => call('conn:disconnect', sessionId),
  status: (sessionId) => call('conn:status', sessionId),
  useDatabase: (sessionId, database) => call('db:use', sessionId, database),
  query: (sessionId, sql) => call('db:query', sessionId, sql),
  update: (sessionId, payload) => call('db:update', sessionId, payload),
  introspect: (sessionId) => call('db:introspect', sessionId),
  describeTable: (sessionId, database, table) =>
    call('db:describe', sessionId, database, table),
  compareDatabases: (connectionId) => call('compare:databases', connectionId),
  compareStructure: (connectionId, database) =>
    call('compare:structure', connectionId, database),
  compareCreateTables: (connectionId, database, tables) =>
    call('compare:createTables', connectionId, database, tables),
  applySync: (connectionId, database, statements) =>
    call('compare:apply', connectionId, database, statements),
  exportResult: (payload) => call('export:save', payload),
  listHistory: () => call('history:list'),
  clearHistory: () => call('history:clear'),
  listSavedQueries: () => call('saved:list'),
  addSavedQuery: (name, sql, dbType) => call('saved:add', name, sql, dbType),
  deleteSavedQuery: (id) => call('saved:delete', id),
  backupDatabase: (jobId, connectionId, database, opts) =>
    call('backup:run', jobId, connectionId, database, opts),
  pickBackupFile: () => call('restore:pick'),
  restoreDatabase: (jobId, connectionId, database, filePath, opts) =>
    call('restore:run', jobId, connectionId, database, filePath, opts),
  cancelJob: (jobId) => call('job:cancel', jobId),
  showItemInFolder: (filePath) => call('shell:showItem', filePath),
  onJobProgress: (cb) => {
    // Registration is asynchronous; an early unsubscribe has to wait for it.
    const registered = listen<JobProgress>('job:progress', (e) => cb(e.payload))
    return () => {
      void registered.then((unlisten) => unlisten())
    }
  }
}

declare global {
  interface Window {
    api: ConnectDeeApi
  }
}

window.api = api

/**
 * First start after the move from Electron (ConnectD 1.x): take over the theme, open tabs and
 * editor size, which that version kept in its own browser storage.
 */
export async function importLegacyPreferences(): Promise<void> {
  const DONE = 'connectd.migrated'
  try {
    if (localStorage.getItem(DONE)) return
    const prefs = await invoke<Record<string, string>>('legacy_preferences')
    for (const [key, value] of Object.entries(prefs)) {
      if (localStorage.getItem(key) === null) localStorage.setItem(key, value)
    }
    localStorage.setItem(DONE, '1')
  } catch {
    // Only preferences: start with the defaults.
  }
}
