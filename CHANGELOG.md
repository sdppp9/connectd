# Changelog

All notable changes to ConnectD are recorded here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions
follow [Semantic Versioning](https://semver.org/) (MAJOR.MINOR.PATCH).

## [Unreleased]

## [2.0.0] - 2026-12-25

ConnectD is now written in Rust. It looks and works the same, but the download is about 4 MB, the
program about 10 MB on disk, and after the first start it opens in under a second. Your saved connections, passwords,
history, saved queries, open tabs and settings from 1.x are picked up automatically, and backup and
connection files made by 1.x still open.

### Added
- `Ctrl +` / `Ctrl -` / `Ctrl 0` zoom the whole window.
- PostgreSQL array columns can be edited, as JSON (`["a", "b"]`).
- Binary columns are shown as text or `0x…` and can be edited.

### Changed
- The program now uses Microsoft Edge WebView2, which comes with Windows 11 and up-to-date
  Windows 10. When updating from 1.x, delete the old program folder instead of extracting over it.
- PostgreSQL dates and times are shown exactly as the server stores them. 1.x shifted `date` values
  by the time zone, so a day could look one day early.
- `BIT` columns are shown as numbers.
- If connecting or switching database fails, the tab keeps its previous connection.
- Running several statements at once on MySQL is still refused, now with a message that says why.
- Excel export refuses results over Excel's limit of 1,048,576 rows and shortens cells
  longer than 32,767 characters, instead of writing a file Excel can't open.

### Fixed
- Large MySQL `BIGINT` values (above 9,007,199,254,740,991) are exact. 1.x rounded them, which could
  also make edits miss the row.
- **CSV** in the result's **Export** menu was hidden behind the table header.
- Restoring a PostgreSQL backup now also restores indexes on the partitions of partitioned tables.

## [1.4.0] - 2026-11-10

### Added
- While browsing a table (**View data**), clicking a column header now sorts the whole table in
  the database (`ORDER BY … ASC`, then `DESC`, then off) instead of only the 100 rows on the page.
  For example, sort `id` descending to see the newest records first. Paging keeps the order, ties
  are broken by the primary key so no row is skipped or repeated, and the active sort is shown
  in the paging bar with a button to clear it.
- **First** and **Last** page buttons in the paging bar.

### Changed
- In a normal query result, header sorting still sorts only the rows returned (its tooltip now
  says so). Add `ORDER BY` to the query to sort in the database.

## [1.3.0] - 2026-11-03

### Added
- Export a database's structure to a `.sql` file, from **Backup & Export**: choose
  **Structure only** (no data) or **Structure + sample rows** (the first 10 rows of each table by
  default, adjustable). Sample files restore cleanly even when a sampled row points at a row that
  was left out; foreign keys still apply to new rows.

### Fixed
- Switching between query tabs no longer resets the result grid: sort order, filter, the
  highlighted row, scroll position and unsaved edits are kept per tab. Values written by
  **Save changes** also stay after switching (they used to revert on screen).
- Running a new query, opening another page of table data or closing a tab now asks first when the
  result has unsaved edits, instead of silently discarding them.
- Export (CSV / JSON / Excel) now includes values saved from the grid.

## [1.2.0] - 2026-09-30

### Added
- Click a row in the result grid to highlight the whole record, so it stays easy to follow
  while scrolling left and right through many columns. Click it again (or press Esc) to clear.
  With the grid focused, ↑ / ↓ move the highlight and scroll it into view. The highlight
  follows the record when you sort or filter.

## [1.1.0] - 2026-09-30

### Added
- Export / import saved connections as a `.json` file, from the Connections header.
  - Passwords are left out unless a passphrase is set; with one they are encrypted
    (scrypt + AES-256-GCM) and the importer needs the same passphrase.
  - Import shows a preview, marks connections that are already saved (same server, user and
    database) and lets you skip, replace or add them as a copy.

## 1.0.0 - 2026-09-30

First release.

### Added
- Saved MySQL / MariaDB and PostgreSQL connections, passwords encrypted with the OS keychain.
- Multiple query tabs, restored on restart.
- SQL editor with schema-aware autocomplete (Tab or Enter accepts), Run selected,
  Ctrl + mouse wheel font size and a resizable editor pane.
- Schema tree with view data and table structure editing.
- Result grid with filter and sort; duplicate column names from joins kept apart.
- Inline editing of query results, including joins (one transaction per save).
- Export results to CSV, JSON and Excel.
- Query history and saved queries.
- Compare & sync schema between two databases (tables, columns, indexes, foreign keys),
  with an optional automatic backup before applying.
- Full database backup (`.sql` / `.sql.gz`) and restore, including `mysqldump` and
  `pg_dump --inserts` files.
- Windows build as a zip (unzip and run `ConnectD.exe`).

[Unreleased]: https://github.com/sdppp9/connectd/compare/v2.0.0...HEAD
[2.0.0]: https://github.com/sdppp9/connectd/compare/v1.4.0...v2.0.0
[1.4.0]: https://github.com/sdppp9/connectd/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/sdppp9/connectd/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/sdppp9/connectd/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/sdppp9/connectd/releases/tag/v1.1.0
