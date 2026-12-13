use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, CoreResult};
use crate::model::DbEngine;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSnippet {
    pub id: String,
    pub title: String,
    pub sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<DbEngine>,
    pub created_at: String,
}

fn snippets_file_path() -> CoreResult<PathBuf> {
    let base = dirs::config_dir()
        .ok_or_else(|| CoreError::InvalidConfig("Impossible de trouver le dossier AppData".into()))?;
    let dir = base.join("QueryDeck");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("snippets.json"))
}

pub fn list_snippets() -> CoreResult<Vec<SavedSnippet>> {
    let path = snippets_file_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)?;
    let snippets: Vec<SavedSnippet> = serde_json::from_str(&raw)?;
    Ok(snippets)
}

pub fn save_snippet(
    title: String,
    sql: String,
    engine: Option<DbEngine>,
) -> CoreResult<SavedSnippet> {
    let mut snippets = list_snippets()?;
    let title = title.trim().to_string();
    let title = if title.is_empty() {
        "Requête favorite".to_string()
    } else {
        title
    };
    let entry = SavedSnippet {
        id: Uuid::new_v4().to_string(),
        title,
        sql,
        engine,
        created_at: Utc::now().to_rfc3339(),
    };
    snippets.insert(0, entry.clone());
    let path = snippets_file_path()?;
    fs::write(path, serde_json::to_string_pretty(&snippets)?)?;
    Ok(entry)
}

pub fn delete_snippet(id: &str) -> CoreResult<()> {
    let mut snippets = list_snippets()?;
    snippets.retain(|s| s.id != id);
    let path = snippets_file_path()?;
    fs::write(path, serde_json::to_string_pretty(&snippets)?)?;
    Ok(())
}
