use std::collections::HashMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sqlx::mysql::{
    MySqlConnectOptions, MySqlConnection, MySqlPool, MySqlPoolOptions, MySqlRow, MySqlSslMode,
};
use sqlx::{Column, Connection, Row, TypeInfo, ValueRef};
use tokio::sync::RwLock;

use crate::driver::DatabaseDriver;
use crate::error::{CoreError, CoreResult};
use crate::model::{
    CellUpdateRequest, CellValue, ColumnMeta, ConnectionConfig, DatabaseMeta, DbEngine,
    QueryResult, ResultColumn, RowDeleteRequest, RowInsertRequest, SchemaTree, ServerInfo,
    TableMeta, TablePageResult,
};
use crate::tunnel::SshTunnel;

pub struct MariaDbDriver {
    pool: MySqlPool,
    active_queries: RwLock<HashMap<String, u64>>,
    _tunnel: Option<SshTunnel>,
}

impl MariaDbDriver {
    pub async fn connect(config: &ConnectionConfig) -> CoreResult<Self> {
        let tunnel = match &config.ssh_tunnel {
            Some(ssh) if ssh.enabled => {
                Some(SshTunnel::open(ssh, &config.host, config.port).await?)
            }
            _ => None,
        };

        let (connect_host, connect_port) = match &tunnel {
            Some(t) => ("127.0.0.1", t.local_port()),
            None => (config.host.as_str(), config.port),
        };

        let mut opts = MySqlConnectOptions::new()
            .host(connect_host)
            .port(connect_port)
            .username(&config.username);

        if tunnel.is_some()
            || connect_host == "127.0.0.1"
            || connect_host.eq_ignore_ascii_case("localhost")
        {
            opts = opts.ssl_mode(MySqlSslMode::Disabled);
        }

        if let Some(pwd) = &config.password {
            opts = opts.password(pwd);
        }
        if let Some(db) = &config.database {
            if !db.is_empty() {
                opts = opts.database(db);
            }
        }

        // Test a single direct connection first so real network/auth/SSL errors
        // are surfaced immediately instead of a generic "pool timed out".
        let test_conn = tokio::time::timeout(
            Duration::from_secs(6),
            MySqlConnection::connect_with(&opts),
        )
        .await
        .map_err(|_| {
            crate::error::CoreError::InvalidConfig(format!(
                "Délai dépassé (6s) en essayant de joindre {connect_host}:{connect_port}"
            ))
        })??;
        let _ = test_conn.close().await;

        let pool = MySqlPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(8))
            .idle_timeout(Duration::from_secs(60))
            .max_lifetime(Duration::from_secs(600))
            .test_before_acquire(true)
            .connect_with(opts)
            .await?;

        Ok(Self {
            pool,
            active_queries: RwLock::new(HashMap::new()),
            _tunnel: tunnel,
        })
    }
}

