use std::collections::HashSet;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use chrono::Local;

use crate::driver::DatabaseDriver;
use crate::error::{CoreError, CoreResult};
use crate::model::{CellValue, DbEngine, SchemaTree, TableMeta};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpMode {
    SchemaAndData,
    SchemaOnly,
    DataOnly,
}

impl DumpMode {
    pub fn label(&self) -> &'static str {
        match self {
            DumpMode::SchemaAndData => "Schéma + Données",
            DumpMode::SchemaOnly => "Schéma seul (DDL)",
            DumpMode::DataOnly => "Données seules (INSERT)",
        }
    }

    pub fn include_schema(&self) -> bool {
        matches!(self, DumpMode::SchemaAndData | DumpMode::SchemaOnly)
    }

    pub fn include_data(&self) -> bool {
        matches!(self, DumpMode::SchemaAndData | DumpMode::DataOnly)
    }
}

#[derive(Debug, Clone)]
pub struct DumpOptions {
    pub database: String,
    pub engine: DbEngine,
    pub mode: DumpMode,
    pub tables: Vec<String>,
    pub include_drop: bool,
    pub batch_size: usize,
    pub insert_batch_size: usize,
}

impl DumpOptions {
    pub fn new(database: String, engine: DbEngine, tables: Vec<String>) -> Self {
        let insert_batch_size = match engine {
            DbEngine::Oracle => 1,
            _ => 100,
        };
        Self {
            database,
            engine,
            mode: DumpMode::SchemaAndData,
            tables,
            include_drop: true,
            batch_size: 500,
            insert_batch_size,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DumpProgress {
    pub current_table: String,
    pub table_index: usize,
    pub total_tables: usize,
    pub rows_dumped: u64,
}

#[derive(Debug, Clone)]
pub struct DumpStats {
    pub tables_dumped: usize,
    pub rows_dumped: u64,
    pub bytes_written: u64,
    pub elapsed_ms: u64,
}

pub fn quote_ident(engine: DbEngine, ident: &str) -> String {
    match engine {
        DbEngine::MariaDb => format!("`{}`", ident.replace('`', "``")),
        DbEngine::SqlServer => format!("[{}]", ident.replace(']', "]]")),
        DbEngine::Postgres | DbEngine::Sqlite | DbEngine::Oracle => {
            format!("\"{}\"", ident.replace('"', "\"\""))
        }
    }
}

pub fn format_qualified_table(engine: DbEngine, database: &str, table: &str) -> String {
    match engine {
        DbEngine::MariaDb => {
            if database.is_empty() {
                quote_ident(engine, table)
            } else {
                format!(
                    "{}.{}",
                    quote_ident(engine, database),
                    quote_ident(engine, table)
                )
            }
        }
        DbEngine::Postgres | DbEngine::SqlServer | DbEngine::Oracle => {
            if let Some((schema, name)) = table.split_once('.') {
                format!(
                    "{}.{}",
                    quote_ident(engine, schema),
                    quote_ident(engine, name)
                )
            } else {
                quote_ident(engine, table)
            }
        }
        DbEngine::Sqlite => quote_ident(engine, table),
    }
}

pub fn format_sql_literal(engine: DbEngine, cell: &CellValue) -> String {
    match cell {
        CellValue::Null => "NULL".to_string(),
        CellValue::Bool(b) => match engine {
            DbEngine::Postgres => {
                if *b {
                    "TRUE".to_string()
                } else {
                    "FALSE".to_string()
                }
            }
            _ => {
                if *b {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
        },
        CellValue::Int(i) => i.to_string(),
        CellValue::UInt(u) => u.to_string(),
        CellValue::Float(f) => {
            if f.is_finite() {
                f.to_string()
            } else {
                "NULL".to_string()
            }
        }
        CellValue::Decimal(d) => d.clone(),
        CellValue::Text(s) | CellValue::Json(s) | CellValue::Date(s) | CellValue::Timestamp(s) => {
            escape_sql_string(engine, s)
        }
        CellValue::Bytes(n) => format!("NULL /* BLOB ({n} bytes) */"),
    }
}

fn escape_sql_string(engine: DbEngine, s: &str) -> String {
    match engine {
        DbEngine::MariaDb => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('\'');
            for ch in s.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '\'' => out.push_str("\\'"),
                    '\0' => out.push_str("\\0"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    _ => out.push(ch),
                }
            }
            out.push('\'');
            out
        }
        _ => format!("'{}'", s.replace('\'', "''")),
    }
}

pub fn build_drop_statement(engine: DbEngine, database: &str, table: &TableMeta) -> String {
    let qname = format_qualified_table(engine, database, &table.name);
    let is_view = table.kind.eq_ignore_ascii_case("VIEW");
    match engine {
        DbEngine::Oracle => {
            let obj = if is_view { "VIEW" } else { "TABLE" };
            let escaped = table.name.replace('\'', "''");
            format!(
                "BEGIN EXECUTE IMMEDIATE 'DROP {obj} {}'; EXCEPTION WHEN OTHERS THEN NULL; END;\n/ -- {escaped}",
                qname
            )
        }
        _ => {
            let obj = if is_view { "VIEW" } else { "TABLE" };
            format!("DROP {obj} IF EXISTS {qname};")
        }
    }
}

pub fn build_create_table_ddl(engine: DbEngine, database: &str, table: &TableMeta) -> String {
    let qname = format_qualified_table(engine, database, &table.name);
    let mut lines: Vec<String> = Vec::with_capacity(table.columns.len() + 1);
    let mut pk_cols: Vec<String> = Vec::new();

    for col in &table.columns {
        let mut def = format!(
            "  {} {}",
            quote_ident(engine, &col.name),
            if col.data_type.is_empty() {
                "TEXT".to_string()
            } else {
                col.data_type.clone()
            }
        );
        if !col.nullable {
            def.push_str(" NOT NULL");
        }
        if let Some(default) = &col.default_value {
            let d = default.trim();
            if !d.is_empty() {
                def.push_str(" DEFAULT ");
                def.push_str(d);
            }
        }
        if col.is_primary_key {
            pk_cols.push(quote_ident(engine, &col.name));
        }
        lines.push(def);
    }

    if !pk_cols.is_empty() {
        lines.push(format!("  PRIMARY KEY ({})", pk_cols.join(", ")));
    }

    format!("CREATE TABLE {qname} (\n{}\n);", lines.join(",\n"))
}

struct CountingWriter<W: Write> {
    inner: W,
    bytes: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, bytes: 0 }
    }

    fn write_str(&mut self, s: &str) -> CoreResult<()> {
        let b = s.as_bytes();
        self.inner
            .write_all(b)
            .map_err(|e| CoreError::InvalidConfig(format!("Erreur d'écriture : {e}")))?;
        self.bytes += b.len() as u64;
        Ok(())
    }

    fn flush(&mut self) -> CoreResult<()> {
        self.inner
            .flush()
            .map_err(|e| CoreError::InvalidConfig(format!("Erreur flush : {e}")))
    }
}

pub async fn dump_database<F>(
    driver: Arc<dyn DatabaseDriver>,
    schema: &SchemaTree,
    options: &DumpOptions,
    output_path: &Path,
    cancel_flag: Option<Arc<AtomicBool>>,
    mut on_progress: F,
) -> CoreResult<DumpStats>
where
    F: FnMut(DumpProgress) + Send,
{
    let started = Instant::now();
    let file = File::create(output_path)
        .map_err(|e| CoreError::InvalidConfig(format!("Impossible de créer le fichier : {e}")))?;
    let mut writer = CountingWriter::new(BufWriter::with_capacity(64 * 1024, file));

    let selected_set: HashSet<&str> = options.tables.iter().map(|s| s.as_str()).collect();
    let mut ordered_tables: Vec<&TableMeta> = schema
        .tables
        .iter()
        .filter(|t| selected_set.contains(t.name.as_str()))
        .collect();

    // Emit BASE TABLEs before VIEWs so views can reference tables when restoring
    ordered_tables.sort_by_key(|t| {
        if t.kind.eq_ignore_ascii_case("VIEW") {
            1u8
        } else {
            0u8
        }
    });

    let total_tables = ordered_tables.len();
    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    // Header
    writer.write_str(&format!(
        "-- QueryDeck SQL Dump\n\
         -- Engine   : {}\n\
         -- Database : {}\n\
         -- Mode     : {}\n\
         -- Tables   : {}\n\
         -- Date     : {}\n\n",
        options.engine.display_name(),
        options.database,
        options.mode.label(),
        total_tables,
        now
    ))?;

    // Engine preamble
    match options.engine {
        DbEngine::MariaDb => {
            writer.write_str("SET NAMES utf8mb4;\nSET FOREIGN_KEY_CHECKS = 0;\n\n")?;
        }
        DbEngine::Sqlite => {
            writer.write_str("PRAGMA foreign_keys = OFF;\n\n")?;
        }
        _ => {}
    }

    let mut rows_dumped_total: u64 = 0;
    let mut tables_dumped: usize = 0;
    let batch_size = options.batch_size.max(1);
    let insert_batch_size = options.insert_batch_size.max(1);

    for (idx, table) in ordered_tables.iter().enumerate() {
        if let Some(flag) = &cancel_flag {
            if flag.load(Ordering::Relaxed) {
                return Err(CoreError::Cancelled);
            }
        }

        let is_view = table.kind.eq_ignore_ascii_case("VIEW");
        let qtable = format_qualified_table(options.engine, &options.database, &table.name);

        on_progress(DumpProgress {
            current_table: table.name.clone(),
            table_index: idx + 1,
            total_tables,
            rows_dumped: rows_dumped_total,
        });

        writer.write_str(&format!(
            "-- ------------------------------------------------------------\n\
             -- {} : {}\n\
             -- ------------------------------------------------------------\n",
            if is_view { "View" } else { "Table" },
            table.name
        ))?;

        if options.mode.include_schema() {
            if options.include_drop {
                let drop_sql = build_drop_statement(options.engine, &options.database, table);
                writer.write_str(&format!("{drop_sql}\n"))?;
            }

            let ddl = match driver
                .get_table_ddl(&options.database, &table.name, &table.kind)
                .await
            {
                Ok(Some(sql)) => sql,
                _ => {
                    if is_view {
                        format!(
                            "-- DDL native non disponible pour la vue {}\n",
                            table.name
                        )
                    } else {
                        build_create_table_ddl(options.engine, &options.database, table)
                    }
                }
            };
            writer.write_str(&format!("{ddl}\n\n"))?;
        }

        if options.mode.include_data() && !is_view {
            let mut offset = 0usize;
            let mut table_rows = 0u64;

            loop {
                if let Some(flag) = &cancel_flag {
                    if flag.load(Ordering::Relaxed) {
                        return Err(CoreError::Cancelled);
                    }
                }

                let page = driver
                    .fetch_table_page(&options.database, &table.name, batch_size, offset, None)
                    .await?;
                let res = page.result;
                if res.rows.is_empty() {
                    break;
                }

                let col_list = res
                    .columns
                    .iter()
                    .map(|c| quote_ident(options.engine, &c.name))
                    .collect::<Vec<_>>()
                    .join(", ");

                let fetched = res.rows.len();
                for chunk in res.rows.chunks(insert_batch_size) {
                    if insert_batch_size == 1 {
                        let row = &chunk[0];
                        let vals = row
                            .iter()
                            .map(|c| format_sql_literal(options.engine, c))
                            .collect::<Vec<_>>()
                            .join(", ");
                        writer.write_str(&format!(
                            "INSERT INTO {qtable} ({col_list}) VALUES ({vals});\n"
                        ))?;
                    } else {
                        writer.write_str(&format!("INSERT INTO {qtable} ({col_list}) VALUES\n"))?;
                        for (r_idx, row) in chunk.iter().enumerate() {
                            let vals = row
                                .iter()
                                .map(|c| format_sql_literal(options.engine, c))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let sep = if r_idx + 1 == chunk.len() { ";" } else { "," };
                            writer.write_str(&format!("  ({vals}){sep}\n"))?;
                        }
                    }
                }

                table_rows += fetched as u64;
                rows_dumped_total += fetched as u64;
                offset += fetched;

                on_progress(DumpProgress {
                    current_table: table.name.clone(),
                    table_index: idx + 1,
                    total_tables,
                    rows_dumped: rows_dumped_total,
                });

                if fetched < batch_size {
                    break;
                }
            }

            if table_rows == 0 {
                writer.write_str(&format!("-- (0 ligne dans {})\n\n", table.name))?;
            } else {
                writer.write_str(&format!("-- ({table_rows} lignes exportées)\n\n"))?;
            }
        }

        tables_dumped += 1;
    }

    // Engine epilogue
    match options.engine {
        DbEngine::MariaDb => {
            writer.write_str("SET FOREIGN_KEY_CHECKS = 1;\n")?;
        }
        DbEngine::Sqlite => {
            writer.write_str("PRAGMA foreign_keys = ON;\n")?;
        }
        _ => {}
    }

    writer.flush()?;

    Ok(DumpStats {
        tables_dumped,
        rows_dumped: rows_dumped_total,
        bytes_written: writer.bytes,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ColumnMeta;

    #[test]
    fn quotes_identifiers_per_engine() {
        assert_eq!(quote_ident(DbEngine::MariaDb, "user`s"), "`user``s`");
        assert_eq!(quote_ident(DbEngine::Postgres, "user\"s"), "\"user\"\"s\"");
        assert_eq!(quote_ident(DbEngine::Sqlite, "items"), "\"items\"");
        assert_eq!(quote_ident(DbEngine::SqlServer, "a]b"), "[a]]b]");
        assert_eq!(quote_ident(DbEngine::Oracle, "EMP"), "\"EMP\"");
    }

    #[test]
    fn formats_qualified_tables() {
        assert_eq!(
            format_qualified_table(DbEngine::MariaDb, "app", "users"),
            "`app`.`users`"
        );
        assert_eq!(
            format_qualified_table(DbEngine::Postgres, "app", "public.users"),
            "\"public\".\"users\""
        );
        assert_eq!(
            format_qualified_table(DbEngine::SqlServer, "app", "dbo.users"),
            "[dbo].[users]"
        );
        assert_eq!(
            format_qualified_table(DbEngine::Sqlite, "main", "users"),
            "\"users\""
        );
    }

    #[test]
    fn escapes_sql_literals() {
        assert_eq!(
            format_sql_literal(DbEngine::MariaDb, &CellValue::Text("it's\nnew".into())),
            "'it\\'s\\nnew'"
        );
        assert_eq!(
            format_sql_literal(DbEngine::Postgres, &CellValue::Text("it's".into())),
            "'it''s'"
        );
        assert_eq!(
            format_sql_literal(DbEngine::Postgres, &CellValue::Bool(true)),
            "TRUE"
        );
        assert_eq!(
            format_sql_literal(DbEngine::MariaDb, &CellValue::Bool(false)),
            "0"
        );
        assert_eq!(
            format_sql_literal(DbEngine::Sqlite, &CellValue::Bytes(42)),
            "NULL /* BLOB (42 bytes) */"
        );
    }

    #[test]
    fn builds_create_table_ddl_fallback() {
        let table = TableMeta {
            name: "users".into(),
            kind: "BASE TABLE".into(),
            estimated_rows: Some(10),
            columns: vec![
                ColumnMeta {
                    name: "id".into(),
                    data_type: "INTEGER".into(),
                    nullable: false,
                    is_primary_key: true,
                    default_value: None,
                },
                ColumnMeta {
                    name: "email".into(),
                    data_type: "VARCHAR(255)".into(),
                    nullable: false,
                    is_primary_key: false,
                    default_value: None,
                },
                ColumnMeta {
                    name: "active".into(),
                    data_type: "BOOLEAN".into(),
                    nullable: true,
                    is_primary_key: false,
                    default_value: Some("1".into()),
                },
            ],
        };

        let ddl = build_create_table_ddl(DbEngine::Postgres, "app", &table);
        assert!(ddl.contains("CREATE TABLE \"users\" ("));
        assert!(ddl.contains("\"id\" INTEGER NOT NULL"));
        assert!(ddl.contains("\"email\" VARCHAR(255) NOT NULL"));
        assert!(ddl.contains("\"active\" BOOLEAN DEFAULT 1"));
        assert!(ddl.contains("PRIMARY KEY (\"id\")"));
    }
}
