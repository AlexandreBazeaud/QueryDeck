use std::str::FromStr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow};
use sqlx::{Column, Row, TypeInfo, ValueRef};

use crate::driver::DatabaseDriver;
use crate::error::{CoreError, CoreResult};
use crate::model::{
    CellUpdateRequest, CellValue, ColumnMeta, ConnectionConfig, DatabaseMeta, DbEngine,
    QueryResult, ResultColumn, RowDeleteRequest, RowInsertRequest, SchemaTree, ServerInfo,
    TableMeta, TablePageResult,
};

pub struct SqliteDriver {
    pool: SqlitePool,
}

impl SqliteDriver {
    pub async fn connect(config: &ConnectionConfig) -> CoreResult<Self> {
        let path = config
            .database
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(config.host.as_str())
            .trim();

        if path.is_empty() {
            return Err(CoreError::InvalidConfig(
                "Indique le chemin du fichier SQLite (ex: C:\\data\\app.db).".into(),
            ));
        }

        let url = if path.starts_with("sqlite:") {
            path.to_string()
        } else {
            format!("sqlite://{path}")
        };

        let opts = SqliteConnectOptions::from_str(&url)?.create_if_missing(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(opts)
            .await?;

        Ok(Self { pool })
    }
}

#[async_trait]
impl DatabaseDriver for SqliteDriver {
    async fn server_info(&self) -> CoreResult<ServerInfo> {
        let version: String = sqlx::query_scalar("SELECT sqlite_version()")
            .fetch_one(&self.pool)
            .await?;

        Ok(ServerInfo {
            engine: DbEngine::Sqlite,
            version,
            current_database: Some("main".into()),
        })
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>> {
        Ok(vec![DatabaseMeta {
            name: "main".into(),
        }])
    }

    async fn get_schema_tree(&self, database: &str) -> CoreResult<SchemaTree> {
        let table_rows = sqlx::query(
            r#"
            SELECT name, type AS kind
            FROM sqlite_master
            WHERE type IN ('table', 'view')
              AND name NOT LIKE 'sqlite_%'
            ORDER BY name
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        let mut tables = Vec::with_capacity(table_rows.len());
        for row in table_rows {
            let name: String = row.try_get("name")?;
            let kind: String = row.try_get("kind")?;
            let pragma_sql = format!("PRAGMA table_info({})", quote_sqlite(&name));
            let col_rows = sqlx::query(&pragma_sql).fetch_all(&self.pool).await?;

            let mut columns = Vec::with_capacity(col_rows.len());
            for cr in col_rows {
                let notnull: i64 = cr.try_get("notnull").unwrap_or(0);
                let pk: i64 = cr.try_get("pk").unwrap_or(0);
                columns.push(ColumnMeta {
                    name: cr.try_get("name")?,
                    data_type: cr.try_get::<String, _>("type").unwrap_or_default(),
                    nullable: notnull == 0,
                    is_primary_key: pk > 0,
                    default_value: cr.try_get("dflt_value").ok().flatten(),
                });
            }

            tables.push(TableMeta {
                name,
                kind: kind.to_ascii_uppercase(),
                estimated_rows: None,
                columns,
            });
        }

        Ok(SchemaTree {
            database: database.to_string(),
            tables,
        })
    }

    async fn execute_query(
        &self,
        _query_id: &str,
        sql: &str,
        max_rows: usize,
    ) -> CoreResult<QueryResult> {
        let start = Instant::now();
        let trimmed = sql.trim();
        let upper = trimmed.to_ascii_uppercase();
        let returns_rows = upper.starts_with("SELECT")
            || upper.starts_with("PRAGMA")
            || upper.starts_with("EXPLAIN")
            || upper.starts_with("WITH")
            || upper.starts_with("VALUES")
            || upper.contains(" RETURNING ");

        if !returns_rows {
            let done = sqlx::query(trimmed).execute(&self.pool).await?;
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                rows_affected: done.rows_affected(),
                elapsed_ms: start.elapsed().as_millis() as u64,
                truncated: false,
            });
        }

        let fetched = sqlx::query(trimmed).fetch_all(&self.pool).await?;
        let elapsed_ms = start.elapsed().as_millis() as u64;

        let columns: Vec<ResultColumn> = fetched
            .first()
            .map(|r| {
                r.columns()
                    .iter()
                    .map(|c| ResultColumn {
                        name: c.name().to_string(),
                        type_name: c.type_info().name().to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let truncated = fetched.len() > max_rows;
        let limit = fetched.len().min(max_rows);
        let mut rows = Vec::with_capacity(limit);

        for row in fetched.into_iter().take(limit) {
            let mut cells = Vec::with_capacity(columns.len());
            for (idx, col) in row.columns().iter().enumerate() {
                cells.push(extract_sqlite_cell(&row, idx, col.type_info().name()));
            }
            rows.push(cells);
        }

        Ok(QueryResult {
            columns,
            rows,
            rows_affected: 0,
            elapsed_ms,
            truncated,
        })
    }

    async fn cancel_query(&self, _query_id: &str) -> CoreResult<bool> {
        Ok(false)
    }

    async fn fetch_table_page(
        &self,
        _database: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: Option<(String, bool)>,
    ) -> CoreResult<TablePageResult> {
        let tbl_q = quote_sqlite(table);
        let pragma_sql = format!("PRAGMA table_info({tbl_q})");
        let col_rows = sqlx::query(&pragma_sql).fetch_all(&self.pool).await?;

        let mut primary_keys = Vec::new();
        for cr in col_rows {
            let pk: i64 = cr.try_get("pk").unwrap_or(0);
            if pk > 0 {
                primary_keys.push(cr.try_get("name")?);
            }
        }

        let total_rows: Option<u64> = sqlx::query_scalar::<_, i64>(&format!(
            "SELECT COUNT(*) FROM {tbl_q}"
        ))
        .fetch_one(&self.pool)
        .await
        .ok()
        .map(|v| v.max(0) as u64);

        let order_clause = match order_by {
            Some((col, asc)) => format!(
                " ORDER BY {} {}",
                quote_sqlite(&col),
                if asc { "ASC" } else { "DESC" }
            ),
            None => String::new(),
        };

        let sql = format!("SELECT * FROM {tbl_q}{order_clause} LIMIT {limit} OFFSET {offset}");
        let result = self.execute_query("sqlite-table-page", &sql, limit).await?;

        Ok(TablePageResult {
            result,
            total_rows,
            primary_keys,
        })
    }

    async fn update_cell(&self, req: &CellUpdateRequest) -> CoreResult<u64> {
        if req.primary_keys.is_empty() {
            return Err(CoreError::InvalidConfig(
                "Édition impossible : cette table n'a pas de clé primaire.".into(),
            ));
        }

        let tbl_q = quote_sqlite(&req.table);
        let col_q = quote_sqlite(&req.column);

        let set_clause = if req.new_value.is_some() {
            format!("{col_q} = ?")
        } else {
            format!("{col_q} = NULL")
        };

        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_sqlite(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = ?"));
            }
        }

        let sql = format!(
            "UPDATE {tbl_q} SET {set_clause} WHERE {}",
            where_parts.join(" AND ")
        );

        let mut q = sqlx::query(&sql);
        if let Some(val) = &req.new_value {
            q = q.bind(val);
        }
        for (_, pk_val) in &req.primary_keys {
            match pk_val {
                CellValue::Null => {}
                CellValue::Bool(b) => q = q.bind(*b),
                CellValue::Int(i) => q = q.bind(*i),
                CellValue::UInt(u) => q = q.bind(*u as i64),
                CellValue::Float(f) => q = q.bind(*f),
                CellValue::Decimal(s)
                | CellValue::Text(s)
                | CellValue::Json(s)
                | CellValue::Date(s)
                | CellValue::Timestamp(s) => q = q.bind(s),
                CellValue::Bytes(_) => {
                    return Err(CoreError::InvalidConfig(
                        "Clé primaire binaire non supportée.".into(),
                    ));
                }
            }
        }

        let done = q.execute(&self.pool).await?;
        Ok(done.rows_affected())
    }

    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64> {
        let tbl_q = quote_sqlite(&req.table);

        if req.values.is_empty() {
            let sql = format!("INSERT INTO {tbl_q} DEFAULT VALUES");
            let done = sqlx::query(&sql).execute(&self.pool).await?;
            return Ok(done.rows_affected());
        }

        let cols: Vec<String> = req.values.iter().map(|(c, _)| quote_sqlite(c)).collect();
        let placeholders: Vec<&str> = req
            .values
            .iter()
            .map(|(_, v)| if v.is_some() { "?" } else { "NULL" })
            .collect();

        let sql = format!(
            "INSERT INTO {tbl_q} ({}) VALUES ({})",
            cols.join(", "),
            placeholders.join(", ")
        );
        let mut q = sqlx::query(&sql);
        for (_, val) in &req.values {
            if let Some(s) = val {
                q = q.bind(s);
            }
        }
        let done = q.execute(&self.pool).await?;
        Ok(done.rows_affected())
    }

    async fn delete_row(&self, req: &RowDeleteRequest) -> CoreResult<u64> {
        if req.primary_keys.is_empty() {
            return Err(CoreError::InvalidConfig(
                "Suppression impossible : cette table n'a pas de clé primaire.".into(),
            ));
        }

        let tbl_q = quote_sqlite(&req.table);
        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_sqlite(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = ?"));
            }
        }

        let sql = format!("DELETE FROM {tbl_q} WHERE {}", where_parts.join(" AND "));
        let mut q = sqlx::query(&sql);
        for (_, pk_val) in &req.primary_keys {
            match pk_val {
                CellValue::Null => {}
                CellValue::Bool(b) => q = q.bind(*b),
                CellValue::Int(i) => q = q.bind(*i),
                CellValue::UInt(u) => q = q.bind(*u as i64),
                CellValue::Float(f) => q = q.bind(*f),
                CellValue::Decimal(s)
                | CellValue::Text(s)
                | CellValue::Json(s)
                | CellValue::Date(s)
                | CellValue::Timestamp(s) => q = q.bind(s),
                CellValue::Bytes(_) => {
                    return Err(CoreError::InvalidConfig(
                        "Clé primaire binaire non supportée.".into(),
                    ));
                }
            }
        }
        let done = q.execute(&self.pool).await?;
        Ok(done.rows_affected())
    }

    async fn get_table_ddl(
        &self,
        _database: &str,
        table: &str,
        _kind: &str,
    ) -> CoreResult<Option<String>> {
        let ddl: Option<String> = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE name = ? AND type IN ('table', 'view') LIMIT 1",
        )
        .bind(table)
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        Ok(ddl.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.ends_with(';') {
                Some(trimmed.to_string())
            } else {
                Some(format!("{trimmed};"))
            }
        }))
    }