#[async_trait]
impl DatabaseDriver for MariaDbDriver {
    async fn server_info(&self) -> CoreResult<ServerInfo> {
        let row = sqlx::query("SELECT VERSION() AS version, DATABASE() AS current_db")
            .fetch_one(&self.pool)
            .await?;

        let version: String = row.try_get("version")?;
        let current_database: Option<String> = row.try_get("current_db")?;

        Ok(ServerInfo {
            engine: DbEngine::MariaDb,
            version,
            current_database,
        })
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>> {
        let rows = sqlx::query(
            "SELECT SCHEMA_NAME AS name FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut dbs = Vec::with_capacity(rows.len());
        for row in rows {
            dbs.push(DatabaseMeta {
                name: row.try_get("name")?,
            });
        }
        Ok(dbs)
    }

    async fn get_schema_tree(&self, database: &str) -> CoreResult<SchemaTree> {
        let table_rows = sqlx::query(
            r#"
            SELECT
                TABLE_NAME AS name,
                TABLE_TYPE AS kind,
                TABLE_ROWS AS estimated_rows
            FROM information_schema.TABLES
            WHERE TABLE_SCHEMA = ?
            ORDER BY TABLE_NAME
            "#,
        )
        .bind(database)
        .fetch_all(&self.pool)
        .await?;

        let col_rows = sqlx::query(
            r#"
            SELECT
                TABLE_NAME AS table_name,
                COLUMN_NAME AS name,
                COLUMN_TYPE AS data_type,
                IS_NULLABLE AS is_nullable,
                COLUMN_KEY AS column_key,
                COLUMN_DEFAULT AS default_value
            FROM information_schema.COLUMNS
            WHERE TABLE_SCHEMA = ?
            ORDER BY TABLE_NAME, ORDINAL_POSITION
            "#,
        )
        .bind(database)
        .fetch_all(&self.pool)
        .await?;

        let mut tables: Vec<TableMeta> = Vec::with_capacity(table_rows.len());
        for row in table_rows {
            tables.push(TableMeta {
                name: row.try_get("name")?,
                kind: row.try_get("kind")?,
                estimated_rows: row.try_get::<Option<u64>, _>("estimated_rows")?,
                columns: Vec::new(),
            });
        }

        for row in col_rows {
            let table_name: String = row.try_get("table_name")?;
            let is_nullable: String = row.try_get("is_nullable")?;
            let column_key: String = row.try_get("column_key")?;
            let col = ColumnMeta {
                name: row.try_get("name")?,
                data_type: row.try_get("data_type")?,
                nullable: is_nullable.eq_ignore_ascii_case("YES"),
                is_primary_key: column_key == "PRI",
                default_value: row.try_get("default_value")?,
            };
            if let Some(t) = tables.iter_mut().find(|t| t.name == table_name) {
                t.columns.push(col);
            }
        }

        Ok(SchemaTree {
            database: database.to_string(),
            tables,
        })
    }

    async fn execute_query(
        &self,
        query_id: &str,
        sql: &str,
        max_rows: usize,
    ) -> CoreResult<QueryResult> {
        let start = Instant::now();
        let trimmed = sql.trim();

        let mut conn = self.pool.acquire().await?;
        let conn_id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
            .fetch_one(&mut *conn)
            .await?;

        self.active_queries
            .write()
            .await
            .insert(query_id.to_string(), conn_id);

        let upper = trimmed.to_ascii_uppercase();
        let returns_rows = upper.starts_with("SELECT")
            || upper.starts_with("SHOW")
            || upper.starts_with("DESCRIBE")
            || upper.starts_with("DESC ")
            || upper.starts_with("EXPLAIN")
            || upper.starts_with("WITH");

        let outcome: CoreResult<QueryResult> = if !returns_rows {
            match sqlx::query(trimmed).execute(&mut *conn).await {
                Ok(done) => Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    rows_affected: done.rows_affected(),
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    truncated: false,
                }),
                Err(e) => Err(map_query_error(e)),
            }
        } else {
            match sqlx::query(trimmed).fetch_all(&mut *conn).await {
                Ok(fetched) => {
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
                            cells.push(extract_cell(&row, idx, col.type_info().name()));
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
                Err(e) => Err(map_query_error(e)),
            }
        };

        self.active_queries.write().await.remove(query_id);
        outcome
    }

    async fn cancel_query(&self, query_id: &str) -> CoreResult<bool> {
        let conn_id = self.active_queries.read().await.get(query_id).copied();
        if let Some(id) = conn_id {
            let kill_sql = format!("KILL QUERY {id}");
            let _ = sqlx::query(&kill_sql).execute(&self.pool).await;
            return Ok(true);
        }
        Ok(false)
    }

    async fn fetch_table_page(
        &self,
        database: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: Option<(String, bool)>,
    ) -> CoreResult<TablePageResult> {
        let pk_rows = sqlx::query(
            r#"
            SELECT COLUMN_NAME AS name
            FROM information_schema.COLUMNS
            WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND COLUMN_KEY = 'PRI'
            ORDER BY ORDINAL_POSITION
            "#,
        )
        .bind(database)
        .bind(table)
        .fetch_all(&self.pool)
        .await?;

        let mut primary_keys = Vec::with_capacity(pk_rows.len());
        for row in pk_rows {
            primary_keys.push(row.try_get("name")?);
        }

        let db_q = quote_ident(database);
        let tbl_q = quote_ident(table);

        let total_rows: Option<u64> = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM {db_q}.{tbl_q}"
        ))
        .fetch_one(&self.pool)
        .await
        .ok();

