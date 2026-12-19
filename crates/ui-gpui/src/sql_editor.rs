use std::ops::Range;
use std::sync::{Arc, RwLock};

use gpui_kit::component::input::{
    CompletionProvider, EditorState, FoldRange, HighlightStyleResolver, InputEdit,
    InputHighlighter, Rope,
};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse,
    CompletionTextEdit, Position, Range as LspRange, TextEdit,
};
use querydeck_core::SchemaTree;

const SQL_KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE",
    "TABLE", "IF", "NOT", "EXISTS", "DROP", "ALTER", "ADD", "COLUMN", "MODIFY", "CHANGE",
    "RENAME", "TO", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "OUTER", "CROSS", "ON", "USING",
    "AS", "AND", "OR", "IN", "IS", "NULL", "LIKE", "ILIKE", "BETWEEN", "CASE", "WHEN", "THEN",
    "ELSE", "END", "ORDER", "BY", "ASC", "DESC", "GROUP", "HAVING", "LIMIT", "OFFSET", "FETCH",
    "NEXT", "ROWS", "ONLY", "TOP", "DISTINCT", "UNION", "ALL", "WITH", "RECURSIVE", "PRIMARY",
    "KEY", "FOREIGN", "REFERENCES", "UNIQUE", "INDEX", "CONSTRAINT", "DEFAULT", "AUTO_INCREMENT",
    "SERIAL", "CHECK", "CASCADE", "RESTRICT", "SHOW", "TABLES", "DATABASES", "DESCRIBE", "EXPLAIN",
    "USE", "BEGIN", "COMMIT", "ROLLBACK", "TRANSACTION", "TRUNCATE", "RETURNING", "TRUE", "FALSE",
    "INT", "INTEGER", "BIGINT", "SMALLINT", "TINYINT", "VARCHAR", "CHAR", "TEXT", "LONGTEXT",
    "BOOLEAN", "BOOL", "BIT", "FLOAT", "DOUBLE", "DECIMAL", "NUMERIC", "DATE", "DATETIME",
    "TIMESTAMP", "TIMESTAMPTZ", "TIME", "JSON", "JSONB", "UUID", "BLOB", "BYTEA", "NVARCHAR",
];

const SQL_FUNCTIONS: &[&str] = &[
    "COUNT", "SUM", "AVG", "MIN", "MAX", "COALESCE", "IFNULL", "NULLIF", "CONCAT", "CONCAT_WS",
    "NOW", "CURRENT_TIMESTAMP", "CURRENT_DATE", "LOWER", "UPPER", "LENGTH", "CHAR_LENGTH",
    "SUBSTRING", "SUBSTR", "TRIM", "LTRIM", "RTRIM", "REPLACE", "ROUND", "FLOOR", "CEIL", "ABS",
    "CAST", "CONVERT", "DATE_FORMAT", "DATEDIFF", "YEAR", "MONTH", "DAY", "GROUP_CONCAT",
    "STRING_AGG", "JSON_EXTRACT", "JSON_OBJECT", "SLEEP", "VERSION", "DATABASE",
];

// ============================================================================
// 1. SQL Syntax Highlighter (native GPUI InputHighlighter)
// ============================================================================

#[derive(Default)]
pub struct SqlHighlighter {
    tokens: Vec<(Range<usize>, HighlightStyle)>,
}

