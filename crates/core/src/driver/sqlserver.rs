use std::time::{Duration, Instant};

use async_trait::async_trait;
use tiberius::{AuthMethod, Client, ColumnData, Config, Query, Row};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::driver::DatabaseDriver;
use crate::error::{CoreError, CoreResult};
use crate::model::{
    CellUpdateRequest, CellValue, ColumnMeta, ConnectionConfig, DatabaseMeta, DbEngine,
    QueryResult, ResultColumn, RowDeleteRequest, RowInsertRequest, SchemaTree, ServerInfo,
    TableMeta, TablePageResult,
};
use crate::tunnel::SshTunnel;

pub struct SqlServerDriver {
    client: Mutex<Client<Compat<TcpStream>>>,
    _tunnel: Option<SshTunnel>,
}

impl SqlServerDriver {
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

        let mut tib = Config::new();
        tib.host(connect_host);
        tib.port(connect_port);
        tib.authentication(AuthMethod::sql_server(
            &config.username,
            config.password.as_deref().unwrap_or(""),
        ));
        tib.trust_cert();

        if let Some(db) = &config.database {
            if !db.trim().is_empty() {
                tib.database(db.trim());
            }
        }

        let addr = tib.get_addr();
        let tcp = tokio::time::timeout(Duration::from_secs(6), TcpStream::connect(addr))
            .await
            .map_err(|_| {
                CoreError::SqlServer(format!(
                    "Délai dépassé (6s) en essayant de joindre {connect_host}:{connect_port}"
                ))
            })?
            .map_err(|e| CoreError::SqlServer(e.to_string()))?;
        tcp.set_nodelay(true)
            .map_err(|e| CoreError::SqlServer(e.to_string()))?;

        let client = Client::connect(tib, tcp.compat_write())
            .await
            .map_err(|e| CoreError::SqlServer(e.to_string()))?;

        Ok(Self {
            client: Mutex::new(client),
            _tunnel: tunnel,
        })
    }
}

#[async_trait]
impl DatabaseDriver for SqlServerDriver {
    async fn server_info(&self) -> CoreResult<ServerInfo> {
        let mut client = self.client.lock().await;
        let row = client
            .simple_query(
                "SELECT CAST(SERVERPROPERTY('ProductVersion') AS NVARCHAR(128)) AS ver, DB_NAME() AS cur_db",
            )
            .await
            .map_err(map_tib)?
            .into_row()
            .await
            .map_err(map_tib)?
            .ok_or_else(|| CoreError::SqlServer("Impossible de lire la version SQL Server".into()))?;

        let version = row
            .get::<&str, _>(0)
            .unwrap_or("SQL Server")
            .to_string();
        let current_database = row.get::<&str, _>(1).map(|s| s.to_string());

        Ok(ServerInfo {
            engine: DbEngine::SqlServer,
            version,
            current_database,
        })
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>> {
        let mut client = self.client.lock().await;
        let rows = client
            .simple_query("SELECT name FROM sys.databases WHERE state = 0 ORDER BY name")
            .await
            .map_err(map_tib)?
            .into_first_result()
            .await
            .map_err(map_tib)?;

        let mut list = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(name) = row.get::<&str, _>(0) {
                list.push(DatabaseMeta {
                    name: name.to_string(),
                });
            }
        }
        Ok(list)
    }