        let order_clause = match order_by {
            Some((col, asc)) => format!(
                " ORDER BY {} {}",
                quote_ident(&col),
                if asc { "ASC" } else { "DESC" }
            ),
            None => String::new(),
        };

        let sql = format!(
            "SELECT * FROM {db_q}.{tbl_q}{order_clause} LIMIT {limit} OFFSET {offset}"
        );

        let result = self.execute_query("table-page", &sql, limit).await?;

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

        let db_q = quote_ident(&req.database);
        let tbl_q = quote_ident(&req.table);
        let col_q = quote_ident(&req.column);

        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_ident(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = ?"));
            }
        }

        let set_clause = if req.new_value.is_some() {
            format!("{col_q} = ?")
        } else {
            format!("{col_q} = NULL")
        };

        let sql = format!(
            "UPDATE {db_q}.{tbl_q} SET {set_clause} WHERE {} LIMIT 1",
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
                CellValue::UInt(u) => q = q.bind(*u),
                CellValue::Float(f) => q = q.bind(*f),
                CellValue::Decimal(s)
                | CellValue::Text(s)
                | CellValue::Json(s)
                | CellValue::Date(s)
                | CellValue::Timestamp(s) => q = q.bind(s),
                CellValue::Bytes(_) => {
                    return Err(CoreError::InvalidConfig(
                        "Clé primaire binaire (BLOB) non supportée pour l'édition inline.".into(),
                    ));
                }
            }
        }

        let done = q.execute(&self.pool).await?;
        Ok(done.rows_affected())
    }

    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64> {
        let db_q = quote_ident(&req.database);
        let tbl_q = quote_ident(&req.table);

        if req.values.is_empty() {
            let sql = format!("INSERT INTO {db_q}.{tbl_q} () VALUES ()");
            let done = sqlx::query(&sql).execute(&self.pool).await?;
            return Ok(done.rows_affected());
        }

        let cols: Vec<String> = req.values.iter().map(|(c, _)| quote_ident(c)).collect();
        let placeholders: Vec<&str> = req
            .values
            .iter()
            .map(|(_, v)| if v.is_some() { "?" } else { "NULL" })
            .collect();

        let sql = format!(
            "INSERT INTO {db_q}.{tbl_q} ({}) VALUES ({})",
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

        let db_q = quote_ident(&req.database);
        let tbl_q = quote_ident(&req.table);
        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_ident(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = ?"));
            }
        }

        let sql = format!(
            "DELETE FROM {db_q}.{tbl_q} WHERE {} LIMIT 1",
            where_parts.join(" AND ")
        );
        let mut q = sqlx::query(&sql);
        for (_, pk_val) in &req.primary_keys {
            match pk_val {
                CellValue::Null => {}
                CellValue::Bool(b) => q = q.bind(*b),
                CellValue::Int(i) => q = q.bind(*i),
                CellValue::UInt(u) => q = q.bind(*u),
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
        database: &str,
        table: &str,
        kind: &str,
    ) -> CoreResult<Option<String>> {
        let obj = if kind.eq_ignore_ascii_case("VIEW") {
            "VIEW"
        } else {
            "TABLE"
        };
        let target = if database.is_empty() {
            quote_ident(table)
        } else {
            format!("{}.{}", quote_ident(database), quote_ident(table))
        };
        let sql = format!("SHOW CREATE {obj} {target}");
        let row = sqlx::query(&sql).fetch_optional(&self.pool).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        // Column 1 is "Create Table" or "Create View"
        let ddl: String = row.try_get(1)?;
        let trimmed = ddl.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(format!("{trimmed};")))
        }
    }

    async fn close(&self) {
        self.pool.close().await;
    }
}

