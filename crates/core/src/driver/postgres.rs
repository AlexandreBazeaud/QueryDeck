use std::collections::HashMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sqlx::postgres::{
    PgConnectOptions, PgConnection, PgPool, PgPoolOptions, PgRow, PgSslMode,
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

pub struct PostgresDriver {
    pool: PgPool,
    active_queries: RwLock<HashMap<String, i32>>,
    _tunnel: Option<SshTunnel>,
}

impl PostgresDriver {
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

        let mut opts = PgConnectOptions::new()
            .host(connect_host)
            .port(connect_port)
            .username(&config.username);

        if tunnel.is_some()
            || connect_host == "127.0.0.1"
            || connect_host.eq_ignore_ascii_case("localhost")
        {
            opts = opts.ssl_mode(PgSslMode::Disable);
        }

        if let Some(pwd) = &config.password {
            opts = opts.password(pwd);
        }
        if let Some(db) = &config.database {
            if !db.is_empty() {
                opts = opts.database(db);
            }
        }

        let test_conn = tokio::time::timeout(
            Duration::from_secs(6),
            PgConnection::connect_with(&opts),
        )
        .await
        .map_err(|_| {
            CoreError::InvalidConfig(format!(
                "Délai dépassé (6s) en essayant de joindre {connect_host}:{connect_port}"
            ))
        })??;
        let _ = test_conn.close().await;

        let pool = PgPoolOptions::new()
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
impl DatabaseDriver for PostgresDriver {
    async fn server_info(&self) -> CoreResult<ServerInfo> {
        let row = sqlx::query(
            "SELECT current_setting('server_version') AS version, current_schema() AS current_schema",
        )
        .fetch_one(&self.pool)
        .await?;

        let version: String = row.try_get("version")?;
        let current_schema: Option<String> = row.try_get("current_schema")?;

        Ok(ServerInfo {
            engine: DbEngine::Postgres,
            version,
            current_database: current_schema.or_else(|| Some("public".into())),
        })
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>> {
        // In PostgreSQL, a connection is bound to one DB, so we expose its schemas here
        let rows = sqlx::query(
            r#"
            SELECT schema_name AS name
            FROM information_schema.schemata
            WHERE schema_name NOT LIKE 'pg_toast%'
              AND schema_name NOT LIKE 'pg_temp%'
            ORDER BY CASE WHEN schema_name = 'public' THEN 0 ELSE 1 END, schema_name
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        let mut list = Vec::with_capacity(rows.len());
        for row in rows {
            list.push(DatabaseMeta {
                name: row.try_get("name")?,
            });
        }
        Ok(list)
    }

    async fn get_schema_tree(&self, schema_name: &str) -> CoreResult<SchemaTree> {
        let table_rows = sqlx::query(
            r#"
            SELECT
                t.table_name AS name,
                t.table_type AS kind,
                c.reltuples::bigint AS estimated_rows
            FROM information_schema.tables t
            LEFT JOIN pg_catalog.pg_namespace n ON n.nspname = t.table_schema
            LEFT JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid AND c.relname = t.table_name
            WHERE t.table_schema = $1
            ORDER BY t.table_name
            "#,
        )
        .bind(schema_name)
        .fetch_all(&self.pool)
        .await?;

        let col_rows = sqlx::query(
            r#"
            SELECT
                c.table_name,
                c.column_name AS name,
                c.data_type,
                c.is_nullable,
                c.column_default AS default_value,
                EXISTS (
                    SELECT 1
                    FROM information_schema.table_constraints tc
                    JOIN information_schema.key_column_usage kcu
                      ON tc.constraint_name = kcu.constraint_name
                     AND tc.table_schema = kcu.table_schema
                    WHERE tc.constraint_type = 'PRIMARY KEY'
                      AND tc.table_schema = c.table_schema
                      AND tc.table_name = c.table_name
                      AND kcu.column_name = c.column_name
                ) AS is_pk
            FROM information_schema.columns c
            WHERE c.table_schema = $1
            ORDER BY c.table_name, c.ordinal_position
            "#,
        )
        .bind(schema_name)
        .fetch_all(&self.pool)
        .await?;

        let mut tables = Vec::with_capacity(table_rows.len());
        for row in table_rows {
            let est: Option<i64> = row.try_get("estimated_rows").ok().flatten();
            tables.push(TableMeta {
                name: row.try_get("name")?,
                kind: row.try_get("kind")?,
                estimated_rows: est.and_then(|v| if v >= 0 { Some(v as u64) } else { None }),
                columns: Vec::new(),
            });
        }

        for row in col_rows {
            let table_name: String = row.try_get("table_name")?;
            let is_nullable: String = row.try_get("is_nullable")?;
            let is_pk: bool = row.try_get("is_pk").unwrap_or(false);
            let col = ColumnMeta {
                name: row.try_get("name")?,
                data_type: row.try_get("data_type")?,
                nullable: is_nullable.eq_ignore_ascii_case("YES"),
                is_primary_key: is_pk,
                default_value: row.try_get("default_value")?,
            };
            if let Some(t) = tables.iter_mut().find(|t| t.name == table_name) {
                t.columns.push(col);
            }
        }

        Ok(SchemaTree {
            database: schema_name.to_string(),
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
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *conn)
            .await?;

        self.active_queries
            .write()
            .await
            .insert(query_id.to_string(), pid);

        let upper = trimmed.to_ascii_uppercase();
        let returns_rows = upper.starts_with("SELECT")
            || upper.starts_with("SHOW")
            || upper.starts_with("EXPLAIN")
            || upper.starts_with("WITH")
            || upper.starts_with("TABLE")
            || upper.starts_with("VALUES")
            || upper.contains(" RETURNING ");

        let outcome = if !returns_rows {
            match sqlx::query(trimmed).execute(&mut *conn).await {
                Ok(done) => Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    rows_affected: done.rows_affected(),
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    truncated: false,
                }),
                Err(e) => Err(map_pg_error(e)),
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
                            cells.push(extract_pg_cell(&row, idx, col.type_info().name()));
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
                Err(e) => Err(map_pg_error(e)),
            }
        };

        self.active_queries.write().await.remove(query_id);
        outcome
    }

    async fn cancel_query(&self, query_id: &str) -> CoreResult<bool> {
        let pid = self.active_queries.read().await.get(query_id).copied();
        if let Some(pid) = pid {
            let _ = sqlx::query("SELECT pg_cancel_backend($1)")
                .bind(pid)
                .execute(&self.pool)
                .await;
            return Ok(true);
        }
        Ok(false)
    }

    async fn fetch_table_page(
        &self,
        schema_name: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: Option<(String, bool)>,
    ) -> CoreResult<TablePageResult> {
        let pk_rows = sqlx::query(
            r#"
            SELECT kcu.column_name AS name
            FROM information_schema.table_constraints tc
            JOIN information_schema.key_column_usage kcu
              ON tc.constraint_name = kcu.constraint_name
             AND tc.table_schema = kcu.table_schema
            WHERE tc.constraint_type = 'PRIMARY KEY'
              AND tc.table_schema = $1
              AND tc.table_name = $2
            ORDER BY kcu.ordinal_position
            "#,
        )
        .bind(schema_name)
        .bind(table)
        .fetch_all(&self.pool)
        .await?;

        let mut primary_keys = Vec::with_capacity(pk_rows.len());
        for row in pk_rows {
            primary_keys.push(row.try_get("name")?);
        }

        let sc_q = quote_pg(schema_name);
        let tbl_q = quote_pg(table);

        let total_rows: Option<u64> = sqlx::query_scalar::<_, i64>(&format!(
            "SELECT COUNT(*) FROM {sc_q}.{tbl_q}"
        ))
        .fetch_one(&self.pool)
        .await
        .ok()
        .map(|v| v.max(0) as u64);

        let order_clause = match order_by {
            Some((col, asc)) => format!(
                " ORDER BY {} {}",
                quote_pg(&col),
                if asc { "ASC" } else { "DESC" }
            ),
            None => String::new(),
        };

        let sql = format!(
            "SELECT * FROM {sc_q}.{tbl_q}{order_clause} LIMIT {limit} OFFSET {offset}"
        );

        let result = self.execute_query("pg-table-page", &sql, limit).await?;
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

        let sc_q = quote_pg(&req.database);
        let tbl_q = quote_pg(&req.table);
        let col_q = quote_pg(&req.column);

        let mut param_idx = 1usize;
        let set_clause = if req.new_value.is_some() {
            let s = format!("{col_q} = ${param_idx}");
            param_idx += 1;
            s
        } else {
            format!("{col_q} = NULL")
        };

        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_pg(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = ${param_idx}"));
                param_idx += 1;
            }
        }

        let sql = format!(
            "UPDATE {sc_q}.{tbl_q} SET {set_clause} WHERE {}",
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
                        "Clé primaire binaire non supportée pour l'édition inline.".into(),
                    ));
                }
            }
        }

        let done = q.execute(&self.pool).await?;
        Ok(done.rows_affected())
    }

    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64> {
        let sc_q = quote_pg(&req.database);
        let tbl_q = quote_pg(&req.table);

        if req.values.is_empty() {
            let sql = format!("INSERT INTO {sc_q}.{tbl_q} DEFAULT VALUES");
            let done = sqlx::query(&sql).execute(&self.pool).await?;
            return Ok(done.rows_affected());
        }

        let cols: Vec<String> = req.values.iter().map(|(c, _)| quote_pg(c)).collect();
        let mut idx = 1usize;
        let mut placeholders = Vec::with_capacity(req.values.len());
        for (_, v) in &req.values {
            if v.is_some() {
                placeholders.push(format!("${idx}"));
                idx += 1;
            } else {
                placeholders.push("NULL".into());
            }
        }

        let sql = format!(
            "INSERT INTO {sc_q}.{tbl_q} ({}) VALUES ({})",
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

        let sc_q = quote_pg(&req.database);
        let tbl_q = quote_pg(&req.table);
        let mut p_idx = 1usize;
        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_pg(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = ${p_idx}"));
                p_idx += 1;
            }
        }

        let sql = format!(
            "DELETE FROM {sc_q}.{tbl_q} WHERE {}",
            where_parts.join(" AND ")
        );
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

    async fn close(&self) {
        self.pool.close().await;
    }
}

