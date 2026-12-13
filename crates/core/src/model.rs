use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DbEngine {
    MariaDb,
    Postgres,
    Sqlite,
    SqlServer,
    Oracle,
}

impl DbEngine {
    pub fn display_name(&self) -> &'static str {
        match self {
            DbEngine::MariaDb => "MariaDB",
            DbEngine::Postgres => "PostgreSQL",
            DbEngine::Sqlite => "SQLite",
            DbEngine::SqlServer => "SQL Server",
            DbEngine::Oracle => "Oracle",
        }
    }

    pub fn short_tag(&self) -> &'static str {
        match self {
            DbEngine::MariaDb => "MY",
            DbEngine::Postgres => "PG",
            DbEngine::Sqlite => "SL",
            DbEngine::SqlServer => "MS",
            DbEngine::Oracle => "OR",
        }
    }

    pub fn default_port(&self) -> u16 {
        match self {
            DbEngine::MariaDb => 3306,
            DbEngine::Postgres => 5432,
            DbEngine::Sqlite => 0,
            DbEngine::SqlServer => 1433,
            DbEngine::Oracle => 1521,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EnvironmentTag {
    Local,
    Dev,
    Staging,
    Prod,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshTunnelConfig {
    pub enabled: bool,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
}

fn default_ssh_port() -> u16 {
    22
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub engine: DbEngine,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub has_password: bool,
    pub database: Option<String>,
    pub environment: EnvironmentTag,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_tunnel: Option<SshTunnelConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub engine: DbEngine,
    pub version: String,
    pub current_database: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseMeta {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub default_value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableMeta {
    pub name: String,
    pub kind: String, // "BASE TABLE" | "VIEW"
    pub estimated_rows: Option<u64>,
    pub columns: Vec<ColumnMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaTree {
    pub database: String,
    pub tables: Vec<TableMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum CellValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Decimal(String),
    Text(String),
    Json(String),
    Date(String),
    Timestamp(String),
    Bytes(usize), // Byte length placeholder for fast display
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResultColumn {
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<CellValue>>,
    pub rows_affected: u64,
    pub elapsed_ms: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TablePageResult {
    pub result: QueryResult,
    pub total_rows: Option<u64>,
    pub primary_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CellUpdateRequest {
    pub database: String,
    pub table: String,
    pub primary_keys: Vec<(String, CellValue)>,
    pub column: String,
    /// `None` sets SQL NULL; `Some(val)` binds the string value.
    pub new_value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowInsertRequest {
    pub database: String,
    pub table: String,
    /// Only columns with values to insert (`None` = explicit SQL NULL).
    pub values: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowDeleteRequest {
    pub database: String,
    pub table: String,
    pub primary_keys: Vec<(String, CellValue)>,
}
