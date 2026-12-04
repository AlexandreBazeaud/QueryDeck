use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TnsEntry {
    pub alias: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub service_name: Option<String>,
    pub sid: Option<String>,
    pub is_multi_address: bool,
    pub descriptor: String,
}

impl TnsEntry {
    pub fn summary(&self) -> String {
        if self.is_multi_address {
            let target = self
                .service_name
                .as_deref()
                .or(self.sid.as_deref())
                .unwrap_or("descripteur TNS");
            return format!("RAC / Multi-hôtes · {target}");
        }
        match (&self.host, self.port, &self.service_name, &self.sid) {
            (Some(h), Some(p), Some(svc), _) => format!("{h}:{p}/{svc}"),
            (Some(h), None, Some(svc), _) => format!("{h}:1521/{svc}"),
            (Some(h), Some(p), None, Some(sid)) => format!("{h}:{p} (SID: {sid})"),
            (Some(h), None, None, Some(sid)) => format!("{h}:1521 (SID: {sid})"),
            (Some(h), Some(p), None, None) => format!("{h}:{p}"),
            (Some(h), None, None, None) => h.clone(),
            _ => "Descripteur TNS".to_string(),
        }
    }
}

/// Locate the default `tnsnames.ora` file on the machine using standard Oracle env vars and PATH.
pub fn find_default_tnsnames() -> Option<PathBuf> {
    if let Ok(tns_admin) = std::env::var("TNS_ADMIN") {
        let p = PathBuf::from(tns_admin.trim());
        if p.is_file() {
            return Some(p);
        }
        let candidate = p.join("tnsnames.ora");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Ok(oracle_home) = std::env::var("ORACLE_HOME") {
        let base = PathBuf::from(oracle_home.trim());
        for rel in [
            Path::new("network").join("admin").join("tnsnames.ora"),
            PathBuf::from("tnsnames.ora"),
        ] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let dir_lower = dir.to_string_lossy().to_ascii_lowercase();
            let looks_oracle = dir_lower.contains("oracle")
                || dir_lower.contains("instantclient")
                || dir.join("oci.dll").is_file();
            if !looks_oracle {
                continue;
            }
            for candidate in [
                dir.join("network").join("admin").join("tnsnames.ora"),
                dir.join("tnsnames.ora"),
            ] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

/// Read and parse a `tnsnames.ora` file from disk (lossy UTF-8 so Windows-1252 comments never fail).
pub fn load_tnsnames_file(path: &Path) -> Result<Vec<TnsEntry>, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Impossible de lire {}: {e}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    Ok(parse_tnsnames(&content))
}

/// Parse the contents of an Oracle `tnsnames.ora` file into structured entries.
pub fn parse_tnsnames(content: &str) -> Vec<TnsEntry> {
    // Strip `#` comments line-by-line
    let mut cleaned = String::with_capacity(content.len());
    for line in content.lines() {
        let effective = match line.find('#') {
            Some(idx) => &line[..idx],
            None => line,
        };
        cleaned.push_str(effective);
        cleaned.push('\n');
    }

    let chars: Vec<char> = cleaned.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut entries = Vec::new();

    while i < len {
        // Skip leading whitespace
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        // Read alias header up to '=' or newline if malformed
        let header_start = i;
        while i < len && chars[i] != '=' && chars[i] != '(' {
            i += 1;
        }
        if i >= len || chars[i] != '=' {
            // Skip stray token until next newline
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        let header: String = chars[header_start..i].iter().collect();
        i += 1; // consume '='

        // Skip whitespace after '='
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }

        if i >= len || chars[i] != '(' {
            // Non-descriptor directive like `IFILE = ...` — skip to end of line
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // Capture balanced parenthesized descriptor
        let desc_start = i;
        let mut depth: i32 = 0;
        while i < len {
            match chars[i] {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }

        let raw_desc: String = chars[desc_start..i].iter().collect();
        let compact_desc = compact_descriptor(&raw_desc);
        let host = extract_kv(&compact_desc, "HOST");
        let port = extract_kv(&compact_desc, "PORT").and_then(|p| p.parse::<u16>().ok());
        let service_name = extract_kv(&compact_desc, "SERVICE_NAME");
        let sid = extract_kv(&compact_desc, "SID");
        let is_multi_address = count_addresses(&compact_desc) > 1;

        for alias in header.split(',') {
            let alias = alias.trim();
            if alias.is_empty() {
                continue;
            }
            entries.push(TnsEntry {
                alias: alias.to_string(),
                host: host.clone(),
                port,
                service_name: service_name.clone(),
                sid: sid.clone(),
                is_multi_address,
                descriptor: compact_desc.clone(),
            });
        }
    }

    entries.sort_by(|a, b| {
        a.alias
            .to_ascii_lowercase()
            .cmp(&b.alias.to_ascii_lowercase())
    });
    entries
}

fn compact_descriptor(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn extract_kv(desc: &str, key: &str) -> Option<String> {
    let upper = desc.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let key_bytes = key.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(rel) = upper[pos..].find('(') else {
            break;
        };
        let mut cursor = pos + rel + 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes[cursor..].starts_with(key_bytes) {
            let mut after_key = cursor + key_bytes.len();
            while after_key < bytes.len() && bytes[after_key].is_ascii_whitespace() {
                after_key += 1;
            }
            if after_key < bytes.len() && bytes[after_key] == b'=' {
                let mut val_start = after_key + 1;
                while val_start < bytes.len() && bytes[val_start].is_ascii_whitespace() {
                    val_start += 1;
                }
                if val_start < bytes.len() && bytes[val_start] != b'(' {
                    let mut val_end = val_start;
                    while val_end < bytes.len() && bytes[val_end] != b')' {
                        val_end += 1;
                    }
                    let val = desc[val_start..val_end].trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
        pos = pos + rel + 1;
    }
    None
}

fn count_addresses(desc: &str) -> usize {
    let upper = desc.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let key = b"ADDRESS";
    let mut count = 0;
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(rel) = upper[pos..].find('(') else {
            break;
        };
        let mut cursor = pos + rel + 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes[cursor..].starts_with(key) {
            let mut after = cursor + key.len();
            while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                after += 1;
            }
            if after < bytes.len() && bytes[after] == b'=' {
                count += 1;
            }
        }
        pos = pos + rel + 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_sid_multi_alias_and_rac() {
        let sample = r#"
# Commentaire avec accent: base prod
IFILE = /etc/oracle/extra.ora

ORCL_PROD, PROD_ALIAS =
  (DESCRIPTION =
    (ADDRESS = (PROTOCOL = TCP)(HOST = db-prod.corp.local)(PORT = 1521))
    (CONNECT_DATA =
      (SERVER = DEDICATED)
      (SERVICE_NAME = ORCLPDB1)
    )
  )

LEGACY_SID =
  (DESCRIPTION =
    (ADDRESS_LIST =
      (ADDRESS = (PROTOCOL = TCP)(HOST = 10.0.0.42)(PORT = 1522))
    )
    (CONNECT_DATA =
      (SID = XE)
    )
  )

RAC_CLUSTER =
  (DESCRIPTION =
    (ADDRESS_LIST =
      (ADDRESS = (PROTOCOL = TCP)(HOST = rac1.corp)(PORT = 1521))
      (ADDRESS = (PROTOCOL = TCP)(HOST = rac2.corp)(PORT = 1521))
    )
    (CONNECT_DATA =
      (SERVICE_NAME = RACSVC)
    )
  )
"#;

        let entries = parse_tnsnames(sample);
        assert_eq!(entries.len(), 4);

        let legacy = entries.iter().find(|e| e.alias == "LEGACY_SID").unwrap();
        assert_eq!(legacy.host.as_deref(), Some("10.0.0.42"));
        assert_eq!(legacy.port, Some(1522));
        assert_eq!(legacy.sid.as_deref(), Some("XE"));
        assert!(!legacy.is_multi_address);

        let prod = entries.iter().find(|e| e.alias == "ORCL_PROD").unwrap();
        assert_eq!(prod.host.as_deref(), Some("db-prod.corp.local"));
        assert_eq!(prod.port, Some(1521));
        assert_eq!(prod.service_name.as_deref(), Some("ORCLPDB1"));
        assert!(!prod.is_multi_address);

        let prod2 = entries.iter().find(|e| e.alias == "PROD_ALIAS").unwrap();
        assert_eq!(prod2.service_name.as_deref(), Some("ORCLPDB1"));

        let rac = entries.iter().find(|e| e.alias == "RAC_CLUSTER").unwrap();
        assert!(rac.is_multi_address);
        assert_eq!(rac.service_name.as_deref(), Some("RACSVC"));
    }
}
