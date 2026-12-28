use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use oracle::sql_type::OracleType;
use oracle::Connection;

use crate::driver::DatabaseDriver;
use crate::error::{CoreError, CoreResult};
use crate::model::{
    CellUpdateRequest, CellValue, ColumnMeta, ConnectionConfig, DatabaseMeta, DbEngine,
    QueryResult, ResultColumn, RowDeleteRequest, RowInsertRequest, SchemaTree, ServerInfo,
    TableMeta, TablePageResult,
};
use crate::tunnel::SshTunnel;

pub struct OracleDriver {
    conn: Arc<Mutex<Connection>>,
    _tunnel: Option<SshTunnel>,
}

impl OracleDriver {
    pub async fn connect(config: &ConnectionConfig) -> CoreResult<Self> {
        let tunnel = match &config.ssh_tunnel {
            Some(ssh) if ssh.enabled => {
                Some(SshTunnel::open(ssh, &config.host, config.port).await?)
            }
            _ => None,
        };

        let connect_str = build_connect_string(config, tunnel.as_ref());
        let username = config.username.clone();
        let password = config.password.clone().unwrap_or_default();

        let conn = tokio::task::spawn_blocking(move || {
            Connection::connect(&username, &password, &connect_str)
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
        .map_err(|e| CoreError::Oracle(e.to_string()))?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            _tunnel: tunnel,
        })
    }
}

fn build_connect_string(config: &ConnectionConfig, tunnel: Option<&SshTunnel>) -> String {
    let service = config.database.as_deref().unwrap_or("").trim();
    if let Some(t) = tunnel {
        let port = t.local_port();
        if service.is_empty() {
            return format!("//127.0.0.1:{port}");
        }
        return format!("//127.0.0.1:{port}/{service}");
    }

    let host = config.host.trim();
    if host.is_empty() {
        // Direct TNS alias or full descriptor entered in Database / Service Name
        return service.to_string();
    }
    if service.is_empty() || host.contains('/') || host.starts_with('(') {
        // User entered a TNS alias, EZCONNECT string, or TNS descriptor directly in Host
        return host.to_string();
    }
    let port = if config.port == 0 { 1521 } else { config.port };
    format!("//{host}:{port}/{service}")
}

