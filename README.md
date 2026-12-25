# ConnectD

Desktop database client for **MySQL / MariaDB** and **PostgreSQL**, built with
Rust ([Tauri](https://tauri.app/)) and React + TypeScript. The program is about 10 MB.

## Download & install (Windows 10/11, 64-bit)

1. Open the [latest release](https://github.com/sdppp9/connectd/releases/latest) and download
   `ConnectD-<version>-win-x64.zip` under **Assets**.
2. Right-click the zip → **Properties** → tick **Unblock** → **OK**.
3. Right-click → **Extract All…** to a permanent folder, e.g. `C:\Apps\ConnectD`.
4. Run `ConnectD.exe`. No installer and no admin rights needed.
5. Windows may show **"Windows protected your PC"** the first time because the app is not
   code-signed. Click **More info → Run anyway**.

Keep `ConnectD.exe` and `WebView2Loader.dll` in the same folder. The program uses Microsoft Edge
WebView2, which is part of Windows 11 and of up-to-date Windows 10; if it is missing, ConnectD says
so and where to get it.

**Update:** delete the old app folder and extract the new zip in its place. Your connections,
history and settings live in `%APPDATA%\ConnectD` and `%LOCALAPPDATA%\ConnectD`, not in the app
folder, so they are kept. Version 2 opens everything saved by version 1.

**Uninstall:** delete the app folder. To also remove saved connections and history, delete
`%APPDATA%\ConnectD` and `%LOCALAPPDATA%\ConnectD`.

## Quick start

1. Click **+** in the sidebar → enter host, port, user, password (and optionally a database) →
   **Test** → **Save**.
2. Click the connection to connect. Tables and columns appear in the sidebar.
3. Type SQL in the editor (autocomplete suggests tables and columns) and press
   **Ctrl + Enter** or **Run**. Highlight part of the script to run only that part.
4. Double-click a cell in the result to edit it, then **Save changes**.
5. **Compare & Sync** and **Backup & Export** are in the top bar. Back up before syncing to production.
   Export the structure only (or with 10 sample rows per table) from **Backup & Export**.
6. Moving to another PC: use **Export connections** in the sidebar header, then
   **Import connections** on the other machine.

<details>
<summary>วิธีติดตั้ง (ภาษาไทย)</summary>

1. เข้า [หน้า Release ล่าสุด](https://github.com/sdppp9/connectd/releases/latest) แล้วโหลด
   `ConnectD-<version>-win-x64.zip` ในหัวข้อ **Assets**
2. คลิกขวาไฟล์ zip → **Properties** → ติ๊ก **Unblock** → **OK**
3. คลิกขวา → **Extract All…** ไปไว้ในโฟลเดอร์ถาวร เช่น `C:\Apps\ConnectD`
4. เปิด `ConnectD.exe` ได้เลย ไม่ต้องติดตั้ง ไม่ต้องใช้สิทธิ์ admin
5. ถ้าขึ้น **"Windows protected your PC"** ให้กด **More info → Run anyway**
   (ขึ้นเพราะโปรแกรมยังไม่ได้เซ็นชื่อผู้พัฒนา ไม่ใช่ไวรัส)

**อัปเดต:** ลบโฟลเดอร์โปรแกรมเดิม แล้วแตก zip ใหม่ไว้แทน connection, history และการตั้งค่าเก็บแยกไว้ใน
`%APPDATA%\ConnectD` จึงไม่หาย เวอร์ชัน 2 เปิดข้อมูลของเวอร์ชัน 1 ได้ทั้งหมด

**ใช้งาน:** กด **+** เพิ่ม connection → **Test** → **Save** → คลิกเพื่อเชื่อมต่อ → พิมพ์ SQL แล้วกด
**Ctrl + Enter** · ดับเบิลคลิกช่องในตารางผลลัพธ์เพื่อแก้ไข แล้วกด **Save changes** ·
ปุ่ม **Compare & Sync** และ **Backup** อยู่แถบด้านบน

</details>

## Features

- **Saved connections** — store host / port / user / password / database. Passwords are
  encrypted (AES-256-GCM, with a key protected by Windows DPAPI for your user account) and never
  written as plain text.
- **Export / import connections** — move saved connections to another machine as a `.json`
  file. Passwords are left out unless you set a passphrase, which encrypts them
  (scrypt + AES-256-GCM); the importer needs the same passphrase. Import previews the file,
  flags connections that are already saved (same server, user and database) and lets you
  skip, replace or copy them.
- **SQL editor with autocomplete** — CodeMirror 6 suggests SQL keywords plus real
  database / table / column names introspected from the live connection. **Tab** or
  **Enter** accepts a suggestion. Highlight part of the script and **Run selected**
  (or Ctrl/Cmd + Enter) runs only that part. Ctrl + mouse wheel changes the editor font
  size; drag the bar under the editor to resize it (double-click resets). Both are remembered.
- **Schema tree** — browse databases → tables → columns; double-click a table or click a
  column to insert its name into the editor.
- **Result grid** — filter, sortable columns, row count and execution time; `NULL` shown
  distinctly. Duplicate column names from joins are kept apart (`o.id`, `c.id`).
  Click a row to highlight the whole record (↑ / ↓ to move, Esc to clear).
  While browsing a table (View data, 100 rows per page), header clicks sort the whole table in
  the database (`ORDER BY`); First / Prev / Next / Last move between pages.
- **Inline editing, including joins** — the server reports which table and column every
  result column comes from; each source table whose full primary key is in the result is
  editable (double-click a cell). **Save changes** writes parameterized `UPDATE`s for all
  touched tables in one transaction, after a confirmation. Computed columns, aggregates,
  `UNION`s and tables whose key isn't selected stay read-only (marked with a lock). In a
  LEFT JOIN, cells of a row with no match can't be edited. PostgreSQL self-joins are
  read-only (the server can't tell the two references apart).
- **Export** — CSV, JSON, or Excel (`.xlsx`).
- **Query history** — every run is logged; click an entry to reload the SQL.
- **Compare & sync schema** — diff two databases (e.g. dev → prod): tables, columns, indexes
  and foreign keys. Generates the DDL to make the destination match the source; destructive
  statements are opt-in, the exact SQL is shown before running, and the destination can be
  backed up automatically first.
- **Backup & restore** — dump a whole database (structure + data, or structure only) to
  `.sql` / `.sql.gz` from a consistent snapshot, streamed so large tables don't fill memory.
  Restore into a new database or over an existing one (typed confirmation + optional safety
  backup of the target). PostgreSQL restores can run in one transaction. Also restores
  `mysqldump` files and `pg_dump --inserts` files. Auto backups go to
  `Documents\ConnectD Backups`.
  **Structure export:** the same dialog writes structure only (no data) or structure plus the
  first N rows of each table (default 10) — handy for setting up a dev database.
  Not included: users/grants, events (MySQL), RLS policies and custom non-enum types (PostgreSQL).
- **Modern UI** — Tailwind CSS, dark mode by default (toggle to light), Lucide icons.

## Architecture

- **Core** (`src-tauri/core`) is a plain Rust library with everything that touches databases and
  files: connection pools, queries, schema introspection, backup and restore, encrypted
  credentials, history and result export. It does not depend on the window, so it can be tested
  and driven from the command line (`examples/call.rs`).
- **Shell** (`src-tauri/src`) is the Tauri program: the window, file dialogs and one command that
  passes calls to the core.
- **UI** (`src/renderer`) is the React app. It has no database or file access of its own; every
  call goes through `src/renderer/src/lib/api.ts`. Types shared by both sides are in `src/shared`.

## Development

Needs [Rust](https://rustup.rs/) and Node.js.

```bash
npm install
npm run dev        # launch the app with hot reload
npm run typecheck  # type-check the UI
npm test           # Rust tests that need no database
npm run test:db    # Rust tests against real servers (see src-tauri/core/tests/live.rs)
```

Set `CONNECTD_HOME` to a folder to run with separate data, leaving your own connections alone.

## Packaging for Windows

```bash
npm run dist:win
```

This produces, in `release/`:

- **`ConnectD-<version>-win-x64.zip`** — `ConnectD.exe` and `WebView2Loader.dll`. Recipients
  **unzip it and run `ConnectD.exe`**. No installation needed.
- `win-unpacked/` — the same two files, unzipped.

`npm run install:local` (after `dist:win`) installs that build for the current user in
`%LOCALAPPDATA%\Programs\ConnectD` and adds Desktop and Start Menu shortcuts. Run it again
after each build to update; saved connections are kept.
It also adds an uninstaller: **Start Menu → Uninstall ConnectD**, or **Settings → Apps →
Installed apps → ConnectD → Uninstall**. It asks whether to delete saved connections and
history too (default: keep). `npm run uninstall:local` removes the app without asking and keeps
the data.

### Why zip and not an installer?

The build is **not code-signed**, and unsigned installers are frequently flagged by antivirus as
suspicious (false positive). A plain zipped program triggers this far less. Windows SmartScreen may
still warn on first launch — click **More info → Run anyway**. Removing the warning entirely needs
a code-signing certificate.

## Notes

- Inline update targets rows by their primary key using `<=>` (MySQL) /
  `IS NOT DISTINCT FROM` (PostgreSQL) for null-safe matching.
- Numeric/`BIGINT`/`DECIMAL`/`NUMERIC` values are returned as strings to avoid precision
  loss.

## Versioning

Versions follow [SemVer](https://semver.org/); every release is listed in
[CHANGELOG.md](CHANGELOG.md) and published as a GitHub release with the Windows zip attached.
