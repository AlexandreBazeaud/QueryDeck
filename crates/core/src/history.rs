use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, CoreResult};

const MAX_HISTORY_ENTRIES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryHistoryEntry {
    pub id: String,
    pub connection_id: String,
    pub connection_name: String,
    pub database: Option<String>,
    pub sql: String,
    pub executed_at: String,
    pub elapsed_ms: u64,
    pub row_count: Option<usize>,
    pub error: Option<String>,
}

fn history_file_path() -> CoreResult<PathBuf> {
    let base = dirs::config_dir()
        .ok_or_else(|| CoreError::InvalidConfig("Impossible de trouver le dossier AppData".into()))?;
    let dir = base.join("QueryDeck");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("history.json"))
}

pub fn list_history(limit: usize) -> CoreResult<Vec<QueryHistoryEntry>> {
    let path = history_file_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)?;
    let mut entries: Vec<QueryHistoryEntry> = serde_json::from_str(&raw)?;
    entries.truncate(limit);
    Ok(entries)
}

pub fn record_history(
    connection_id: String,
    connection_name: String,
    database: Option<String>,
    sql: String,
    elapsed_ms: u64,
    row_count: Option<usize>,
    error: Option<String>,
) -> CoreResult<QueryHistoryEntry> {
    let mut entries = list_history(MAX_HISTORY_ENTRIES)?;
    let entry = QueryHistoryEntry {
        id: Uuid::new_v4().to_string(),
        connection_id,
        connection_name,
        database,
        sql,
        executed_at: Utc::now().to_rfc3339(),
        elapsed_ms,
        row_count,
        error,
    };

    entries.insert(0, entry.clone());
    entries.truncate(MAX_HISTORY_ENTRIES);

    let path = history_file_path()?;
    fs::write(path, serde_json::to_string_pretty(&entries)?)?;
    Ok(entry)
}

pub fn clear_history() -> CoreResult<()> {
    let path = history_file_path()?;
    if path.exists() {
        fs::write(path, "[]")?;
    }
    Ok(())
}
