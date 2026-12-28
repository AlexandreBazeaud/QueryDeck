pub mod mariadb;
pub mod oracle;
pub mod postgres;
pub mod sqlite;
pub mod sqlserver;

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{Mutex, RwLock};

use crate::error::{CoreError, CoreResult};
use crate::model::{
    CellUpdateRequest, ConnectionConfig, DatabaseMeta, DbEngine, QueryResult, RowDeleteRequest,
    RowInsertRequest, SchemaTree, ServerInfo, TablePageResult,
};

#[async_trait]
pub trait DatabaseDriver: Send + Sync {
    async fn server_info(&self) -> CoreResult<ServerInfo>;
    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>>;
    async fn get_schema_tree(&self, database: &str) -> CoreResult<SchemaTree>;
    async fn execute_query(
        &self,
        query_id: &str,
        sql: &str,
        max_rows: usize,
    ) -> CoreResult<QueryResult>;
    async fn cancel_query(&self, query_id: &str) -> CoreResult<bool>;
    async fn fetch_table_page(
        &self,
        database: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: Option<(String, bool)>,
    ) -> CoreResult<TablePageResult>;
    async fn update_cell(&self, req: &CellUpdateRequest) -> CoreResult<u64>;
    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64>;
    async fn delete_row(&self, req: &RowDeleteRequest) -> CoreResult<u64>;
    /// Returns the native CREATE TABLE / CREATE VIEW DDL when supported by the engine.
    async fn get_table_ddl(
        &self,
        _database: &str,
        _table: &str,
        _kind: &str,
    ) -> CoreResult<Option<String>> {
        Ok(None)
    }
    async fn close(&self);
}

async fn connect_raw(config: &ConnectionConfig) -> CoreResult<Arc<dyn DatabaseDriver>> {
    match config.engine {
        DbEngine::MariaDb => Ok(Arc::new(mariadb::MariaDbDriver::connect(config).await?)),
        DbEngine::Postgres => Ok(Arc::new(postgres::PostgresDriver::connect(config).await?)),
        DbEngine::Sqlite => Ok(Arc::new(sqlite::SqliteDriver::connect(config).await?)),
        DbEngine::SqlServer => Ok(Arc::new(sqlserver::SqlServerDriver::connect(config).await?)),
        DbEngine::Oracle => Ok(Arc::new(oracle::OracleDriver::connect(config).await?)),
    }
}

pub async fn connect(config: &ConnectionConfig) -> CoreResult<Arc<dyn DatabaseDriver>> {
    let raw = connect_raw(config).await?;
    if config.engine == DbEngine::Sqlite {
        return Ok(raw);
    }
    Ok(Arc::new(ReconnectingDriver {
        config: config.clone(),
        inner: RwLock::new((0, raw)),
        reconnect_lock: Mutex::new(()),
    }))
}

/// Transparent auto-reconnecting wrapper for network DBMS drivers (and SSH tunnels).
/// When an idle connection or tunnel times out, it reconnects once and retries the call.
struct ReconnectingDriver {
    config: ConnectionConfig,
    inner: RwLock<(u64, Arc<dyn DatabaseDriver>)>,
    reconnect_lock: Mutex<()>,
}

impl ReconnectingDriver {
    async fn current(&self) -> (u64, Arc<dyn DatabaseDriver>) {
        let guard = self.inner.read().await;
        (guard.0, guard.1.clone())
    }

    async fn reconnect_if_stale(&self, failed_gen: u64) -> CoreResult<Arc<dyn DatabaseDriver>> {
        let _guard = self.reconnect_lock.lock().await;
        {
            let cur = self.inner.read().await;
            if cur.0 != failed_gen {
                return Ok(cur.1.clone());
            }
        }

        let fresh = connect_raw(&self.config).await?;
        let old = {
            let mut w = self.inner.write().await;
            let old = w.1.clone();
            w.0 += 1;
            w.1 = fresh.clone();
            old
        };
        old.close().await;
        Ok(fresh)
    }
}

