use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTab {
    pub title: String,
    pub sql: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedSession {
    pub tabs: Vec<SavedTab>,
    #[serde(default)]
    pub active_tab_idx: usize,
}

fn session_file_path() -> CoreResult<PathBuf> {
    let base = dirs::config_dir()
        .ok_or_else(|| CoreError::InvalidConfig("Impossible de trouver le dossier AppData".into()))?;
    let dir = base.join("QueryDeck");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("session.json"))
}

pub fn load_session() -> CoreResult<Option<SavedSession>> {
    let path = session_file_path()?;
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)?;
    let session: SavedSession = serde_json::from_str(&raw)?;
    if session.tabs.is_empty() {
        return Ok(None);
    }
    Ok(Some(session))
}

pub fn save_session(session: &SavedSession) -> CoreResult<()> {
    let path = session_file_path()?;
    fs::write(path, serde_json::to_string_pretty(session)?)?;
    Ok(())
}