    async fn close(&self) {
        self.pool.close().await;
    }
}

fn quote_sqlite(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn extract_sqlite_cell(row: &SqliteRow, idx: usize, type_name: &str) -> CellValue {
    if let Ok(raw) = row.try_get_raw(idx) {
        if raw.is_null() {
            return CellValue::Null;
        }
    }

    match type_name {
        "BOOLEAN" => row
            .try_get::<bool, _>(idx)
            .map(CellValue::Bool)
            .unwrap_or(CellValue::Null),
        "INTEGER" => row
            .try_get::<i64, _>(idx)
            .map(CellValue::Int)
            .unwrap_or(CellValue::Null),
        "REAL" => row
            .try_get::<f64, _>(idx)
            .map(CellValue::Float)
            .unwrap_or(CellValue::Null),
        "BLOB" => row
            .try_get::<Vec<u8>, _>(idx)
            .map(|b| CellValue::Bytes(b.len()))
            .unwrap_or(CellValue::Null),
        _ => row
            .try_get::<String, _>(idx)
            .map(CellValue::Text)
            .or_else(|_| row.try_get::<i64, _>(idx).map(CellValue::Int))
            .or_else(|_| row.try_get::<f64, _>(idx).map(CellValue::Float))
            .or_else(|_| row.try_get::<Vec<u8>, _>(idx).map(|b| CellValue::Bytes(b.len())))
            .unwrap_or(CellValue::Null),
    }
}