#[async_trait]
impl DatabaseDriver for ReconnectingDriver {
    async fn server_info(&self) -> CoreResult<ServerInfo> {
        let (epoch, drv) = self.current().await;
        match drv.server_info().await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.server_info().await
            }
            Err(e) => Err(e),
        }
    }

    async fn list_databases(&self) -> CoreResult<Vec<DatabaseMeta>> {
        let (epoch, drv) = self.current().await;
        match drv.list_databases().await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.list_databases().await
            }
            Err(e) => Err(e),
        }
    }

    async fn get_schema_tree(&self, database: &str) -> CoreResult<SchemaTree> {
        let (epoch, drv) = self.current().await;
        match drv.get_schema_tree(database).await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.get_schema_tree(database).await
            }
            Err(e) => Err(e),
        }
    }

    async fn execute_query(
        &self,
        query_id: &str,
        sql: &str,
        max_rows: usize,
    ) -> CoreResult<QueryResult> {
        let (epoch, drv) = self.current().await;
        match drv.execute_query(query_id, sql, max_rows).await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.execute_query(query_id, sql, max_rows).await
            }
            Err(e) => Err(e),
        }
    }

    async fn cancel_query(&self, query_id: &str) -> CoreResult<bool> {
        let (_, drv) = self.current().await;
        drv.cancel_query(query_id).await
    }

    async fn fetch_table_page(
        &self,
        database: &str,
        table: &str,
        limit: usize,
        offset: usize,
        order_by: Option<(String, bool)>,
    ) -> CoreResult<TablePageResult> {
        let (epoch, drv) = self.current().await;
        match drv
            .fetch_table_page(database, table, limit, offset, order_by.clone())
            .await
        {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh
                    .fetch_table_page(database, table, limit, offset, order_by)
                    .await
            }
            Err(e) => Err(e),
        }
    }

    async fn update_cell(&self, req: &CellUpdateRequest) -> CoreResult<u64> {
        let (epoch, drv) = self.current().await;
        match drv.update_cell(req).await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.update_cell(req).await
            }
            Err(e) => Err(e),
        }
    }

    async fn insert_row(&self, req: &RowInsertRequest) -> CoreResult<u64> {
        let (epoch, drv) = self.current().await;
        match drv.insert_row(req).await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.insert_row(req).await
            }
            Err(e) => Err(e),
        }
    }

    async fn delete_row(&self, req: &RowDeleteRequest) -> CoreResult<u64> {
        let (epoch, drv) = self.current().await;
        match drv.delete_row(req).await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.delete_row(req).await
            }
            Err(e) => Err(e),
        }
    }

    async fn get_table_ddl(
        &self,
        database: &str,
        table: &str,
        kind: &str,
    ) -> CoreResult<Option<String>> {
        let (epoch, drv) = self.current().await;
        match drv.get_table_ddl(database, table, kind).await {
            Ok(v) => Ok(v),
            Err(e) if is_connection_lost_error(&e) => {
                let fresh = self.reconnect_if_stale(epoch).await?;
                fresh.get_table_ddl(database, table, kind).await
            }
            Err(e) => Err(e),
        }
    }

    async fn close(&self) {
        let (_, drv) = self.current().await;
        drv.close().await;
    }
}

/// Detects transient / stale-connection errors across MariaDB, PostgreSQL, SQL Server, Oracle, and SSH tunnels.
pub fn is_connection_lost_error(err: &CoreError) -> bool {
    if let CoreError::Database(sqlx_err) = err {
        if matches!(
            sqlx_err,
            sqlx::Error::PoolTimedOut
                | sqlx::Error::PoolClosed
                | sqlx::Error::Io(_)
                | sqlx::Error::WorkerCrashed
        ) {
            return true;
        }
    }

    let msg = err.to_string().to_ascii_lowercase();

    // Never treat explicit query cancellation as a lost connection
    if msg.contains("query execution was interrupted")
        || msg.contains("canceling statement due to user request")
        || msg.contains("ora-01013")
        || msg.contains("cancelled")
    {
        return false;
    }

    const PATTERNS: &[&str] = &[
        // TCP / OS / TLS / Pool
        "broken pipe",
        "connection reset",
        "connection refused",
        "connection aborted",
        "connection closed",
        "unexpected eof",
        "early eof",
        "timed out",
        "timeout",
        "pool timed out",
        "pool closed",
        "forcibly closed",
        "os error 10054",
        "os error 10053",
        "os error 10060",
        "channel closed",
        "writezero",
        // MySQL / MariaDB
        "server has gone away",
        "lost connection",
        "wait_timeout",
        "aborted connection",
        // PostgreSQL
        "terminating connection",
        "server closed the connection",
        "admin shutdown",
        "crash shutdown",
        // Oracle / ODPI-C
        "ora-03113",
        "ora-03114",
        "ora-03135",
        "ora-02396",
        "ora-01012",
        "ora-12170",
        "ora-12541",
        "ora-12571",
        "dpi-1010",
        "dpi-1080",
        "not connected",
        // SQL Server / Tiberius
        "communication link failure",
        "connection is closed",
        "transport-level error",
    ];

    PATTERNS.iter().any(|p| msg.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_stale_connection_errors_and_ignores_sql_errors() {
        assert!(is_connection_lost_error(&CoreError::Oracle(
            "ORA-03113: end-of-file on communication channel".into()
        )));
        assert!(is_connection_lost_error(&CoreError::Oracle(
            "ORA-02396: exceeded maximum idle time, please connect again".into()
        )));
        assert!(is_connection_lost_error(&CoreError::SqlServer(
            "An existing connection was forcibly closed by the remote host (os error 10054)".into()
        )));
        assert!(is_connection_lost_error(&CoreError::InvalidConfig(
            "MySQL server has gone away".into()
        )));

        // Must NOT trigger reconnect on normal SQL or cancellation errors
        assert!(!is_connection_lost_error(&CoreError::Oracle(
            "ORA-00942: table or view does not exist".into()
        )));
        assert!(!is_connection_lost_error(&CoreError::Oracle(
            "ORA-01013: user requested cancel of current operation".into()
        )));
    }
}