impl SqlHighlighter {
    fn style_keyword() -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(0x38bdf8).into()), // sky-400
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        }
    }

    fn style_function() -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(0xc084fc).into()), // purple-400
            ..Default::default()
        }
    }

    fn style_string() -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(0x34d399).into()), // emerald-400
            ..Default::default()
        }
    }

    fn style_number() -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(0xfbbf24).into()), // amber-400
            ..Default::default()
        }
    }

    fn style_ident() -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(0x7dd3fc).into()), // sky-300
            ..Default::default()
        }
    }

    fn style_comment() -> HighlightStyle {
        HighlightStyle {
            color: Some(rgb(0x71717a).into()), // zinc-500
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        }
    }

    fn tokenize(src: &str) -> Vec<(Range<usize>, HighlightStyle)> {
        let bytes = src.as_bytes();
        let len = bytes.len();
        let mut out = Vec::new();
        let mut i = 0;

        while i < len {
            let b = bytes[i];

            // Line comment: -- ...
            if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
                let start = i;
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                out.push((start..i, Self::style_comment()));
                continue;
            }

            // Block comment: /* ... */
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                let start = i;
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                out.push((start..i, Self::style_comment()));
                continue;
            }

            // Single-quoted string literal
            if b == b'\'' {
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        i += 1;
                        if i < len && bytes[i] == b'\'' {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                out.push((start..i, Self::style_string()));
                continue;
            }

            // Quoted identifier: `...` or "..."
            if b == b'`' || b == b'"' {
                let quote = b;
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push((start..i, Self::style_ident()));
                continue;
            }

            // Numeric literal
            if b.is_ascii_digit() {
                let start = i;
                i += 1;
                while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                out.push((start..i, Self::style_number()));
                continue;
            }

            // Word (keyword / function / identifier)
            if b.is_ascii_alphabetic() || b == b'_' {
                let start = i;
                i += 1;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &src[start..i];
                let upper = word.to_ascii_uppercase();
                if SQL_KEYWORDS.contains(&upper.as_str()) {
                    out.push((start..i, Self::style_keyword()));
                } else if SQL_FUNCTIONS.contains(&upper.as_str()) {
                    out.push((start..i, Self::style_function()));
                }
                continue;
            }

            i += 1;
        }

        out
    }
}

impl InputHighlighter for SqlHighlighter {
    fn language(&self) -> SharedString {
        "sql".into()
    }

    fn update(
        &mut self,
        _edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        _cx: &mut Context<EditorState>,
    ) {
        let full = text.to_string();
        self.tokens = Self::tokenize(&full);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        _resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut runs = Vec::new();
        let mut cursor = range.start;

        for (tok_range, style) in &self.tokens {
            if tok_range.end <= range.start {
                continue;
            }
            if tok_range.start >= range.end {
                break;
            }
            let s = tok_range.start.max(range.start);
            let e = tok_range.end.min(range.end);
            if s > cursor {
                runs.push((cursor..s, HighlightStyle::default()));
            }
            if e > s {
                runs.push((s..e, *style));
                cursor = e;
            }
        }

        if cursor < range.end {
            runs.push((cursor..range.end, HighlightStyle::default()));
        }
        runs
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

// ============================================================================
// 2. Schema-Aware SQL Autocomplete Provider (native GPUI CompletionProvider)
// ============================================================================

pub struct SqlCompletionProvider {
    schema: Arc<RwLock<Option<SchemaTree>>>,
}

impl SqlCompletionProvider {
    pub fn new(schema: Arc<RwLock<Option<SchemaTree>>>) -> Self {
        Self { schema }
    }
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let full = text.to_string();
        let safe_offset = offset.min(full.len());
        let before = &full[..safe_offset];

        // Find current word prefix
        let word_start = before
            .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .map(|idx| idx + 1)
            .unwrap_or(0);
        let prefix = &before[word_start..];
        let prefix_lower = prefix.to_ascii_lowercase();

        // Check if preceded by `table_name.`
        let dot_table = if word_start > 0 && before.as_bytes()[word_start - 1] == b'.' {
            let before_dot = &before[..word_start - 1];
            let tbl_start = before_dot
                .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '`' && c != '"')
                .map(|idx| idx + 1)
                .unwrap_or(0);
            let raw = before_dot[tbl_start..].trim_matches(|c| c == '`' || c == '"');
            if raw.is_empty() {
                None
            } else {
                Some(raw.to_string())
            }
        } else {
            None
        };

        // Compute LSP replace range for the current prefix
        let replace_range = byte_range_to_lsp_range(&full, word_start..safe_offset);
        let make_item = |label: String,
                         kind: CompletionItemKind,
                         detail: Option<String>,
                         sort: &str|
         -> CompletionItem {
            CompletionItem {
                label: label.clone(),
                kind: Some(kind),
                detail,
                sort_text: Some(format!("{sort}_{label}")),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: replace_range,
                    new_text: label,
                })),
                ..Default::default()
            }
        };

        let mut items: Vec<CompletionItem> = Vec::new();
        let schema_guard = self.schema.read().ok();

        if let Some(Some(tree)) = schema_guard.as_deref() {
            if let Some(ref tbl_name) = dot_table {
                // Only columns of that table
                if let Some(tbl) = tree
                    .tables
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(&tbl_name))
                {
                    for col in &tbl.columns {
                        if prefix_lower.is_empty()
                            || col.name.to_ascii_lowercase().starts_with(&prefix_lower)
                        {
                            let pk = if col.is_primary_key { " (PK)" } else { "" };
                            items.push(make_item(
                                col.name.clone(),
                                CompletionItemKind::FIELD,
                                Some(format!("{}{pk}", col.data_type)),
                                "0",
                            ));
                        }
                    }
                }
            } else {
                // Tables
                for tbl in &tree.tables {
                    if prefix_lower.is_empty()
                        || tbl.name.to_ascii_lowercase().contains(&prefix_lower)
                    {
                        items.push(make_item(
                            tbl.name.clone(),
                            CompletionItemKind::STRUCT,
                            Some(format!("table ({} cols)", tbl.columns.len())),
                            "1",
                        ));
                    }
                }

                // Columns (if user typed >= 1 char to avoid flooding)
                if !prefix_lower.is_empty() {
                    let mut seen_cols = std::collections::HashSet::new();
                    for tbl in &tree.tables {
                        for col in &tbl.columns {
                            if col.name.to_ascii_lowercase().starts_with(&prefix_lower)
                                && seen_cols.insert((tbl.name.clone(), col.name.clone()))
                            {
                                items.push(make_item(
                                    col.name.clone(),
                                    CompletionItemKind::FIELD,
                                    Some(format!("{}.{} ({})", tbl.name, col.name, col.data_type)),
                                    "2",
                                ));
                            }
                        }
                    }
                }
            }
        }

        // SQL Keywords & Functions (when not after `table.`)
        if dot_table.is_none() && !prefix_lower.is_empty() {
            for kw in SQL_KEYWORDS {
                if kw.to_ascii_lowercase().starts_with(&prefix_lower) {
                    items.push(make_item(
                        (*kw).to_string(),
                        CompletionItemKind::KEYWORD,
                        Some("keyword".into()),
                        "3",
                    ));
                }
            }
            for func in SQL_FUNCTIONS {
                if func.to_ascii_lowercase().starts_with(&prefix_lower) {
                    items.push(make_item(
                        (*func).to_string(),
                        CompletionItemKind::FUNCTION,
                        Some("function".into()),
                        "4",
                    ));
                }
            }
        }

        items.truncate(40);
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text
            .chars()
            .last()
            .map(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            .unwrap_or(false)
    }
}

