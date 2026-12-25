# ConnectD — notes for Claude

Desktop DB client (Rust + Tauri 2, UI in React + TypeScript) for MySQL and PostgreSQL. See README.md.
The owner writes in Thai; reply in Thai.

## Every change that ships: bump the version and log it

1. Add an entry to `CHANGELOG.md` (Keep a Changelog: Added / Changed / Fixed / Removed),
   written for users, not a list of files.
2. Bump the version with SemVer:
   - PATCH (1.1.0 → 1.1.1): bug fixes only
   - MINOR (1.1.0 → 1.2.0): new features, backwards compatible
   - MAJOR (1.x → 2.0.0): breaking changes (e.g. saved data or file formats that no longer load)
   Use `npm version <patch|minor|major> --no-git-tag-version` so package.json,
   package-lock.json and the Rust packages stay in sync (`scripts/sync-version.mjs` runs with it). Move the `[Unreleased]` notes under the new version heading
   with today's date and update the compare links at the bottom.
3. `npm run typecheck` and `npm test`, then `npm run dist:win` (the zip name carries the version), then
   `npm run install:local` to update the owner's installed copy
   (`%LOCALAPPDATA%\Programs\ConnectD`, opened from the Desktop / Start Menu shortcut).
   It refuses while ConnectD is running; ask the owner to close it.
4. Commit (`Release vX.Y.Z` for the version bump), tag `vX.Y.Z`, push with tags, and create a
   GitHub release: `gh release create vX.Y.Z release/ConnectD-X.Y.Z-win-x64.zip --notes-file <that version's changelog section>`.

Several small edits in one session are one release, not one version each.

## Checks
- The GitHub repo (sdppp9/connectd) is **public**: never commit credentials, real hostnames,
  database dumps or test data from the owner's databases.
- `npm run typecheck` and `npm test` must pass; after touching `src-tauri/core/src/db` or `backup`,
  also `npm run test:db` (needs throwaway MySQL, MariaDB and PostgreSQL servers).
- Run test copies with `CONNECTD_HOME=<empty folder>` so the owner's real data is never touched.
- Databases the owner connects to include production: destructive operations must show the
  exact SQL and require typed confirmation.