fn quote_ident(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

fn map_query_error(err: sqlx::Error) -> CoreError {
    if let sqlx::Error::Database(ref db_err) = err {
        if db_err.code().as_deref() == Some("70100") {
            return CoreError::Cancelled;
        }
    }
    CoreError::Database(err)
}

fn extract_cell(row: &MySqlRow, idx: usize, type_name: &str) -> CellValue {
    if let Ok(raw) = row.try_get_raw(idx) {
        if raw.is_null() {
            return CellValue::Null;
        }
    }

    match type_name {
        "BOOLEAN" | "BOOL" => row
            .try_get::<bool, _>(idx)
            .map(CellValue::Bool)
            .unwrap_or(CellValue::Null),
        "BIT" => row
            .try_get::<u64, _>(idx)
            .map(CellValue::UInt)
            .or_else(|_| row.try_get::<bool, _>(idx).map(CellValue::Bool))
            .or_else(|_| {
                row.try_get::<Vec<u8>, _>(idx)
                    .map(|b| CellValue::UInt(decode_bit_bytes(&b)))
            })
            .unwrap_or(CellValue::Null),
        "TINYINT" | "SMALLINT" | "INT" | "MEDIUMINT" | "BIGINT" => row
            .try_get::<i64, _>(idx)
            .map(CellValue::Int)
            .unwrap_or(CellValue::Null),
        "TINYINT UNSIGNED" | "SMALLINT UNSIGNED" | "INT UNSIGNED" | "MEDIUMINT UNSIGNED"
        | "BIGINT UNSIGNED" => row
            .try_get::<u64, _>(idx)
            .map(CellValue::UInt)
            .unwrap_or(CellValue::Null),
        "FLOAT" | "DOUBLE" => row
            .try_get::<f64, _>(idx)
            .map(CellValue::Float)
            .unwrap_or(CellValue::Null),
        "DECIMAL" | "NEWDECIMAL" => row
            .try_get::<sqlx::types::BigDecimal, _>(idx)
            .map(|d| CellValue::Decimal(d.to_string()))
            .unwrap_or(CellValue::Null),
        "DATE" => row
            .try_get::<chrono::NaiveDate, _>(idx)
            .map(|d| CellValue::Date(d.to_string()))
            .unwrap_or(CellValue::Null),
        "DATETIME" => row
            .try_get::<chrono::NaiveDateTime, _>(idx)
            .map(|d| CellValue::Timestamp(d.to_string()))
            .unwrap_or(CellValue::Null),
        "TIMESTAMP" => row
            .try_get::<chrono::DateTime<chrono::Utc>, _>(idx)
            .map(|d| CellValue::Timestamp(d.to_rfc3339()))
            .unwrap_or(CellValue::Null),
        "JSON" => row
            .try_get::<serde_json::Value, _>(idx)
            .map(|v| CellValue::Json(v.to_string()))
            .unwrap_or(CellValue::Null),
        // MySQL/MariaDB reports VARCHAR/CHAR/TEXT columns with *_bin collation
        // (e.g. utf8mb3_bin, ascii_bin) as VARBINARY/BINARY/BLOB because of BINARY_FLAG.
        // Decode valid UTF-8 payloads as Text so they display and dump properly.
        "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BINARY" | "VARBINARY" => row
            .try_get::<Vec<u8>, _>(idx)
            .map(|b| match String::from_utf8(b) {
                Ok(s) => CellValue::Text(s),
                Err(e) => CellValue::Bytes(e.into_bytes().len()),
            })
            .unwrap_or(CellValue::Null),
        _ => row
            .try_get::<String, _>(idx)
            .map(CellValue::Text)
            .or_else(|_| {
                row.try_get::<Vec<u8>, _>(idx)
                    .map(|b| match String::from_utf8(b) {
                        Ok(s) => CellValue::Text(s),
                        Err(e) => CellValue::Bytes(e.into_bytes().len()),
                    })
            })
            .unwrap_or(CellValue::Null),
    }
}

fn decode_bit_bytes(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for b in bytes.iter().take(8) {
        val = (val << 8) | (*b as u64);
    }
    val
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_mysql_bit_bytes_big_endian() {
        assert_eq!(decode_bit_bytes(&[0]), 0);
        assert_eq!(decode_bit_bytes(&[1]), 1);
        assert_eq!(decode_bit_bytes(&[0x01, 0x05]), 261);
        assert_eq!(decode_bit_bytes(&[]), 0);
    }
}