#[async_trait]
impl DatabaseDriver for OracleDriver {
    async fn server_info(&self) -> CoreResult<ServerInfo> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;
            let version = guard
                .server_version()
                .map(|(v, _)| v.to_string())
                .unwrap_or_else(|_| "Oracle".into());
            let current_user: Option<String> = guard
                .query_row_as::<String>("SELECT USER FROM DUAL", &[])
                .ok();
            Ok(ServerInfo {
                engine: DbEngine::Oracle,
                version,
                current_database: current_user,
            })
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;
            let sql = r#"
                SELECT owner FROM (
                    SELECT USER AS owner FROM DUAL
                    UNION
                    SELECT DISTINCT owner FROM all_tables
                )
                ORDER BY CASE WHEN owner = USER THEN 0 ELSE 1 END, owner
            "#;
            let rows = guard
                .query(sql, &[])
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            let mut list = Vec::new();
            for row_res in rows {
                let row = row_res.map_err(|e| CoreError::Oracle(e.to_string()))?;
                let name: String = row.get(0).map_err(|e| CoreError::Oracle(e.to_string()))?;
                list.push(DatabaseMeta { name });
            }
            Ok(list)
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn get_schema_tree(&self, schema_name: &str) -> CoreResult<SchemaTree> {
        let conn = self.conn.clone();
        let owner = schema_name.to_string();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;

            let tbl_sql = r#"
                SELECT table_name, 'TABLE' AS kind, num_rows
                FROM all_tables
                WHERE owner = :1
                UNION ALL
                SELECT view_name AS table_name, 'VIEW' AS kind, NULL AS num_rows
                FROM all_views
                WHERE owner = :1
                ORDER BY 1
            "#;
            let tbl_rows = guard
                .query(tbl_sql, &[&owner])
                .map_err(|e| CoreError::Oracle(e.to_string()))?;

            let mut tables = Vec::new();
            for r in tbl_rows {
                let row = r.map_err(|e| CoreError::Oracle(e.to_string()))?;
                let name: String = row.get(0).map_err(|e| CoreError::Oracle(e.to_string()))?;
                let kind: String = row.get(1).unwrap_or_else(|_| "TABLE".into());
                let est: Option<i64> = row.get(2).ok().flatten();
                tables.push(TableMeta {
                    name,
                    kind,
                    estimated_rows: est.and_then(|v| if v >= 0 { Some(v as u64) } else { None }),
                    columns: Vec::new(),
                });
            }

            let pk_sql = r#"
                SELECT cc.table_name, cc.column_name
                FROM all_constraints c
                JOIN all_cons_columns cc
                  ON c.owner = cc.owner
                 AND c.constraint_name = cc.constraint_name
                WHERE c.owner = :1
                  AND c.constraint_type = 'P'
            "#;
            let mut pk_set = std::collections::HashSet::new();
            if let Ok(pk_rows) = guard.query(pk_sql, &[&owner]) {
                for r in pk_rows.flatten() {
                    if let (Ok(t), Ok(c)) = (r.get::<_, String>(0), r.get::<_, String>(1)) {
                        pk_set.insert((t, c));
                    }
                }
            }

            let col_sql = r#"
                SELECT table_name, column_name, data_type, nullable
                FROM all_tab_columns
                WHERE owner = :1
                ORDER BY table_name, column_id
            "#;
            let col_rows = guard
                .query(col_sql, &[&owner])
                .map_err(|e| CoreError::Oracle(e.to_string()))?;

            for r in col_rows {
                let row = r.map_err(|e| CoreError::Oracle(e.to_string()))?;
                let tbl_name: String = row.get(0).map_err(|e| CoreError::Oracle(e.to_string()))?;
                let col_name: String = row.get(1).map_err(|e| CoreError::Oracle(e.to_string()))?;
                let data_type: String = row.get(2).unwrap_or_default();
                let nullable: String = row.get(3).unwrap_or_else(|_| "Y".into());
                let is_pk = pk_set.contains(&(tbl_name.clone(), col_name.clone()));

                if let Some(t) = tables.iter_mut().find(|t| t.name == tbl_name) {
                    t.columns.push(ColumnMeta {
                        name: col_name,
                        data_type,
                        nullable: nullable.eq_ignore_ascii_case("Y"),
                        is_primary_key: is_pk,
                        default_value: None,
                    });
                }
            }

            Ok(SchemaTree {
                database: owner,
                tables,
            })
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn execute_query(
        &self,
        _query_id: &str,
        sql: &str,
        max_rows: usize,
    ) -> CoreResult<QueryResult> {
        let conn = self.conn.clone();
        // Oracle rejects a trailing semicolon on single SQL statements (except PL/SQL blocks)
        let cleaned = strip_trailing_semicolon(sql).to_string();

        tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;

            let upper = cleaned.trim_start().to_ascii_uppercase();
            let returns_rows = upper.starts_with("SELECT") || upper.starts_with("WITH");

            if !returns_rows {
                let stmt = guard
                    .execute(&cleaned, &[])
                    .map_err(|e| CoreError::Oracle(e.to_string()))?;
                let affected = stmt.row_count().unwrap_or(0);
                let _ = guard.commit();
                return Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    rows_affected: affected,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    truncated: false,
                });
            }

            let rows_iter = guard
                .query(&cleaned, &[])
                .map_err(|e| CoreError::Oracle(e.to_string()))?;

            let columns: Vec<ResultColumn> = rows_iter
                .column_info()
                .iter()
                .map(|c| ResultColumn {
                    name: c.name().to_string(),
                    type_name: c.oracle_type().to_string(),
                })
                .collect();

            let mut rows = Vec::new();
            let mut truncated = false;