    async fn get_schema_tree(&self, database: &str) -> CoreResult<SchemaTree> {
        let mut client = self.client.lock().await;
        let db_q = quote_mssql(database);

        let tbl_sql = format!(
            r#"
            SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE
            FROM {db_q}.INFORMATION_SCHEMA.TABLES
            ORDER BY TABLE_SCHEMA, TABLE_NAME
            "#
        );
        let table_rows = client
            .simple_query(&tbl_sql)
            .await
            .map_err(map_tib)?
            .into_first_result()
            .await
            .map_err(map_tib)?;

        let col_sql = format!(
            r#"
            SELECT
                c.TABLE_SCHEMA,
                c.TABLE_NAME,
                c.COLUMN_NAME,
                c.DATA_TYPE,
                c.IS_NULLABLE,
                c.COLUMN_DEFAULT,
                CASE WHEN EXISTS (
                    SELECT 1
                    FROM {db_q}.INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
                    JOIN {db_q}.INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
                      ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
                     AND tc.TABLE_SCHEMA = kcu.TABLE_SCHEMA
                    WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY'
                      AND tc.TABLE_SCHEMA = c.TABLE_SCHEMA
                      AND tc.TABLE_NAME = c.TABLE_NAME
                      AND kcu.COLUMN_NAME = c.COLUMN_NAME
                ) THEN 1 ELSE 0 END AS IS_PK
            FROM {db_q}.INFORMATION_SCHEMA.COLUMNS c
            ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION
            "#
        );
        let col_rows = client
            .simple_query(&col_sql)
            .await
            .map_err(map_tib)?
            .into_first_result()
            .await
            .map_err(map_tib)?;

        let mut tables = Vec::with_capacity(table_rows.len());
        for row in table_rows {
            let schema = row.get::<&str, _>(0).unwrap_or("dbo");
            let name = row.get::<&str, _>(1).unwrap_or("");
            let kind = row.get::<&str, _>(2).unwrap_or("BASE TABLE");
            let full_name = if schema.eq_ignore_ascii_case("dbo") {
                name.to_string()
            } else {
                format!("{schema}.{name}")
            };
            tables.push(TableMeta {
                name: full_name,
                kind: kind.to_string(),
                estimated_rows: None,
                columns: Vec::new(),
            });
        }

        for row in col_rows {
            let schema = row.get::<&str, _>(0).unwrap_or("dbo");
            let tbl = row.get::<&str, _>(1).unwrap_or("");
            let full_name = if schema.eq_ignore_ascii_case("dbo") {
                tbl.to_string()
            } else {
                format!("{schema}.{tbl}")
            };
            let is_nullable = row.get::<&str, _>(4).unwrap_or("YES");
            let is_pk = row.get::<i32, _>(6).unwrap_or(0) == 1;
            let col = ColumnMeta {
                name: row.get::<&str, _>(2).unwrap_or("").to_string(),
                data_type: row.get::<&str, _>(3).unwrap_or("").to_string(),
                nullable: is_nullable.eq_ignore_ascii_case("YES"),
                is_primary_key: is_pk,
                default_value: row.get::<&str, _>(5).map(|s| s.to_string()),
            };
            if let Some(t) = tables.iter_mut().find(|t| t.name == full_name) {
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
        _query_id: &str,
        sql: &str,
        max_rows: usize,
    ) -> CoreResult<QueryResult> {
        let start = Instant::now();
        let trimmed = sql.trim();
        let mut client = self.client.lock().await;

        let upper = trimmed.to_ascii_uppercase();
        let returns_rows = upper.starts_with("SELECT")
            || upper.starts_with("WITH")
            || upper.starts_with("EXEC")
            || upper.starts_with("SP_")
            || upper.contains(" OUTPUT ");

        if !returns_rows {
            let done = client
                .execute(trimmed, &[])
                .await
                .map_err(map_tib)?;
            let affected: u64 = done.rows_affected().iter().sum();
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                rows_affected: affected,
                elapsed_ms: start.elapsed().as_millis() as u64,
                truncated: false,
            });
        }

        let fetched = client
            .simple_query(trimmed)
            .await
            .map_err(map_tib)?
            .into_first_result()
            .await
            .map_err(map_tib)?;
        let elapsed_ms = start.elapsed().as_millis() as u64;

        let columns: Vec<ResultColumn> = fetched
            .first()
            .map(|r| {
                r.columns()
                    .iter()
                    .map(|c| ResultColumn {
                        name: c.name().to_string(),
                        type_name: format!("{:?}", c.column_type()),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let truncated = fetched.len() > max_rows;
        let limit = fetched.len().min(max_rows);
        let mut rows = Vec::with_capacity(limit);

        for row in fetched.into_iter().take(limit) {
            rows.push(extract_mssql_row(row));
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
        database: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: Option<(String, bool)>,
    ) -> CoreResult<TablePageResult> {
        let (schema, tbl) = split_schema_table(table);
        let db_q = quote_mssql(database);
        let sc_q = quote_mssql(schema);
        let tbl_q = quote_mssql(tbl);

        let primary_keys = {
            let mut client = self.client.lock().await;
            let pk_sql = format!(
                r#"
                SELECT kcu.COLUMN_NAME
                FROM {db_q}.INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
                JOIN {db_q}.INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
                  ON tc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
                 AND tc.TABLE_SCHEMA = kcu.TABLE_SCHEMA
                WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY'
                  AND tc.TABLE_SCHEMA = @P1
                  AND tc.TABLE_NAME = @P2
                ORDER BY kcu.ORDINAL_POSITION
                "#
            );
            let mut q = Query::new(pk_sql);
            q.bind(schema);
            q.bind(tbl);
            let rows = q
                .query(&mut *client)
                .await
                .map_err(map_tib)?
                .into_first_result()
                .await
                .map_err(map_tib)?;
            rows.into_iter()
                .filter_map(|r| r.get::<&str, _>(0).map(|s| s.to_string()))
                .collect::<Vec<_>>()
        };

        let total_rows = {
            let mut client = self.client.lock().await;
            let cnt_sql = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {db_q}.{sc_q}.{tbl_q}");
            client
                .simple_query(&cnt_sql)
                .await
                .ok()
                .and_then(|_| None::<u64>)
                .or_else(|| None)
        };
        let total_rows = match total_rows {
            Some(v) => Some(v),
            None => {
                let mut client = self.client.lock().await;
                let cnt_sql = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {db_q}.{sc_q}.{tbl_q}");
                if let Ok(stream) = client.simple_query(&cnt_sql).await {
                    stream
                        .into_row()
                        .await
                        .ok()
                        .flatten()
                        .and_then(|r| r.get::<i64, _>(0))
                        .map(|v| v.max(0) as u64)
                } else {
                    None
                }
            }
        };

        let order_clause = match order_by {
            Some((col, asc)) => format!(
                "ORDER BY {} {}",
                quote_mssql(&col),
                if asc { "ASC" } else { "DESC" }
            ),
            None => "ORDER BY (SELECT NULL)".to_string(),
        };

        let sql = format!(
            "SELECT * FROM {db_q}.{sc_q}.{tbl_q} {order_clause} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY"
        );
        let result = self.execute_query("mssql-table-page", &sql, limit).await?;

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

        let (schema, tbl) = split_schema_table(&req.table);
        let db_q = quote_mssql(&req.database);
        let sc_q = quote_mssql(schema);
        let tbl_q = quote_mssql(tbl);
        let col_q = quote_mssql(&req.column);

        let mut p_idx = 1usize;
        let set_clause = if req.new_value.is_some() {
            let s = format!("{col_q} = @P{p_idx}");
            p_idx += 1;
            s
        } else {
            format!("{col_q} = NULL")
        };

        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_mssql(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = @P{p_idx}"));
                p_idx += 1;
            }
        }

        let sql = format!(
            "UPDATE TOP (1) {db_q}.{sc_q}.{tbl_q} SET {set_clause} WHERE {}",
            where_parts.join(" AND ")
        );

        let mut q = Query::new(sql);
        if let Some(val) = &req.new_value {
            q.bind(val.as_str());
        }
        for (_, pk_val) in &req.primary_keys {
            match pk_val {
                CellValue::Null => {}
                CellValue::Bool(b) => q.bind(*b),
                CellValue::Int(i) => q.bind(*i),
                CellValue::UInt(u) => q.bind(*u as i64),
                CellValue::Float(f) => q.bind(*f),
                CellValue::Decimal(s)
                | CellValue::Text(s)
                | CellValue::Json(s)
                | CellValue::Date(s)
                | CellValue::Timestamp(s) => q.bind(s.as_str()),
                CellValue::Bytes(_) => {
                    return Err(CoreError::InvalidConfig(
                        "Clé primaire binaire non supportée.".into(),
                    ));
                }
            }
        }

        let mut client = self.client.lock().await;
        let done = q.execute(&mut *client).await.map_err(map_tib)?;
        Ok(done.rows_affected().iter().sum())
    }

    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64> {
        let (schema, tbl) = split_schema_table(&req.table);
        let db_q = quote_mssql(&req.database);
        let sc_q = quote_mssql(schema);
        let tbl_q = quote_mssql(tbl);

        if req.values.is_empty() {
            let sql = format!("INSERT INTO {db_q}.{sc_q}.{tbl_q} DEFAULT VALUES");
            let mut client = self.client.lock().await;
            let done = client.execute(sql, &[]).await.map_err(map_tib)?;
            return Ok(done.rows_affected().iter().sum());
        }

        let cols: Vec<String> = req.values.iter().map(|(c, _)| quote_mssql(c)).collect();
        let mut p_idx = 1usize;
        let mut placeholders = Vec::with_capacity(req.values.len());
        for (_, v) in &req.values {
            if v.is_some() {
                placeholders.push(format!("@P{p_idx}"));
                p_idx += 1;
            } else {
                placeholders.push("NULL".into());
            }
        }

        let sql = format!(
            "INSERT INTO {db_q}.{sc_q}.{tbl_q} ({}) VALUES ({})",
            cols.join(", "),
            placeholders.join(", ")
        );
        let mut q = Query::new(sql);
        for (_, val) in &req.values {
            if let Some(s) = val {
                q.bind(s.as_str());
            }
        }
        let mut client = self.client.lock().await;
        let done = q.execute(&mut *client).await.map_err(map_tib)?;
        Ok(done.rows_affected().iter().sum())
    }

    async fn delete_row(&self, req: &RowDeleteRequest) -> CoreResult<u64> {
        if req.primary_keys.is_empty() {
            return Err(CoreError::InvalidConfig(
                "Suppression impossible : cette table n'a pas de clé primaire.".into(),
            ));
        }

        let (schema, tbl) = split_schema_table(&req.table);
        let db_q = quote_mssql(&req.database);
        let sc_q = quote_mssql(schema);
        let tbl_q = quote_mssql(tbl);

        let mut p_idx = 1usize;
        let mut where_parts = Vec::with_capacity(req.primary_keys.len());
        for (pk_col, pk_val) in &req.primary_keys {
            let pk_q = quote_mssql(pk_col);
            if matches!(pk_val, CellValue::Null) {
                where_parts.push(format!("{pk_q} IS NULL"));
            } else {
                where_parts.push(format!("{pk_q} = @P{p_idx}"));
                p_idx += 1;
            }
        }

        let sql = format!(
            "DELETE TOP (1) FROM {db_q}.{sc_q}.{tbl_q} WHERE {}",
            where_parts.join(" AND ")
        );
        let mut q = Query::new(sql);
        for (_, pk_val) in &req.primary_keys {
            match pk_val {
                CellValue::Null => {}
                CellValue::Bool(b) => q.bind(*b),
                CellValue::Int(i) => q.bind(*i),
                CellValue::UInt(u) => q.bind(*u as i64),
                CellValue::Float(f) => q.bind(*f),
                CellValue::Decimal(s)
                | CellValue::Text(s)
                | CellValue::Json(s)
                | CellValue::Date(s)
                | CellValue::Timestamp(s) => q.bind(s.as_str()),
                CellValue::Bytes(_) => {
                    return Err(CoreError::InvalidConfig(
                        "Clé primaire binaire non supportée.".into(),
                    ));
                }
            }
        }
        let mut client = self.client.lock().await;
        let done = q.execute(&mut *client).await.map_err(map_tib)?;
        Ok(done.rows_affected().iter().sum())
    }

    async fn close(&self) {
        // Dropped with Arc<SqlServerDriver>
    }
}

fn split_schema_table(table: &str) -> (&str, &str) {
    match table.split_once('.') {
        Some((s, t)) => (s, t),
        None => ("dbo", table),
    }
}

fn quote_mssql(ident: &str) -> String {
    format!("[{}]", ident.replace(']', "]]"))
}

fn map_tib(e: tiberius::error::Error) -> CoreError {
    CoreError::SqlServer(e.to_string())
}

fn extract_mssql_row(row: Row) -> Vec<CellValue> {
    row.into_iter()
        .map(|col_data| match col_data {
            ColumnData::U8(Some(v)) => CellValue::Int(v as i64),
            ColumnData::I16(Some(v)) => CellValue::Int(v as i64),
            ColumnData::I32(Some(v)) => CellValue::Int(v as i64),
            ColumnData::I64(Some(v)) => CellValue::Int(v),
            ColumnData::F32(Some(v)) => CellValue::Float(v as f64),
            ColumnData::F64(Some(v)) => CellValue::Float(v),
            ColumnData::Bit(Some(v)) => CellValue::Bool(v),
            ColumnData::String(Some(s)) => CellValue::Text(s.into_owned()),
            ColumnData::Guid(Some(g)) => CellValue::Text(g.to_string()),
            ColumnData::Numeric(Some(n)) => CellValue::Decimal(n.to_string()),
            ColumnData::Binary(Some(b)) => CellValue::Bytes(b.len()),
            ColumnData::Xml(Some(x)) => CellValue::Text(x.into_owned().into_string()),
            ColumnData::Date(Some(d)) => {
                let naive = chrono::NaiveDate::from_ymd_opt(1, 1, 1)
                    .and_then(|base| base.checked_add_days(chrono::Days::new(d.days() as u64)));
                match naive {
                    Some(dt) => CellValue::Date(dt.to_string()),
                    None => CellValue::Text(format!("{d:?}")),
                }
            }
            ColumnData::DateTime(Some(dt)) => CellValue::Timestamp(format!("{dt:?}")),
            ColumnData::DateTime2(Some(dt)) => CellValue::Timestamp(format!("{dt:?}")),
            ColumnData::DateTimeOffset(Some(dt)) => CellValue::Timestamp(format!("{dt:?}")),
            ColumnData::SmallDateTime(Some(dt)) => CellValue::Timestamp(format!("{dt:?}")),
            ColumnData::Time(Some(t)) => CellValue::Text(format!("{t:?}")),
            _ => CellValue::Null,
        })
        .collect()
}
