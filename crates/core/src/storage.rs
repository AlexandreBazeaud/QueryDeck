use std::fs;
use std::path::PathBuf;

use keyring::Entry;
use uuid::Uuid;

use crate::error::{CoreError, CoreResult};
use crate::model::ConnectionConfig;

const KEYRING_SERVICE: &str = "QueryDeck";

fn config_file_path() -> CoreResult<PathBuf> {
    let base = dirs::config_dir()
        .ok_or_else(|| CoreError::InvalidConfig("Impossible de trouver le dossier AppData".into()))?;
    let dir = base.join("QueryDeck");
    fs::create_dir_all(&dir)?;
    Ok(dir.join("connections.json"))
}

fn keyring_entry(id: &str) -> CoreResult<Entry> {
    Entry::new(KEYRING_SERVICE, id).map_err(|e| CoreError::Keyring(e.to_string()))
}

fn save_secret(id: &str, password: &str) -> CoreResult<()> {
    keyring_entry(id)?
        .set_password(password)
        .map_err(|e| CoreError::Keyring(e.to_string()))
}

fn load_secret(id: &str) -> CoreResult<Option<String>> {
    match keyring_entry(id)?.get_password() {
        Ok(pwd) => Ok(Some(pwd)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(CoreError::Keyring(e.to_string())),
    }
}

fn delete_secret(id: &str) -> CoreResult<()> {
    match keyring_entry(id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(CoreError::Keyring(e.to_string())),
    }
}

pub fn list_connections() -> CoreResult<Vec<ConnectionConfig>> {
    let path = config_file_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)?;
    let mut list: Vec<ConnectionConfig> = serde_json::from_str(&raw)?;
    // Ensure no secret ever leaks out in list responses
    for conn in &mut list {
        conn.password = None;
    }
    Ok(list)
}

fn write_connections(list: &[ConnectionConfig]) -> CoreResult<()> {
    let path = config_file_path()?;
    let sanitized: Vec<ConnectionConfig> = list
        .iter()
        .cloned()
        .map(|mut c| {
            c.password = None;
            c
        })
        .collect();
    let json = serde_json::to_string_pretty(&sanitized)?;
    fs::write(path, json)?;
    Ok(())
}

pub fn save_connection(mut config: ConnectionConfig) -> CoreResult<ConnectionConfig> {
    if config.name.trim().is_empty() {
        return Err(CoreError::InvalidConfig(
            "Le nom de la connexion ne peut pas être vide".into(),
        ));
    }
    if !matches!(
        config.engine,
        crate::model::DbEngine::Sqlite | crate::model::DbEngine::Oracle
    ) && config.host.trim().is_empty()
    {
        return Err(CoreError::InvalidConfig(
            "L'hôte ne peut pas être vide".into(),
        ));
    }

    let mut list = list_connections()?;

    if config.id.trim().is_empty() {
        config.id = Uuid::new_v4().to_string();
    }

    let existing_has_password = list
        .iter()
        .find(|c| c.id == config.id)
        .map(|c| c.has_password)
        .unwrap_or(false);

    match config.password.take() {
        Some(pwd) if !pwd.is_empty() => {
            save_secret(&config.id, &pwd)?;
            config.has_password = true;
        }
        Some(_) => {
            // Explicit empty string clears the stored password
            delete_secret(&config.id)?;
            config.has_password = false;
        }
        None => {
            // Keep existing password if editing
            config.has_password = existing_has_password;
        }
    }

    if let Some(pos) = list.iter().position(|c| c.id == config.id) {
        list[pos] = config.clone();
    } else {
        list.push(config.clone());
    }

    write_connections(&list)?;
    Ok(config)
}

pub fn delete_connection(id: &str) -> CoreResult<()> {
    let mut list = list_connections()?;
    list.retain(|c| c.id != id);
    write_connections(&list)?;
    delete_secret(id)?;
    Ok(())
}

pub fn get_connection_with_secret(id: &str) -> CoreResult<ConnectionConfig> {
    let list = list_connections()?;
    let mut conn = list
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| CoreError::ConnectionNotFound(id.to_string()))?;

    if conn.has_password {
        conn.password = load_secret(&conn.id)?;
    }
    Ok(conn)
}

pub fn resolve_password_if_needed(config: &mut ConnectionConfig) -> CoreResult<()> {
    if config.password.is_none() && config.has_password && !config.id.trim().is_empty() {
        config.password = load_secret(&config.id)?;
    }
    Ok(())
}