fn byte_range_to_lsp_range(src: &str, range: Range<usize>) -> LspRange {
    let to_pos = |byte_off: usize| -> Position {
        let mut line = 0u32;
        let mut col = 0u32;
        for (i, ch) in src.char_indices() {
            if i >= byte_off {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 0;
            } else {
                col += ch.len_utf16() as u32;
            }
        }
        Position::new(line, col)
    };
    LspRange::new(to_pos(range.start), to_pos(range.end))
}

// ============================================================================
// 3. Smart Statement-at-Cursor / Selection Extraction
// ============================================================================

pub fn extract_statement_at_cursor(full_sql: &str, selected_range: Range<usize>) -> String {
    let len = full_sql.len();
    let start = selected_range.start.min(len);
    let end = selected_range.end.min(len);

    // 1. If user highlighted a selection, execute only that selection
    if start < end {
        let selected = full_sql[start..end].trim();
        if !selected.is_empty() {
            return selected.to_string();
        }
    }

    // 2. Split on `;` outside quotes and comments, find statement containing cursor
    let statements = split_sql_statements(full_sql);
    if statements.is_empty() {
        return full_sql.trim().to_string();
    }

    for (stmt_range, stmt_text) in &statements {
        if start >= stmt_range.start && start <= stmt_range.end {
            return stmt_text.to_string();
        }
    }

    // Cursor is after the last `;` -> pick the last non-empty statement before cursor
    for (stmt_range, stmt_text) in statements.iter().rev() {
        if stmt_range.start <= start {
            return stmt_text.to_string();
        }
    }

    statements[0].1.to_string()
}

