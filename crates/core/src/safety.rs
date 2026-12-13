/// Result of static SQL safety analysis (for Prod / Staging guards).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlRisk {
    Safe,
    Dangerous { reasons: Vec<String> },
}

impl SqlRisk {
    pub fn is_dangerous(&self) -> bool {
        matches!(self, SqlRisk::Dangerous { .. })
    }
}

/// Returns `true` if the SQL contains any write/DDL/DCL statement (used by Read-Only mode).
pub fn is_write_sql(sql: &str) -> bool {
    for stmt in split_statements_clean(sql) {
        let tokens = tokenize_keywords(&stmt);
        let Some(first) = tokens.first().map(|s| s.as_str()) else {
            continue;
        };
        if matches!(
            first,
            "INSERT"
                | "UPDATE"
                | "DELETE"
                | "DROP"
                | "TRUNCATE"
                | "ALTER"
                | "CREATE"
                | "RENAME"
                | "REPLACE"
                | "MERGE"
                | "GRANT"
                | "REVOKE"
                | "CALL"
                | "EXEC"
                | "EXECUTE"
        ) {
            return true;
        }
        // CTE (`WITH ...`) followed by a write verb
        if first == "WITH"
            && tokens.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE"
                )
            })
        {
            return true;
        }
    }
    false
}

/// Analyze SQL for high-risk operations (DROP, TRUNCATE, ALTER, DELETE/UPDATE without WHERE).
pub fn analyze_sql_risk(sql: &str) -> SqlRisk {
    let mut reasons: Vec<String> = Vec::new();
    let mut push_unique = |msg: &str| {
        if !reasons.iter().any(|r| r == msg) {
            reasons.push(msg.to_string());
        }
    };

    for stmt in split_statements_clean(sql) {
        let tokens = tokenize_keywords(&stmt);
        let Some(first) = tokens.first().map(|s| s.as_str()) else {
            continue;
        };

        match first {
            "DROP" => push_unique("Commande destructive : DROP"),
            "TRUNCATE" => push_unique("Commande destructive : TRUNCATE"),
            "ALTER" => push_unique("Modification de schéma : ALTER"),
            "DELETE" => {
                if !tokens.iter().any(|t| t == "WHERE") {
                    push_unique(
                        "DELETE sans clause WHERE (supprime toutes les lignes de la table)",
                    );
                }
            }
            "UPDATE" => {
                if !tokens.iter().any(|t| t == "WHERE") {
                    push_unique(
                        "UPDATE sans clause WHERE (modifie toutes les lignes de la table)",
                    );
                }
            }
            "WITH" => {
                let has_where = tokens.iter().any(|t| t == "WHERE");
                if tokens.iter().any(|t| t == "DELETE") && !has_where {
                    push_unique(
                        "DELETE sans clause WHERE (supprime toutes les lignes de la table)",
                    );
                }
                if tokens.iter().any(|t| t == "UPDATE") && !has_where {
                    push_unique(
                        "UPDATE sans clause WHERE (modifie toutes les lignes de la table)",
                    );
                }
            }
            _ => {}
        }
    }

    if reasons.is_empty() {
        SqlRisk::Safe
    } else {
        SqlRisk::Dangerous { reasons }
    }
}

/// Strips SQL comments and string/quoted literals (replacing them with spaces) and splits on `;`.
fn split_statements_clean(sql: &str) -> Vec<String> {
    let chars: Vec<char> = sql.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut statements = Vec::new();
    let mut current = String::new();

    while i < len {
        let c = chars[i];
        let next = chars.get(i + 1).copied();

        // Line comment `-- ...`
        if c == '-' && next == Some('-') {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            current.push(' ');
            continue;
        }
        // MySQL `#` line comment
        if c == '#' {
            i += 1;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            current.push(' ');
            continue;
        }
        // Block comment `/* ... */`
        if c == '/' && next == Some('*') {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(len);
            current.push(' ');
            continue;
        }
        // Single-quoted string literal `'...'`
        if c == '\'' {
            i += 1;
            while i < len {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if chars[i] == '\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            current.push(' ');
            continue;
        }
        // Double-quoted or backtick identifier
        if c == '"' || c == '`' {
            let quote = c;
            i += 1;
            while i < len {
                if chars[i] == quote {
                    if chars.get(i + 1) == Some(&quote) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            current.push(' ');
            continue;
        }
        // Statement separator
        if c == ';' {
            if !current.trim().is_empty() {
                statements.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            i += 1;
            continue;
        }

        current.push(c);
        i += 1;
    }

    if !current.trim().is_empty() {
        statements.push(current);
    }
    statements
}

fn tokenize_keywords(clean_stmt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    for ch in clean_stmt.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch.to_ascii_uppercase());
        } else if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_keywords_inside_comments_and_strings() {
        let sql = r#"
            -- DROP TABLE users;
            /* DELETE FROM orders */
            SELECT 'TRUNCATE TABLE invoices' AS note FROM dual;
        "#;
        assert!(!is_write_sql(sql));
        assert_eq!(analyze_sql_risk(sql), SqlRisk::Safe);
    }

    #[test]
    fn flags_dangerous_statements_and_allows_safe_where() {
        assert_eq!(
            analyze_sql_risk("DELETE FROM users WHERE id = 42;"),
            SqlRisk::Safe
        );
        assert!(is_write_sql("DELETE FROM users WHERE id = 42;"));

        assert!(analyze_sql_risk("DELETE FROM users;").is_dangerous());
        assert!(analyze_sql_risk("UPDATE users SET active = 0;").is_dangerous());
        assert!(analyze_sql_risk("DROP TABLE users;").is_dangerous());
        assert!(analyze_sql_risk("TRUNCATE TABLE logs;").is_dangerous());
        assert!(analyze_sql_risk("ALTER TABLE users ADD COLUMN age INT;").is_dangerous());
    }

    #[test]
    fn detects_cte_writes() {
        assert!(is_write_sql(
            "WITH old AS (SELECT id FROM logs) DELETE FROM logs WHERE id IN (SELECT id FROM old);"
        ));
        assert!(analyze_sql_risk(
            "WITH x AS (SELECT 1) UPDATE users SET flag = 1;"
        )
        .is_dangerous());
    }
}
