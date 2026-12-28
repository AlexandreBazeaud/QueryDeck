# Changelog

All notable changes to **QueryDeck** are documented in this file.

## [v0.6.1] - 2026-12-28

### Fixed
- **MariaDB / MySQL `BIT` column decoding**: fixed `BIT(n)` columns being serialized as `NULL` in both the results grid and SQL dumps by decoding them as `u64` / `bool` (with big-endian byte fallback).
- **MariaDB / MySQL `*_bin` collation text decoding**: fixed `VARCHAR`/`CHAR`/`TEXT` columns using binary collations (e.g. `utf8mb3_bin`, `ascii_bin`) being exported as `NULL /* BLOB (n bytes) */` by decoding valid UTF-8 payloads as `CellValue::Text` instead of discarding them as byte lengths.

## [v0.6.0] - 2026-12-28

### Added
- **Native Rust SQL Database Dump** (works across all 5 engines: MariaDB / MySQL, PostgreSQL, SQLite, SQL Server, and Oracle — no external CLI tools required, supports built-in SSH tunnels):
  - New **`Dump`** button in the sidebar next to the schema refresh button (`↻`).
  - Dedicated modal to choose dump mode (**Schema + Data**, **Schema only**, or **Data only**), toggle **`DROP TABLE / VIEW IF EXISTS`**, and select specific tables/views (`Tout` / `Aucune`, view badges, estimated row counts).
  - Native DDL extraction via `SHOW CREATE TABLE`/`VIEW` (MariaDB), `sqlite_master` (SQLite), and `DBMS_METADATA.GET_DDL` (Oracle), with automatic schema-based `CREATE TABLE` fallback (PostgreSQL, SQL Server, or restricted accounts).
  - Engine-specific identifier quoting, literal escaping, `FOREIGN_KEY_CHECKS` / `PRAGMA foreign_keys` guards, and batched `INSERT` statements (single-row for Oracle).
  - Streaming file writer (`BufWriter`, paginated reads), live table/row progress indicator, and one-click cancellation (**Arrêter le dump**).

## [v0.5.2] - 2026-12-20

### Added
- **Windows application icon & metadata**: designed a custom multi-resolution QueryDeck icon (`16px`–`256px`) and embedded it into `querydeck-gpui.exe` via `build.rs` (`winresource`, resource ID `1`) so it appears in Windows Explorer, the taskbar, Alt+Tab, Start Menu, and the GPUI window titlebar.
- **Windows Start Menu installer script**: added `scripts/install-windows.ps1` to install `QueryDeck.exe` into `%LOCALAPPDATA%\Programs\QueryDeck\`, create the Start Menu shortcut (`QueryDeck.lnk`), and register `App Paths` (`Win+R` → `QueryDeck`).

## [v0.5.1] - 2026-12-19

### Added
- **Copyable error messages**: added a one-click **`Copier`** button on every error banner across QueryDeck (query result errors, DML/DDL error panel, global error bar, connection test errors, and row insert errors).

### Fixed
- **Multi-statement execution via `▶ Exécuter (Ctrl+Enter)`**: selecting multiple `;`-separated queries and pressing `Ctrl+Enter` (or clicking `▶ Exécuter`) now automatically splits and runs them sequentially instead of sending the whole block in a single driver call.
- **SQL statement splitter**: now properly ignores `#` line comments (MariaDB / MySQL) and strips trailing `;` for Oracle compatibility.

## [v0.5.0] - 2026-12-13

### Added
- **Production & Staging Safety Guards**:
  - Static SQL risk analyzer (comment- and string-literal-aware) that intercepts `DROP`, `TRUNCATE`, `ALTER`, and `DELETE` / `UPDATE` without a `WHERE` clause on **`PROD`** and **`STAGING`** connections, displaying a confirmation modal with risk reasons and exact SQL preview before execution.
  - **Read-Only mode** per connection profile (`🔒 Lecture seule` toggle in connection modal, `RO` badge in sidebar and `🔒 LECTURE SEULE` badge in header): blocks write SQL statements and automatically disables inline grid editing, `+ Ligne`, and `Supprimer`.
- **SQL Productivity & Files**:
  - **Open / Save `.sql` scripts** via native Windows file dialogs (`Ctrl+O` / `Ctrl+S` and toolbar buttons).
  - **Saved Favorites / Snippets** (`★ Favoris` side drawer persisted in `%APPDATA%\QueryDeck\snippets.json`) to save and reopen frequent queries in one click.
  - **Multi-statement script runner (`▶▶ Script`)**: splits and runs `;`-separated scripts sequentially with full Read-Only / Prod safety checks, history logging, DDL schema refresh, and a per-statement execution report grid.
  - **Automatic session restoration**: remembers open SQL tabs, contents, linked file paths, and active tab across restarts (`%APPDATA%\QueryDeck\session.json`).