fn quote_pg(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn map_pg_error(err: sqlx::Error) -> CoreError {
    if let sqlx::Error::Database(ref db_err) = err {
        if db_err.code().as_deref() == Some("57014") {
            return CoreError::Cancelled;
        }
    }
    CoreError::Database(err)
}

fn extract_pg_cell(row: &PgRow, idx: usize, type_name: &str) -> CellValue {
    if let Ok(raw) = row.try_get_raw(idx) {
        if raw.is_null() {
            return CellValue::Null;
        }
    }

    match type_name {
        "BOOL" => row
            .try_get::<bool, _>(idx)
            .map(CellValue::Bool)
            .unwrap_or(CellValue::Null),
        "INT2" => row
            .try_get::<i16, _>(idx)
            .map(|v| CellValue::Int(v as i64))
            .unwrap_or(CellValue::Null),
        "INT4" => row
            .try_get::<i32, _>(idx)
            .map(|v| CellValue::Int(v as i64))
            .unwrap_or(CellValue::Null),
        "INT8" => row
            .try_get::<i64, _>(idx)
            .map(CellValue::Int)
            .unwrap_or(CellValue::Null),
        "FLOAT4" => row
            .try_get::<f32, _>(idx)
            .map(|v| CellValue::Float(v as f64))
            .unwrap_or(CellValue::Null),
        "FLOAT8" => row
            .try_get::<f64, _>(idx)
            .map(CellValue::Float)
            .unwrap_or(CellValue::Null),
        "NUMERIC" => row
            .try_get::<sqlx::types::BigDecimal, _>(idx)
            .map(|d| CellValue::Decimal(d.to_string()))
            .unwrap_or(CellValue::Null),
        "DATE" => row
            .try_get::<chrono::NaiveDate, _>(idx)
            .map(|d| CellValue::Date(d.to_string()))
            .unwrap_or(CellValue::Null),
        "TIMESTAMP" => row
            .try_get::<chrono::NaiveDateTime, _>(idx)
            .map(|d| CellValue::Timestamp(d.to_string()))
            .unwrap_or(CellValue::Null),
        "TIMESTAMPTZ" => row
            .try_get::<chrono::DateTime<chrono::Utc>, _>(idx)
            .map(|d| CellValue::Timestamp(d.to_rfc3339()))
            .unwrap_or(CellValue::Null),
        "UUID" => row
            .try_get::<uuid::Uuid, _>(idx)
            .map(|u| CellValue::Text(u.to_string()))
            .unwrap_or(CellValue::Null),
        "JSON" | "JSONB" => row
            .try_get::<serde_json::Value, _>(idx)
            .map(|v| CellValue::Json(v.to_string()))
            .unwrap_or(CellValue::Null),
        "BYTEA" => row
            .try_get::<Vec<u8>, _>(idx)
            .map(|b| CellValue::Bytes(b.len()))
            .unwrap_or(CellValue::Null),
        _ => row
            .try_get::<String, _>(idx)
            .map(CellValue::Text)
            .unwrap_or(CellValue::Null),
    }
}
