# QueryDeck

A **fast, native, free SQL desktop client** built in **100% Rust + [GPUI](https://www.gpui.rs/)** — designed as a lightweight alternative to DataGrip with no subscription and no JVM/Electron overhead.

## Download

Pre-built Windows binaries (`QueryDeck-windows-x64.exe` and `.zip`) are published automatically on the **[Releases](https://github.com/AlexandreBazeaud/QueryDeck/releases/latest)** page.

> **VDI / No-GPU friendly:** On Windows machines without a dedicated GPU, GPUI automatically falls back to Windows' built-in DirectX 11 software renderer (WARP).

## Features

* **Multi-DBMS native engines**: **MariaDB / MySQL**, **PostgreSQL**, **SQLite**, **SQL Server (MSSQL)**, and **Oracle** (ODPI-C, dynamically loads Oracle Instant Client at runtime only when connecting to Oracle).
* **Saved connections with collapsible groups**: organize profiles into folders, tag environments (`Local`, `Dev`, `Staging`, `Prod`), and store passwords securely in the **Windows Credential Manager** (`keyring` — never written in plaintext).
* **Built-in SSH tunneling**: opens an OpenSSH tunnel automatically in the background without a console window (supports private keys, `~/.ssh/config`, and Windows `ssh-agent`).
* **Fast schema explorer**: collapsible tables (`▸`/`▾`), instant search filtering, manual refresh (`↻`), and automatic refresh after DDL queries (`CREATE`/`ALTER`/`DROP`/`RENAME`).
* **DataGrip-style SQL editor & real query cancellation**:
  * Native SQL syntax highlighting (keywords, functions, strings, numbers, comments, identifiers).
  * Schema-aware autocomplete for tables, columns (`table.`), SQL keywords, and functions.
  * Smart execution (`Ctrl+Enter`) runs only the selected text or the statement under the cursor.
  * Built-in SQL formatter (`Ctrl+Shift+F` or **Formater** button), auto-expanding full-height editor when no table results are shown, and draggable split handle.
  * **Stop (`KILL QUERY` / `pg_cancel_backend` / Oracle break)** to cancel running queries server-side.
* **GPU-virtualized results grid (`uniform_list`)**:
  * Compact single-line rows (`26 px`), smart SQL type-based column widths, vertical wheel scroll + horizontal scroll (`Shift + Wheel` or scrollbar).
  * Server-side pagination (`◀` / `▶`) and column sorting.
  * **Inline cell editing** (double-click on any table or filtered `SELECT ... WHERE` query with a primary key), **`Voir SQL` preview** before committing, and **automatic history logging** of every executed `UPDATE`.
  * Cell inspector with automatic **JSON pretty-printing** and **CSV** clipboard export.

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Enter` | Execute selected SQL or statement at cursor |
| `Ctrl+Shift+F` | Format SQL query |
| `Ctrl+T` | New SQL tab |
| `Ctrl+W` | Close active tab |
| `Shift + Wheel` | Horizontal scroll in results grid |
| `Double-click` on cell | Edit cell inline |
| `Escape` | Cancel inline edit |

## Architecture

```text
crates/
├── core/      # Pure Rust DB engine (drivers, SSH tunnel, keyring storage, history)
└── ui-gpui/   # Native GPU desktop UI (gpui-kit 0.12)
```

## Local Development

Prerequisites: Rust `stable` (`x86_64-pc-windows-msvc`) + Visual Studio C++ Build Tools.

```powershell
# Run in dev mode (GPUI dependencies compiled with opt-level = 2)
cargo run -p querydeck-gpui

# Build standalone release binary
cargo build --release -p querydeck-gpui
```

### Publishing a Release

```powershell
git tag v0.1.0
git push origin v0.1.0
```

The GitHub Actions workflow [release.yml](.github/workflows/release.yml) automatically compiles and attaches `QueryDeck-windows-x64.exe` and `QueryDeck-windows-x64.zip` to the GitHub Release.