fn split_sql_statements(sql: &str) -> Vec<(Range<usize>, &str)> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut results = Vec::new();
    let mut stmt_start = 0usize;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        // Skip -- or # line comment
        if (b == b'-' && i + 1 < len && bytes[i + 1] == b'-') || b == b'#' {
            i += if b == b'#' { 1 } else { 2 };
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Skip /* ... */ block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Skip quoted strings / identifiers
        if b == b'\'' || b == b'"' || b == b'`' {
            let q = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && q == b'\'' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    if i < len && bytes[i] == q {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == b';' {
            let chunk = &sql[stmt_start..=i];
            let trimmed = chunk.trim();
            if !trimmed.is_empty() {
                results.push((stmt_start..(i + 1), trimmed));
            }
            stmt_start = i + 1;
        }
        i += 1;
    }

    if stmt_start < len {
        let trimmed = sql[stmt_start..len].trim();
        if !trimmed.is_empty() {
            results.push((stmt_start..len, trimmed));
        }
    }

    results
}

/// Split a full SQL script into individual non-empty executable statements.
pub fn split_executable_statements(sql: &str) -> Vec<String> {
    split_sql_statements(sql)
        .into_iter()
        .map(|(_, s)| s.trim().trim_end_matches(';').trim().to_string())
        .filter(|s| {
            // Skip chunks that contain only comments/whitespace
            s.lines().any(|line| {
                let t = line.trim();
                !t.is_empty() && !t.starts_with("--")
            })
        })
        .collect()
}

// ============================================================================
// 4. Clean SQL Formatter (Ctrl+Shift+F / "Formater" button)
// ============================================================================

pub fn format_sql(sql: &str) -> String {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let major_clauses = [
        "SELECT",
        "FROM",
        "WHERE",
        "LEFT JOIN",
        "RIGHT JOIN",
        "INNER JOIN",
        "FULL JOIN",
        "CROSS JOIN",
        "JOIN",
        "ORDER BY",
        "GROUP BY",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "SET",
        "VALUES",
        "UNION ALL",
        "UNION",
    ];

    // Tokenize preserving quotes/comments while normalizing whitespace outside them
    let mut tokens: Vec<String> = Vec::new();
    let bytes = trimmed.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' || b == b'`' {
            let q = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && q == b'\'' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    if i < len && bytes[i] == q {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            tokens.push(trimmed[start..i].to_string());
            continue;
        }
        if b == b',' || b == b';' || b == b'(' || b == b')' {
            tokens.push((b as char).to_string());
            i += 1;
            continue;
        }
        let start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b',' | b';' | b'(' | b')' | b'\'' | b'"' | b'`')
        {
            i += 1;
        }
        let raw = &trimmed[start..i];
        let upper = raw.to_ascii_uppercase();
        if SQL_KEYWORDS.contains(&upper.as_str()) {
            tokens.push(upper);
        } else {
            tokens.push(raw.to_string());
        }
    }

    let mut out = String::with_capacity(trimmed.len() + 32);
    let mut depth = 0usize;
    let mut idx = 0;

    while idx < tokens.len() {
        let tok = &tokens[idx];

        // Check 2-word clauses first (e.g. "LEFT JOIN", "ORDER BY")
        if depth == 0 && idx + 1 < tokens.len() {
            let two = format!("{} {}", tok, tokens[idx + 1]);
            if major_clauses.contains(&two.as_str()) {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&two);
                idx += 2;
                continue;
            }
        }

        if depth == 0 && major_clauses.contains(&tok.as_str()) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(tok);
            idx += 1;
            continue;
        }

        if depth == 0 && (tok == "AND" || tok == "OR") {
            out.push_str("\n  ");
            out.push_str(tok);
            idx += 1;
            continue;
        }

        match tok.as_str() {
            "(" => {
                if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push('(');
                depth += 1;
            }
            ")" => {
                depth = depth.saturating_sub(1);
                out.push(')');
            }
            "," => {
                out.push(',');
                if depth == 0 {
                    out.push_str("\n  ");
                }
            }
            ";" => {
                out.push(';');
                if idx + 1 < tokens.len() {
                    out.push_str("\n\n");
                }
            }
            _ => {
                if !out.is_empty()
                    && !out.ends_with('\n')
                    && !out.ends_with(' ')
                    && !out.ends_with('(')
                {
                    out.push(' ');
                }
                out.push_str(tok);
            }
        }
        idx += 1;
    }

    out
}