            for row_res in rows_iter {
                if rows.len() >= max_rows {
                    truncated = true;
                    break;
                }
                let row = row_res.map_err(|e| CoreError::Oracle(e.to_string()))?;
                let mut cells = Vec::with_capacity(columns.len());
                for (idx, col_info) in row.sql_values().iter().enumerate() {
                    let otype = row
                        .column_info()
                        .get(idx)
                        .map(|c| c.oracle_type());
                    cells.push(extract_oracle_cell(col_info, otype));
                }
                rows.push(cells);
            }

            Ok(QueryResult {
                columns,
                rows,
                rows_affected: 0,
                elapsed_ms: start.elapsed().as_millis() as u64,
                truncated,
            })
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn cancel_query(&self, _query_id: &str) -> CoreResult<bool> {
        let conn = self.conn.clone();
        // `break_execution` is designed to be called while another thread is executing
        if let Ok(guard) = conn.try_lock() {
            let _ = guard.break_execution();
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
        let conn = self.conn.clone();
        let owner = schema_name.to_string();
        let tbl = table.to_string();

        let (primary_keys, total_rows) = tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;

            let pk_sql = r#"
                SELECT cc.column_name
                FROM all_constraints c
                JOIN all_cons_columns cc
                  ON c.owner = cc.owner
                 AND c.constraint_name = cc.constraint_name
                WHERE c.owner = :1
                  AND c.table_name = :2
                  AND c.constraint_type = 'P'
                ORDER BY cc.position
            "#;
            let mut pks = Vec::new();
            if let Ok(rows) = guard.query(pk_sql, &[&owner, &tbl]) {
                for r in rows.flatten() {
                    if let Ok(col) = r.get::<_, String>(0) {
                        pks.push(col);
                    }
                }
            }

            let cnt_sql = format!(
                "SELECT COUNT(*) FROM {}.{}",
                quote_oracle(&owner),
                quote_oracle(&tbl)
            );
            let total: Option<u64> = guard
                .query_row_as::<i64>(&cnt_sql, &[])
                .ok()
                .map(|v| v.max(0) as u64);

            Ok::<_, CoreError>((pks, total))
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))??;

        let order_clause = match order_by {
            Some((col, asc)) => format!(
                " ORDER BY {} {}",
                quote_oracle(&col),
                if asc { "ASC" } else { "DESC" }
            ),
            None => String::new(),
        };

        let sql = format!(
            "SELECT * FROM {}.{}{} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
            quote_oracle(schema_name),
            quote_oracle(table),
            order_clause,
            offset,
            limit
        );
        let result = self.execute_query("oracle-table-page", &sql, limit).await?;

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

        let conn = self.conn.clone();
        let req = req.clone();

        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;

            let sc_q = quote_oracle(&req.database);
            let tbl_q = quote_oracle(&req.table);
            let col_q = quote_oracle(&req.column);

            let mut bind_vals: Vec<String> = Vec::new();
            let mut p_idx = 1usize;

            let set_clause = if let Some(val) = &req.new_value {
                bind_vals.push(val.clone());
                let s = format!("{col_q} = :{p_idx}");
                p_idx += 1;
                s
            } else {
                format!("{col_q} = NULL")
            };

