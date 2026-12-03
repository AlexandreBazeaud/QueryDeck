pub mod mariadb;

use async_trait::async_trait;

use crate::error::CoreResult;
use crate::model::{
    CellUpdateRequest, DatabaseMeta, QueryResult, SchemaTree, ServerInfo, TablePageResult,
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
    async fn close(&self);
}
