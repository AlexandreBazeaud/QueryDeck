pub mod mariadb;
pub mod oracle;
pub mod postgres;
pub mod sqlite;
pub mod sqlserver;

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::CoreResult;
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
    async fn close(&self);
}

pub async fn connect(config: &ConnectionConfig) -> CoreResult<Arc<dyn DatabaseDriver>> {
    match config.engine {
        DbEngine::MariaDb => Ok(Arc::new(mariadb::MariaDbDriver::connect(config).await?)),
        DbEngine::Postgres => Ok(Arc::new(postgres::PostgresDriver::connect(config).await?)),
        DbEngine::Sqlite => Ok(Arc::new(sqlite::SqliteDriver::connect(config).await?)),
        DbEngine::SqlServer => Ok(Arc::new(sqlserver::SqlServerDriver::connect(config).await?)),
        DbEngine::Oracle => Ok(Arc::new(oracle::OracleDriver::connect(config).await?)),
    }
}