            let mut where_parts = Vec::with_capacity(req.primary_keys.len());
            for (pk_col, pk_val) in &req.primary_keys {
                let pk_q = quote_oracle(pk_col);
                match pk_val {
                    CellValue::Null => where_parts.push(format!("{pk_q} IS NULL")),
                    CellValue::Bool(b) => {
                        bind_vals.push(if *b { "1" } else { "0" }.into());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Int(i) => {
                        bind_vals.push(i.to_string());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::UInt(u) => {
                        bind_vals.push(u.to_string());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Float(f) => {
                        bind_vals.push(f.to_string());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Decimal(s)
                    | CellValue::Text(s)
                    | CellValue::Json(s)
                    | CellValue::Date(s)
                    | CellValue::Timestamp(s) => {
                        bind_vals.push(s.clone());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Bytes(_) => {
                        return Err(CoreError::InvalidConfig(
                            "Clé primaire binaire non supportée.".into(),
                        ));
                    }
                }
            }

            let sql = format!(
                "UPDATE {sc_q}.{tbl_q} SET {set_clause} WHERE {} AND ROWNUM = 1",
                where_parts.join(" AND ")
            );
            let params: Vec<&dyn oracle::sql_type::ToSql> = bind_vals
                .iter()
                .map(|s| s as &dyn oracle::sql_type::ToSql)
                .collect();

            let stmt = guard
                .execute(&sql, &params)
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            let affected = stmt.row_count().unwrap_or(0);
            guard
                .commit()
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            Ok(affected)
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64> {
        if req.values.is_empty() {
            return Err(CoreError::InvalidConfig(
                "Saisis au moins une colonne pour insérer une ligne dans Oracle.".into(),
            ));
        }

        let conn = self.conn.clone();
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;
            let sc_q = quote_oracle(&req.database);
            let tbl_q = quote_oracle(&req.table);

            let cols: Vec<String> = req.values.iter().map(|(c, _)| quote_oracle(c)).collect();
            let mut bind_vals: Vec<String> = Vec::new();
            let mut p_idx = 1usize;
            let mut placeholders = Vec::with_capacity(req.values.len());
            for (_, v) in &req.values {
                if let Some(s) = v {
                    bind_vals.push(s.clone());
                    placeholders.push(format!(":{p_idx}"));
                    p_idx += 1;
                } else {
                    placeholders.push("NULL".into());
                }
            }

            let sql = format!(
                "INSERT INTO {sc_q}.{tbl_q} ({}) VALUES ({})",
                cols.join(", "),
                placeholders.join(", ")
            );
            let params: Vec<&dyn oracle::sql_type::ToSql> = bind_vals
                .iter()
                .map(|s| s as &dyn oracle::sql_type::ToSql)
                .collect();
            let stmt = guard
                .execute(&sql, &params)
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            let affected = stmt.row_count().unwrap_or(0);
            guard
                .commit()
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            Ok(affected)
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn delete_row(&self, req: &RowDeleteRequest) -> CoreResult<u64> {
        if req.primary_keys.is_empty() {
            return Err(CoreError::InvalidConfig(
                "Suppression impossible : cette table n'a pas de clé primaire.".into(),
            ));
        }

        let conn = self.conn.clone();
        let req = req.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Verrou Oracle corrompu".into()))?;
            let sc_q = quote_oracle(&req.database);
            let tbl_q = quote_oracle(&req.table);

            let mut bind_vals: Vec<String> = Vec::new();
            let mut p_idx = 1usize;
            let mut where_parts = Vec::with_capacity(req.primary_keys.len());
            for (pk_col, pk_val) in &req.primary_keys {
                let pk_q = quote_oracle(pk_col);
                match pk_val {
                    CellValue::Null => where_parts.push(format!("{pk_q} IS NULL")),
                    CellValue::Bool(b) => {
                        bind_vals.push(if *b { "1" } else { "0" }.into());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Int(i) => {
                        bind_vals.push(i.to_string());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::UInt(u) => {
                        bind_vals.push(u.to_string());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Float(f) => {
                        bind_vals.push(f.to_string());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Decimal(s)
                    | CellValue::Text(s)
                    | CellValue::Json(s)
                    | CellValue::Date(s)
                    | CellValue::Timestamp(s) => {
                        bind_vals.push(s.clone());
                        where_parts.push(format!("{pk_q} = :{p_idx}"));
                        p_idx += 1;
                    }
                    CellValue::Bytes(_) => {
                        return Err(CoreError::InvalidConfig(
                            "Clé primaire binaire non supportée.".into(),
                        ));
                    }
                }
            }

            let sql = format!(
                "DELETE FROM {sc_q}.{tbl_q} WHERE {} AND ROWNUM = 1",
                where_parts.join(" AND ")
            );
            let params: Vec<&dyn oracle::sql_type::ToSql> = bind_vals
                .iter()
                .map(|s| s as &dyn oracle::sql_type::ToSql)
                .collect();
            let stmt = guard
                .execute(&sql, &params)
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            let affected = stmt.row_count().unwrap_or(0);
            guard
                .commit()
                .map_err(|e| CoreError::Oracle(e.to_string()))?;
            Ok(affected)
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn get_table_ddl(
        &self,
        _database: &str,
        table: &str,
        kind: &str,
    ) -> CoreResult<Option<String>> {
        let conn = self.conn.clone();
        let table = table.to_string();
        let obj_type = if kind.eq_ignore_ascii_case("VIEW") {
            "VIEW"
        } else {
            "TABLE"
        };
        let obj_type = obj_type.to_string();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| CoreError::Oracle("Lock Oracle corrompu.".into()))?;
            let sql = "SELECT DBMS_METADATA.GET_DDL(:1, :2) FROM DUAL";
            let res = guard.query_row_as::<String>(sql, &[&obj_type, &table]);
            match res {
                Ok(ddl) => {
                    let trimmed = ddl.trim();
                    if trimmed.is_empty() {
                        Ok(None)
                    } else if trimmed.ends_with(';') {
                        Ok(Some(trimmed.to_string()))
                    } else {
                        Ok(Some(format!("{trimmed};")))
                    }
                }
                Err(_) => Ok(None),
            }
        })
        .await
        .map_err(|e| CoreError::Oracle(e.to_string()))?
    }

    async fn close(&self) {
        let conn = self.conn.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(guard) = conn.lock() {
                let _ = guard.close();
            }
        })
        .await;
    }
}

fn quote_oracle(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn strip_trailing_semicolon(sql: &str) -> &str {
    let trimmed = sql.trim();
    let upper = trimmed.to_ascii_uppercase();
    // Preserve `;` for PL/SQL blocks (BEGIN ... END; / DECLARE ... END;)
    if upper.starts_with("BEGIN") || upper.starts_with("DECLARE") {
        trimmed
    } else {
        trimmed.trim_end_matches(';').trim_end()
    }
}

fn extract_oracle_cell(val: &oracle::SqlValue<'_>, otype: Option<&OracleType>) -> CellValue {
    if val.is_null().unwrap_or(true) {
        return CellValue::Null;
    }

    if let Some(t) = otype {
        match t {
            OracleType::Int64 => {
                if let Ok(i) = val.get::<i64>() {
                    return CellValue::Int(i);
                }
            }
            OracleType::BinaryFloat | OracleType::BinaryDouble => {
                if let Ok(f) = val.get::<f64>() {
                    return CellValue::Float(f);
                }
            }
            OracleType::Boolean => {
                if let Ok(b) = val.get::<bool>() {
                    return CellValue::Bool(b);
                }
            }
            OracleType::Raw(_) | OracleType::LongRaw | OracleType::BLOB => {
                if let Ok(bytes) = val.get::<Vec<u8>>() {
                    return CellValue::Bytes(bytes.len());
                }
            }
            OracleType::Date => {
                if let Ok(s) = val.get::<String>() {
                    return CellValue::Date(s);
                }
            }
            OracleType::Timestamp(_)
            | OracleType::TimestampTZ(_)
            | OracleType::TimestampLTZ(_) => {
                if let Ok(s) = val.get::<String>() {
                    return CellValue::Timestamp(s);
                }
            }
            OracleType::Number(_, scale) if *scale == 0 => {
                if let Ok(i) = val.get::<i64>() {
                    return CellValue::Int(i);
                }
                if let Ok(s) = val.get::<String>() {
                    return CellValue::Decimal(s);
                }
            }
            OracleType::Number(_, _) => {
                if let Ok(s) = val.get::<String>() {
                    return CellValue::Decimal(s);
                }
            }
            _ => {}
        }
    }

    val.get::<String>()
        .map(CellValue::Text)
        .unwrap_or(CellValue::Null)
}