- **Transparent Auto-Reconnect**:
  - Automatic one-shot reconnection and retry across all network DBMS drivers (MariaDB, PostgreSQL, SQL Server, Oracle, and SSH tunnels) when idle connections or tunnels time out (`ORA-03113`, `ORA-02396`, `server has gone away`, `broken pipe`, `pool timed out`, `os error 10054`, etc.).
  - Proactive connection pool `max_lifetime` recycling and a one-click **`↻ Reconnecter`** button in the header bar.

## [v0.4.0] - 2026-12-04

### Added
- **Full Row CRUD in Results Grid** (across all 5 engines: MariaDB, PostgreSQL, SQLite, SQL Server, Oracle):
  - **`+ Ligne` modal**: lists table columns with types, supports `NULL`/default values, displays a live SQL preview, executes parameterized `INSERT` statements, refreshes the grid, and logs executed SQL in **History**.
  - **`Supprimer` row action**: highlights the selected row and shows a red confirmation bar (`Confirmer DELETE`) with exact `DELETE ... WHERE <PK>` SQL preview before execution, then logs the statement in **History**.
- **Real-time Grid Quick Filter**: instant client-side filtering across all columns directly in the results toolbar (with `X / Y lignes` counter) without modifying or re-running the SQL query.
- **Native File Export (`.csv`, `.json`, `.sql`)**:
  - Dedicated `CSV`, `JSON`, and `SQL` (`INSERT INTO ...`) export buttons opening the native Windows Save File dialog, respecting the active quick filter.
- **Oracle `tnsnames.ora` Assistant**:
  - Automatically detects `tnsnames.ora` via `%TNS_ADMIN%`, `%ORACLE_HOME%\network\admin`, or `PATH` (Instant Client / `oci.dll` directories), with a **Parcourir…** file picker for custom locations.
  - Parses standard `SERVICE_NAME`, `SID`, multi-alias (`A, B = ...`), comments, and multi-host RAC descriptors; clicking an alias in the Oracle connection modal auto-fills the connection fields in one click.

## [v0.3.0] - 2026-12-04

### Added
- **Oracle Database support** (`oracle` / ODPI-C):
  - Easy Connect (`host:port/service_name`), `tnsnames.ora` alias support, and SSH tunneling.
  - Dynamically loads Oracle Instant Client (`oci.dll`) at runtime only when connecting to Oracle (zero impact on machines without Instant Client).
  - Schema explorer (`ALL_TABLES`, `ALL_VIEWS`, `ALL_TAB_COLUMNS`, primary keys), `OFFSET ... FETCH NEXT` pagination, and parameterized inline cell editing (`UPDATE ... WHERE pk = :1 AND ROWNUM = 1` + commit).
- **SQL Editor upgrades**:
  - Native **SQL syntax highlighting** (keywords, functions, strings, numbers, comments, quoted identifiers).
  - **Schema-aware autocomplete** for tables, columns (including `table.` context), SQL keywords, and functions.
  - **Smart statement execution** (`Ctrl+Enter`): runs only the selected SQL or the statement under the cursor when multiple `;`-separated queries exist in a tab.
  - **SQL Formatter** (`Ctrl+Shift+F` or **Formater** button).

## [v0.2.0] - 2026-12-03

### Added
- **Multi-DBMS native drivers**: PostgreSQL (`sqlx`), SQLite (`sqlx`), and SQL Server / MSSQL (`tiberius`), with engine selector and engine badges (`MY`, `PG`, `SL`, `MS`).
- **Schema refresh**: manual `↻` refresh button in the sidebar + automatic schema refresh after `CREATE`, `DROP`, `ALTER`, or `RENAME` statements.
- **Resizable & auto-expanding SQL editor**: full-height editor when no table results are displayed, plus a draggable split handle between editor and results grid.

### Improved
- **Connection switching feedback**: immediate amber loading indicator in the sidebar, header, and status bar when switching connections; preserves the active working connection if the new target fails or times out.

## [v0.1.0] - 2026-12-03

### Added
- Initial **100% Rust + GPUI** native desktop release for Windows x64 (with automatic DirectX 11 WARP software fallback on GPU-less VDIs).
- MariaDB / MySQL driver with async pools, `KILL QUERY` cancellation, and built-in OpenSSH tunneling.
- Saved connection profiles with collapsible groups, environment badges (`Local`, `Dev`, `Staging`, `Prod`), and Windows Credential Manager (`keyring`) password storage.
- GPU-virtualized results grid (`uniform_list`) with 2D scrolling (`Shift + Wheel`), server-side pagination, column sorting, inline cell editing with `Voir SQL` preview, automatic `UPDATE` history logging, JSON cell inspector, and CSV export.
